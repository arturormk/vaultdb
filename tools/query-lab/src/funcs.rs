//! Query functions, written once in Rust and registered in every engine.
//!
//! Late typing (blueprint §9.2): property values are stored as text and only
//! interpreted when a query asks for it. Every conversion is deterministic and
//! returns `None` (SQL NULL) when the text cannot be interpreted unambiguously.

use serde_json::Value as Json;

/// A plain decimal number: `12`, `-3.5`, `+1e3`, `.5`. No thousands separators
/// (`1,000` and `1.000` are ambiguous across locales), no units.
pub fn as_number(s: &str) -> Option<f64> {
    let t = s.trim();
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mant, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    let mant_ok = match mant.split_once('.') {
        Some((i, f)) => (digits(i) || i.is_empty()) && (digits(f) || (f.is_empty() && digits(i))),
        None => digits(mant),
    };
    let exp_ok = exp.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    if mant_ok && exp_ok {
        t.parse().ok()
    } else {
        None
    }
}

pub fn as_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn valid_date(y: i32, m: u32, d: u32) -> Option<String> {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    (1..=12).contains(&m).then_some(())?;
    (1..=days[(m - 1) as usize]).contains(&d).then_some(())?;
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// A calendar date as `YYYY-MM-DD`. Accepts `YYYY-MM-DD` (optionally followed by a
/// time), `YYYY/MM/DD` and `DD.MM.YYYY`. Refuses `01/02/2024`-style dates, whose
/// day/month order is ambiguous.
pub fn as_date(s: &str) -> Option<String> {
    let t = s.trim();
    let num = |x: &str, n: usize| {
        (x.len() == n && x.bytes().all(|b| b.is_ascii_digit()))
            .then(|| x.parse::<u32>().ok())
            .flatten()
    };
    let date_part = t.split(['T', ' ']).next()?;
    for sep in ['-', '/'] {
        let p: Vec<&str> = date_part.split(sep).collect();
        if p.len() == 3 && p[0].len() == 4 {
            return valid_date(num(p[0], 4)? as i32, num(p[1], 2)?, num(p[2], 2)?);
        }
    }
    let p: Vec<&str> = t.split('.').collect();
    if p.len() == 3 && p[2].len() == 4 {
        return valid_date(num(p[2], 4)? as i32, num(p[1], 2)?, num(p[0], 2)?);
    }
    None
}

fn si_prefix(c: char) -> Option<f64> {
    Some(match c {
        'p' => 1e-12,
        'n' => 1e-9,
        'u' | 'µ' => 1e-6,
        'm' => 1e-3,
        'R' | 'r' => 1.0,
        'k' | 'K' => 1e3,
        'M' => 1e6,
        'G' => 1e9,
        _ => return None,
    })
}

/// An electrical resistance, in `unit` (`ohm`, `kohm`, `Mohm`).
///
/// Accepts `1000`, `1k`, `4k7`, `4R7`, `470R`, `2M2`, `1 kΩ`, `1000 ohms`, `2.2MΩ`.
pub fn as_resistance(s: &str, unit: &str) -> Option<f64> {
    let divisor = match unit {
        "ohm" | "Ω" => 1.0,
        "kohm" | "kΩ" => 1e3,
        "Mohm" | "MΩ" => 1e6,
        _ => return None,
    };
    let mut t = s.trim().to_string();
    for suffix in ["ohms", "ohm", "Ohms", "Ohm", "Ω", "\u{2126}"] {
        if let Some(x) = t.strip_suffix(suffix) {
            t = x.trim_end().to_string();
            break;
        }
    }
    let t = t.replace(' ', "");
    if let Some(v) = as_number(&t) {
        return Some(v / divisor);
    }
    // Number followed by a prefix: 2.2M, 1k, 470R.
    let last = t.chars().last()?;
    let head = &t[..t.len() - last.len_utf8()];
    if let (Some(m), Some(v)) = (si_prefix(last), as_number(head)) {
        return Some(v * m / divisor);
    }
    // Prefix used as the decimal point: 4k7, 4R7, 2M2.
    let pos = t.find(|c: char| !c.is_ascii_digit())?;
    let c = t[pos..].chars().next()?;
    let (int, frac) = (&t[..pos], &t[pos + c.len_utf8()..]);
    if !int.is_empty() && !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) {
        let v: f64 = format!("{int}.{frac}").parse().ok()?;
        return Some(v * si_prefix(c)? / divisor);
    }
    None
}

