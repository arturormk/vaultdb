//! Rendering values as YAML text.

use crate::model::Style;
use crate::resolve::{Typed, norm_float, resolve_plain};

/// A value to write into the frontmatter.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(s.into())
    }

    /// What a YAML loader should read back after this value is written.
    pub fn typed(&self) -> Typed {
        match self {
            Value::Null => Typed::Null,
            Value::Bool(b) => Typed::Bool(*b),
            Value::Int(i) => Typed::Int(i.to_string()),
            Value::Float(f) => Typed::Float(norm_float(*f)),
            Value::Str(s) => Typed::Str(s.clone()),
            Value::List(v) => Typed::Seq(v.iter().map(Value::typed).collect()),
            Value::Map(m) => Typed::Map(m.iter().map(|(k, v)| (k.clone(), v.typed())).collect()),
        }
    }
}

/// Characters that may not start a plain scalar (conservatively).
const BAD_FIRST: &[char] = &[
    '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
    '=', '<', '~',
];

/// Whether `s` can be written as a plain scalar and read back as the same string,
/// by YAML 1.2 *and* YAML 1.1 loaders (js-yaml, PyYAML, ruamel, saphyr…).
///
/// Deliberately conservative: anything that could look like a number, boolean,
/// null, date or time in either YAML version is quoted.
pub fn plain_safe(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    if BAD_FIRST.contains(&first) || first.is_ascii_digit() || first == '+' || first == '.' {
        return false;
    }
    if s.starts_with(char::is_whitespace) || s.ends_with(char::is_whitespace) {
        return false;
    }
    if s.chars().any(|c| {
        c.is_control() || c == '\u{feff}' || c == '\u{85}' || c == '\u{2028}' || c == '\u{2029}'
    }) {
        return false;
    }
    if s.contains(": ") || s.contains(" #") || s.ends_with(':') || s.contains(":\t") {
        return false;
    }
    // YAML 1.1 booleans and nulls.
    const SPECIAL: &[&str] = &["y", "n", "yes", "no", "on", "off", "true", "false", "null"];
    if SPECIAL.contains(&s.to_ascii_lowercase().as_str()) {
        return false;
    }
    matches!(resolve_plain(s), Typed::Str(_))
}

/// Plain-safe inside a flow collection (`[...]`, `{...}`).
fn plain_safe_flow(s: &str) -> bool {
    plain_safe(s) && !s.contains([',', '[', ']', '{', '}'])
}

fn single_quoted(s: &str) -> Option<String> {
    if s.chars().any(|c| c.is_control() || c == '\u{feff}') {
        return None;
    }
    Some(format!("'{}'", s.replace('\'', "''")))
}

fn double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() || c == '\u{feff}' || c == '\u{2028}' || c == '\u{2029}' => {
                let n = c as u32;
                if n <= 0xff {
                    out.push_str(&format!("\\x{n:02x}"));
                } else {
                    out.push_str(&format!("\\u{n:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Render a string as a scalar, preferring `prefer` (the style of the value it replaces).
pub(crate) fn render_str(s: &str, prefer: Option<Style>, flow: bool) -> String {
    let plain_ok = if flow {
        plain_safe_flow(s)
    } else {
        plain_safe(s)
    };
    match prefer {
        Some(Style::SingleQuoted) => single_quoted(s).unwrap_or_else(|| double_quoted(s)),
        Some(Style::DoubleQuoted) => double_quoted(s),
        _ if plain_ok => s.to_string(),
        _ => double_quoted(s),
    }
}

pub(crate) fn render_key(k: &str) -> String {
    if plain_safe(k) && !k.contains([':', '#', ',', '[', ']', '{', '}']) {
        k.to_string()
    } else {
        double_quoted(k)
    }
}

fn render_float(f: f64) -> String {
    let s = norm_float(f);
    if s.starts_with('.') || s.starts_with("-.") {
        return s;
    }
    // YAML 1.1 needs a '.' in floats: write 1e20 as 1.0e20.
    if !s.contains('.') {
        if let Some(i) = s.find('e') {
            return format!("{}.0{}", &s[..i], &s[i..]);
        }
        return format!("{s}.0");
    }
    s
}

/// Inline (single-line) rendering. Collections are written in flow style.
pub(crate) fn render_inline(v: &Value, prefer: Option<Style>, flow: bool) -> String {
    match v {
        Value::Null => {
            if flow {
                "null".into()
            } else {
                String::new()
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => render_float(*f),
        Value::Str(s) => render_str(s, prefer, flow),
        Value::List(items) => {
            let parts: Vec<String> = items.iter().map(|i| render_inline(i, None, true)).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Map(entries) => {
            let parts: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", render_key(k), render_inline(v, None, true)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// How a property value is written after `key:`.
pub(crate) enum Rendered {
    /// On the key line, e.g. `value` (empty for null).
    Inline(String),
    /// On the following lines; the text starts with a line ending.
    Block(String),
}

/// Render a top-level property value. Non-empty lists and maps use block style;
/// anything nested inside them uses flow style.
pub(crate) fn render_value(
    v: &Value,
    prefer: Option<Style>,
    seq_indent: &str,
    eol: &str,
) -> Rendered {
    match v {
        Value::List(items) if !items.is_empty() => {
            let mut out = String::new();
            for i in items {
                out.push_str(eol);
                out.push_str(seq_indent);
                out.push_str("- ");
                out.push_str(&render_inline(i, None, false));
                trim_trailing_space(&mut out);
            }
            Rendered::Block(out)
        }
        Value::Map(entries) if !entries.is_empty() => {
            let mut out = String::new();
            for (k, v) in entries {
                out.push_str(eol);
                out.push_str("  ");
                out.push_str(&render_key(k));
                out.push_str(": ");
                out.push_str(&render_inline(v, None, false));
                trim_trailing_space(&mut out);
            }
            Rendered::Block(out)
        }
        _ => Rendered::Inline(render_inline(v, prefer, false)),
    }
}

fn trim_trailing_space(s: &mut String) {
    while s.ends_with(' ') {
        s.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_safety() {
        for ok in ["hello", "hello world", "ñandú", "a:b", "a#b", "C++", "x-y"] {
            assert!(plain_safe(ok), "{ok} should be plain-safe");
        }
        for bad in [
            "",
            " a",
            "a ",
            "yes",
            "No",
            "ON",
            "null",
            "~",
            "123",
            "1.5",
            "0x1",
            "1_000",
            "2025-10-25",
            "12:30",
            "[[Link]]",
            "- a",
            "a: b",
            "a #b",
            "#tag",
            "*x",
            "&x",
            "!x",
            "|",
            ">",
            "'q",
            "\"q",
            "%",
            "@a",
            "`a",
            "multi\nline",
            "tab\tin",
            "=",
            "<<",
            ".5",
            "+1",
            "a:",
            "4k7",
        ] {
            assert!(!plain_safe(bad), "{bad:?} should not be plain-safe");
        }
    }

    #[test]
    fn floats_have_a_dot() {
        assert_eq!(render_float(1.0), "1.0");
        assert_eq!(render_float(1e20), "1.0e20");
        assert_eq!(render_float(-2.5), "-2.5");
        assert_eq!(render_float(f64::INFINITY), ".inf");
    }
}
