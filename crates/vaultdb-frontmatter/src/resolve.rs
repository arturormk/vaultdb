//! Typed value tree, used to verify edits and to compare with other YAML
//! implementations.
//!
//! This is *not* VaultDB's late typing (blueprint §9.2): it only mirrors what a
//! conventional YAML 1.2 loader (core schema, plus timestamps as most loaders do)
//! would produce, so that an edit can be checked to change exactly what it meant to.

/// A YAML value as a conventional loader would see it.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    Null,
    Bool(bool),
    /// Normalized decimal representation.
    Int(String),
    /// Normalized representation (Rust `{:?}` of the `f64`, or `.inf`, `-.inf`, `.nan`).
    Float(String),
    /// Timestamp, kept as written.
    Date(String),
    Str(String),
    Seq(Vec<Typed>),
    Map(Vec<(String, Typed)>),
    /// Alias to an anchored node (identified by anchor id).
    Alias(usize),
}

fn all(s: &str, f: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.chars().all(f)
}

/// Normalize a float literal the way [`Typed::Float`] stores it.
pub(crate) fn norm_float(f: f64) -> String {
    if f.is_nan() {
        ".nan".into()
    } else if f.is_infinite() {
        if f > 0.0 {
            ".inf".into()
        } else {
            "-.inf".into()
        }
    } else {
        format!("{f:?}")
    }
}

fn parse_int(s: &str) -> Option<String> {
    let (neg, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, body) = if let Some(h) = digits.strip_prefix("0x") {
        if neg || s.starts_with('+') {
            return None;
        }
        (16, h)
    } else if let Some(o) = digits.strip_prefix("0o") {
        if neg || s.starts_with('+') {
            return None;
        }
        (8, o)
    } else {
        (10, digits)
    };
    if !all(body, |c| c.is_digit(radix)) {
        return None;
    }
    match i128::from_str_radix(body, radix) {
        Ok(v) => Some(if neg { (-v).to_string() } else { v.to_string() }),
        // Too large: keep the digits, without leading zeros.
        Err(_) => {
            let t = body.trim_start_matches('0');
            Some(format!(
                "{}{}",
                if neg { "-" } else { "" },
                if t.is_empty() { "0" } else { t }
            ))
        }
    }
}

fn is_float(s: &str) -> bool {
    // [-+]? ( \.[0-9]+ | [0-9]+ ( \. [0-9]* )? ) ( [eE] [-+]? [0-9]+ )?
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let mant_ok = match mantissa.split_once('.') {
        Some(("", frac)) => all(frac, |c| c.is_ascii_digit()),
        Some((int, frac)) => {
            all(int, |c| c.is_ascii_digit()) && frac.chars().all(|c| c.is_ascii_digit())
        }
        None => all(mantissa, |c| c.is_ascii_digit()),
    };
    let exp_ok = exp.is_none_or(|e| {
        all(e.strip_prefix(['-', '+']).unwrap_or(e), |c| {
            c.is_ascii_digit()
        })
    });
    mant_ok && exp_ok
}

fn is_timestamp(s: &str) -> bool {
    // YAML 1.1 timestamp: date, or date + time + optional zone.
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        b.get(r.clone())
            .is_some_and(|x| x.iter().all(u8::is_ascii_digit))
    };
    if b.len() < 8 || !digits(0..4) || b[4] != b'-' {
        return false;
    }
    let mut i = 5;
    let take = |i: &mut usize, min: usize, max: usize| {
        let start = *i;
        while *i < b.len() && *i - start < max && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start >= min
    };
    if !take(&mut i, 1, 2) || b.get(i) != Some(&b'-') {
        return false;
    }
    i += 1;
    if !take(&mut i, 1, 2) {
        return false;
    }
    if i == b.len() {
        // Date only: YAML requires exactly YYYY-MM-DD.
        return b.len() == 10;
    }
    // Time part.
    if b[i] == b'T' || b[i] == b't' {
        i += 1;
    } else if b[i] == b' ' || b[i] == b'\t' {
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
    } else {
        return false;
    }
    if !take(&mut i, 1, 2) || b.get(i) != Some(&b':') {
        return false;
    }
    i += 1;
    if !take(&mut i, 2, 2) || b.get(i) != Some(&b':') {
        return false;
    }
    i += 1;
    if !take(&mut i, 2, 2) {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        take(&mut i, 0, usize::MAX);
    }
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i == b.len() {
        return true;
    }
    if b[i] == b'Z' {
        return i + 1 == b.len();
    }
    if b[i] == b'+' || b[i] == b'-' {
        i += 1;
        if !take(&mut i, 1, 2) {
            return false;
        }
        if b.get(i) == Some(&b':') {
            i += 1;
            if !take(&mut i, 2, 2) {
                return false;
            }
        }
        return i == b.len();
    }
    false
}

/// Resolve a plain (unquoted) scalar with the YAML 1.2 core schema plus timestamps.
pub fn resolve_plain(s: &str) -> Typed {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return Typed::Null,
        "true" | "True" | "TRUE" => return Typed::Bool(true),
        "false" | "False" | "FALSE" => return Typed::Bool(false),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            return Typed::Float(".inf".into());
        }
        "-.inf" | "-.Inf" | "-.INF" => return Typed::Float("-.inf".into()),
        ".nan" | ".NaN" | ".NAN" => return Typed::Float(".nan".into()),
        _ => {}
    }
    // Loaders in practice (js-yaml, used by Obsidian; ruamel; PyYAML) accept `_` as a
    // digit separator in numbers, so do the same, but not at the start or end.
    let digits = if s.contains('_') && !s.starts_with('_') && !s.ends_with('_') && !s.contains("__")
    {
        s.replace('_', "")
    } else {
        s.to_string()
    };
    if let Some(i) = parse_int(&digits) {
        return Typed::Int(i);
    }
    if is_float(&digits)
        && let Ok(f) = digits.parse::<f64>()
    {
        return Typed::Float(norm_float(f));
    }
    if is_timestamp(s) {
        return Typed::Date(s.to_string());
    }
    Typed::Str(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_core_schema() {
        assert_eq!(resolve_plain(""), Typed::Null);
        assert_eq!(resolve_plain("~"), Typed::Null);
        assert_eq!(resolve_plain("True"), Typed::Bool(true));
        assert_eq!(resolve_plain("yes"), Typed::Str("yes".into()));
        assert_eq!(resolve_plain("007"), Typed::Int("7".into()));
        assert_eq!(resolve_plain("-12"), Typed::Int("-12".into()));
        assert_eq!(resolve_plain("0x1F"), Typed::Int("31".into()));
        assert_eq!(resolve_plain("1.5"), Typed::Float("1.5".into()));
        assert_eq!(resolve_plain("1e3"), Typed::Float("1000.0".into()));
        assert_eq!(resolve_plain(".5"), Typed::Float("0.5".into()));
        assert_eq!(resolve_plain("1_000"), Typed::Int("1000".into()));
        assert_eq!(resolve_plain("_1"), Typed::Str("_1".into()));
        assert_eq!(
            resolve_plain("2025-10-25"),
            Typed::Date("2025-10-25".into())
        );
        assert_eq!(
            resolve_plain("2025-10-25T10:00:00Z"),
            Typed::Date("2025-10-25T10:00:00Z".into())
        );
        assert_eq!(resolve_plain("2025-1-5"), Typed::Str("2025-1-5".into()));
        assert_eq!(resolve_plain("4k7"), Typed::Str("4k7".into()));
    }
}
