//! Values for a query's placeholders, kept apart from the SQL text.
//!
//! Placeholders are SQLite's: `?`, `?NNN` and `$NNN` take values from a JSON
//! array (`?` is numbered as SQLite numbers it: one past the highest number
//! so far); `:name`, `@name` and `$name` from a JSON object.
//!
//! Each value replaces its placeholder in the parsed query as a literal of its
//! JSON type, before the rewriter's other passes. So a value behaves exactly
//! as the same literal written in the query: `budget > ?` with `1000` is
//! `budget > 1000`, typed as a number, while `"1000"` is the text `'1000'`.
//! A value only ever becomes a literal, never SQL text, so it cannot change
//! the query: numbers, `true`, `false` and null are written as such, and text
//! as `CAST(X'<hex>' AS TEXT)`, which holds nothing but hex digits. A JSON
//! array fits only as the whole list of an `IN`: `status IN (?)` with
//! `["a", "b"]` is `status IN ('a', 'b')`.

use serde_json::{Map, Value as Json};
use sqlparser::ast::{
    Expr, InTarget, Statement, UnaryOperator, Value, ValueWithSpan, Visit, Visitor,
    visit_expressions_mut,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Span;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

/// The values of a query's placeholders.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Params {
    #[default]
    None,
    /// For `?`, `?NNN` and `$NNN` (1-based).
    Positional(Vec<Json>),
    /// For `:name`, `@name` and `$name` (keys without the sigil).
    Named(Map<String, Json>),
}

impl Params {
    /// From a JSON argument: an array, an object, or null/absent.
    pub fn from_json(v: Option<Json>) -> Result<Params, String> {
        match v {
            None | Some(Json::Null) => Ok(Params::None),
            Some(Json::Array(a)) => Ok(Params::Positional(a)),
            Some(Json::Object(m)) => Ok(Params::Named(
                m.into_iter()
                    .map(|(k, v)| {
                        let k = k
                            .strip_prefix([':', '@', '$'])
                            .map(String::from)
                            .unwrap_or(k);
                        (k, v)
                    })
                    .collect(),
            )),
            Some(other) => Err(format!(
                "params must be an array (for ?) or an object (for :name), not {other}"
            )),
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Params::None => true,
            Params::Positional(a) => a.is_empty(),
            Params::Named(m) => m.is_empty(),
        }
    }
}

/// Where a placeholder takes its value from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Slot {
    Index(usize),
    Name(String),
}

fn key(s: &Span) -> (u64, u64) {
    (s.start.line, s.start.column)
}

/// Every placeholder, in the order it appears in the text.
fn placeholders(stmt: &Statement) -> Vec<(String, Span)> {
    struct Collect(Vec<(String, Span)>);
    impl Visitor for Collect {
        type Break = ();
        fn pre_visit_value(&mut self, v: &ValueWithSpan) -> ControlFlow<()> {
            if let Value::Placeholder(p) = &v.value {
                self.0.push((p.clone(), v.span));
            }
            ControlFlow::Continue(())
        }
    }
    let mut c = Collect(Vec::new());
    let _ = stmt.visit(&mut c);
    c.0.sort_by_key(|(_, s)| key(s));
    c.0
}

fn slot_of(p: &str, highest: &mut usize) -> Result<Slot, String> {
    let number = |digits: &str| -> Result<usize, String> {
        digits
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=32766).contains(&n))
            .ok_or_else(|| format!("placeholder {p}: numbers go from 1 to 32766"))
    };
    let slot = if p == "?" {
        Slot::Index(*highest + 1)
    } else if let Some(d) = p.strip_prefix('?') {
        Slot::Index(number(d)?)
    } else if let Some(d) = p.strip_prefix('$')
        && !d.is_empty()
        && d.bytes().all(|b| b.is_ascii_digit())
    {
        Slot::Index(number(d)?)
    } else if let Some(name) = p.strip_prefix([':', '@', '$'])
        && !name.is_empty()
    {
        Slot::Name(name.to_string())
    } else {
        return Err(format!("unsupported placeholder {p}"));
    };
    if let Slot::Index(n) = slot {
        *highest = (*highest).max(n);
    }
    Ok(slot)
}