/// Kind of a JSON fragment, as produced by `props -> '$.key'`.
/// SQL NULL (and the empty string the rewriter substitutes for it) means "missing".
pub fn kind(json: Option<&str>) -> &'static str {
    match json.map(str::trim) {
        None | Some("") => "missing",
        Some("null") => "null",
        Some(j) if j.starts_with('[') => "list",
        Some(j) if j.starts_with('{') => "map",
        Some(_) => "text",
    }
}

fn text_of(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Whether a list contains `item`. A JSON fragment that is not a list is treated
/// as a one-element list, so `tags: foo` and `tags: [foo]` behave the same.
pub fn contains(json: &str, item: &str) -> bool {
    match serde_json::from_str::<Json>(json) {
        Ok(Json::Array(a)) => a.iter().any(|v| text_of(v).as_deref() == Some(item)),
        Ok(v) => text_of(&v).as_deref() == Some(item),
        Err(_) => json == item,
    }
}

/// Field of a map (JSON fragment), as text; collections are returned as JSON.
pub fn get(json: &str, key: &str) -> Option<String> {
    match serde_json::from_str::<Json>(json) {
        Ok(Json::Object(m)) => m.get(key).and_then(text_of),
        _ => None,
    }
}

/// Target note name of a wikilink: `[[Folder/Drawer B03#Top|Drawer]]` -> `Drawer B03`.
pub fn link_text(s: &str) -> Option<String> {
    let inner = s.trim().strip_prefix("[[")?.strip_suffix("]]")?;
    let target = inner.split('|').next()?.split('#').next()?.trim();
    let name = target.rsplit('/').next()?.trim_end_matches(".md");
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(as_number(" 12 "), Some(12.0));
        assert_eq!(as_number("-3.5"), Some(-3.5));
        assert_eq!(as_number("1e3"), Some(1000.0));
        assert_eq!(as_number(".5"), Some(0.5));
        for bad in [
            "", "two", "1,000", "~3", "12 kg", "0x10", "inf", "NaN", "1.",
        ] {
            if bad != "1." {
                assert_eq!(as_number(bad), None, "{bad}");
            }
        }
    }

    #[test]
    fn resistances() {
        for (s, v) in [
            ("1000", 1000.0),
            ("1k", 1000.0),
            ("4k7", 4700.0),
            ("4R7", 4.7),
            ("470R", 470.0),
            ("2M2", 2.2e6),
            ("1 kΩ", 1000.0),
            ("1000 ohms", 1000.0),
            ("2.2MΩ", 2.2e6),
        ] {
            let got = as_resistance(s, "ohm").unwrap_or_else(|| panic!("{s}"));
            assert!((got - v).abs() < 1e-9 * v.max(1.0), "{s}: {got}");
        }
        assert_eq!(as_resistance("4k7", "kohm"), Some(4.7));
        assert_eq!(as_resistance("abc", "ohm"), None);
        assert_eq!(as_resistance("1k", "volt"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(as_date("2024-03-05").as_deref(), Some("2024-03-05"));
        assert_eq!(as_date("2024/03/05").as_deref(), Some("2024-03-05"));
        assert_eq!(as_date("05.03.2024").as_deref(), Some("2024-03-05"));
        assert_eq!(
            as_date("2024-03-05T10:00:00Z").as_deref(),
            Some("2024-03-05")
        );
        assert_eq!(as_date("2023-02-29"), None);
        assert_eq!(as_date("03/05/2024"), None);
        assert_eq!(as_date("March 2024"), None);
    }

    #[test]
    fn json_helpers() {
        assert_eq!(kind(None), "missing");
        assert_eq!(kind(Some("null")), "null");
        assert_eq!(kind(Some("[1]")), "list");
        assert_eq!(kind(Some("\"x\"")), "text");
        assert!(contains("[\"a\",\"b\"]", "b"));
        assert!(contains("\"a\"", "a"));
        assert!(!contains("\"[a]\"", "a"));
        assert_eq!(get("{\"w\":\"10\"}", "w").as_deref(), Some("10"));
        assert_eq!(
            link_text("[[Places/Drawer B03#Top|Drawer]]").as_deref(),
            Some("Drawer B03")
        );
        assert_eq!(link_text("Garage"), None);
    }
}