/// A literal for one value: as if it had been written in the query.
fn literal(v: &Json, what: &str) -> Result<Expr, String> {
    Ok(match v {
        Json::Null => Expr::value(Value::Null),
        Json::Bool(b) => Expr::value(Value::Boolean(*b)),
        Json::Number(n) => {
            let s = n.to_string();
            match s.strip_prefix('-') {
                // `-?` must never become `--5`, a comment: `(-5)`.
                Some(abs) => Expr::Nested(Box::new(Expr::UnaryOp {
                    op: UnaryOperator::Minus,
                    expr: Box::new(Expr::value(Value::Number(abs.to_string(), false))),
                })),
                None => Expr::value(Value::Number(s, false)),
            }
        }
        Json::String(s) => {
            if s.contains('\0') {
                return Err(format!("{what}: text values cannot contain NUL characters"));
            }
            // Never a quoted literal: sqlparser writes those back with a
            // heuristic that leaves `\'` and `''` as they are, so a value
            // could end its literal early. Hex digits cannot.
            let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
            Parser::new(&GenericDialect)
                .try_with_sql(&format!("CAST(X'{hex}' AS TEXT)"))
                .and_then(|mut p| p.parse_expr())
                .map_err(|e| format!("{what}: {e}"))?
        }
        Json::Array(_) => {
            return Err(format!(
                "{what} is a list: a list fits only as the whole list of IN, as in `x IN (?)`"
            ));
        }
        Json::Object(_) => {
            return Err(format!(
                "{what} is an object: values are text, numbers, true/false, null, or a list for IN"
            ));
        }
    })
}

/// Replace the placeholders of `stmt` with the literals of `params`. Every
/// placeholder needs a value, and every value must be used.
pub fn bind(stmt: &mut Statement, params: &Params) -> Result<(), String> {
    let found = placeholders(stmt);
    if found.is_empty() {
        if !params.is_empty() {
            return Err("params were given, but the query has no placeholders (?, :name)".into());
        }
        return Ok(());
    }
    let mut highest = 0;
    let mut slots: HashMap<(u64, u64), (String, Slot)> = HashMap::new();
    let mut used: HashSet<Slot> = HashSet::new();
    for (text, span) in &found {
        let slot = slot_of(text, &mut highest)?;
        used.insert(slot.clone());
        slots.insert(key(span), (text.clone(), slot));
    }
    let value = |text: &str, slot: &Slot| -> Result<Json, String> {
        match (slot, params) {
            (Slot::Index(n), Params::Positional(a)) => a.get(n - 1).cloned().ok_or_else(|| {
                format!(
                    "placeholder {text} is value {n}, but params has {} value(s)",
                    a.len()
                )
            }),
            (Slot::Name(name), Params::Named(m)) => m
                .get(name)
                .cloned()
                .ok_or_else(|| format!("placeholder {text} has no value in params")),
            (Slot::Index(_), Params::Named(_)) => Err(format!(
                "placeholder {text} takes its value by position: give params as an array"
            )),
            (Slot::Name(_), Params::Positional(_)) => Err(format!(
                "placeholder {text} takes its value by name: give params as an object"
            )),
            (_, Params::None) => Err(format!(
                "the query has placeholders ({text}), but no params were given"
            )),
        }
    };
    for (text, slot) in slots.values() {
        value(text, slot)?;
    }
    // Every value must be used: an unused one is almost always a mistake
    // (a forgotten placeholder, or a value meant for another one).
    match params {
        Params::Positional(a) => {
            if let Some(n) = (1..=a.len()).find(|n| !used.contains(&Slot::Index(*n))) {
                return Err(format!("params value {n} is not used by any placeholder"));
            }
        }
        Params::Named(m) => {
            if let Some(k) = m.keys().find(|k| !used.contains(&Slot::Name((*k).clone()))) {
                return Err(format!("params value {k:?} is not used by any placeholder"));
            }
        }
        Params::None => {}
    }
    let placeholder = |e: &Expr| match e {
        Expr::Value(v) => match &v.value {
            Value::Placeholder(_) => slots.get(&key(&v.span)),
            _ => None,
        },
        _ => None,
    };
    let mut err = None;
    let _ = visit_expressions_mut(stmt, |e| {
        let r = (|| -> Result<(), String> {
            // `x IN (?)` with a list: the list's items.
            if let Expr::In {
                target: InTarget::List(list),
                ..
            } = e
                && let [only] = list.as_slice()
                && let Some((text, slot)) = placeholder(only)
                && let Json::Array(items) = value(text, slot)?
            {
                *list = items
                    .iter()
                    .map(|v| literal(v, &format!("an item of placeholder {text}")))
                    .collect::<Result<_, _>>()?;
                return Ok(());
            }
            if let Some((text, slot)) = placeholder(e) {
                let v = value(text, slot)?;
                // A list is expanded by its IN, when the visit reaches it.
                if !v.is_array() {
                    *e = literal(&v, &format!("placeholder {text}"))?;
                }
            }
            Ok(())
        })();
        match r {
            Ok(()) => ControlFlow::Continue(()),
            Err(m) => {
                err = Some(m);
                ControlFlow::Break(())
            }
        }
    });
    if let Some(m) = err {
        return Err(m);
    }
    // A list left over was not the whole list of an IN.
    if let Some((text, _)) = placeholders(stmt).first() {
        return Err(format!(
            "placeholder {text} is a list: a list fits only as the whole list of IN, as in `x IN (?)`"
        ));
    }
    Ok(())
}
