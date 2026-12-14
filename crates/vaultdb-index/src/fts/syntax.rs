//! The search syntax, parsed once and rendered as an FTS5 MATCH expression.
//!
//! ```text
//! software curator          both words (AND)
//! "gauge symmetry"          phrase
//! humor OR satire           either
//! -politics                 exclude
//! prometaphys*              prefix
//! ```
//!
//! `OR` joins only its neighbours: `a b OR c d` means a AND (b OR c) AND d.
//! Identifiers, paths and flags (`HDMI-A-1`, `~/apps/influxd`, `--mode`) are
//! matched as phrases of their words.

#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    Term(String),
    Phrase(Vec<String>),
    Prefix(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Query {
    /// AND of OR-groups.
    pub must: Vec<Vec<Clause>>,
    pub not: Vec<Clause>,
}

pub fn parse(input: &str) -> Result<Query, String> {
    let mut toks: Vec<(bool, Clause)> = Vec::new(); // (negated, clause)
    let mut ors: Vec<bool> = Vec::new(); // whether an OR precedes token i
    let mut chars = input.chars().peekable();
    let mut pending_or = false;
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        // `-word` or `-"phrase"` excludes; a flag like `--mode` is searched
        // for (as its words).
        let neg = c == '-' && {
            let mut ahead = chars.clone();
            ahead.next();
            ahead
                .peek()
                .is_some_and(|n| n.is_alphanumeric() || *n == '"')
        };
        if neg {
            chars.next();
        }
        let clause = if chars.peek() == Some(&'"') {
            chars.next();
            let mut s = String::new();
            for ch in chars.by_ref() {
                if ch == '"' {
                    break;
                }
                s.push(ch);
            }
            let words: Vec<String> = super::analyzer::words(&s)
                .map(|(_, _, w)| w.to_string())
                .collect();
            if words.is_empty() {
                continue;
            }
            Clause::Phrase(words)
        } else {
            let mut s = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                s.push(ch);
                chars.next();
            }
            if s == "OR" && !neg {
                pending_or = true;
                continue;
            }
            let prefix = s.ends_with('*');
            let words: Vec<String> = super::analyzer::words(s.trim_end_matches('*'))
                .map(|(_, _, w)| w.to_string())
                .collect();
            match (words.len(), prefix) {
                (0, _) => continue,
                (1, true) => Clause::Prefix(words[0].clone()),
                (1, false) => Clause::Term(words[0].clone()),
                _ => Clause::Phrase(words), // e.g. impossibility-first
            }
        };
        ors.push(pending_or && !neg);
        pending_or = false;
        toks.push((neg, clause));
    }
    let mut q = Query::default();
    for ((neg, c), or) in toks.into_iter().zip(ors) {
        if neg {
            q.not.push(c);
        } else if or && !q.must.is_empty() {
            q.must.last_mut().unwrap().push(c);
        } else {
            q.must.push(vec![c]);
        }
    }
    if q.must.is_empty() {
        return Err("a query needs at least one positive term".into());
    }
    Ok(q)
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// FTS5 MATCH syntax.
pub fn to_fts5(q: &Query) -> String {
    render_fts5(q, false)
}

/// FTS5 MATCH syntax where each term is `("=term" OR "term")`: with the vaultdb
/// tokenizer, `=` matches only the literal form, so literal matches score twice.
pub fn to_fts5_boosted(q: &Query) -> String {
    render_fts5(q, true)
}

fn render_fts5(q: &Query, boost: bool) -> String {
    let c = |c: &Clause| match c {
        Clause::Term(t) if boost => format!("({} OR {})", quote(&format!("={t}")), quote(t)),
        Clause::Term(t) => quote(t),
        Clause::Phrase(w) => quote(&w.join(" ")),
        Clause::Prefix(p) => format!("{}*", quote(p)),
    };
    let groups: Vec<String> = q
        .must
        .iter()
        .map(|g| format!("({})", g.iter().map(c).collect::<Vec<_>>().join(" OR ")))
        .collect();
    let mut s = groups.join(" AND ");
    if !q.not.is_empty() {
        s = format!(
            "{s} NOT ({})",
            q.not.iter().map(c).collect::<Vec<_>>().join(" OR ")
        );
    }
    s
}

/// A group as the user would write it: `4K`, `(resolución OR resolution)`.
pub fn group_text(group: &[Clause]) -> String {
    let c = |c: &Clause| match c {
        Clause::Term(t) => t.clone(),
        Clause::Phrase(w) => format!("\"{}\"", w.join(" ")),
        Clause::Prefix(p) => format!("{p}*"),
    };
    let parts: Vec<String> = group.iter().map(c).collect();
    if parts.len() == 1 {
        parts[0].clone()
    } else {
        format!("({})", parts.join(" OR "))
    }
}

/// All positive clauses as one OR-group: used to find the best section of a
/// document that matched as a whole.
pub fn any_positive(q: &Query) -> Query {
    Query {
        must: vec![q.must.iter().flatten().cloned().collect()],
        not: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_renders() {
        let q =
            parse("software \"gauge symmetry\" humor OR satire -politics prometaphys*").unwrap();
        assert_eq!(
            to_fts5(&q),
            "(\"software\") AND (\"gauge symmetry\") AND (\"humor\" OR \"satire\") AND (\"prometaphys\"*) NOT (\"politics\")"
        );
        assert_eq!(
            parse("impossibility-first").unwrap().must[0],
            vec![Clause::Phrase(vec!["impossibility".into(), "first".into()])]
        );
        assert!(parse("-only").is_err());
        // Flags are searched for, not excluded; a lone dash is ignored.
        assert_eq!(
            parse("--mode").unwrap().must,
            vec![vec![Clause::Term("mode".into())]]
        );
        let q = parse("xrandr --output - -wayland").unwrap();
        assert_eq!(q.must.len(), 2);
        assert_eq!(q.not, vec![Clause::Term("wayland".into())]);
        let q = parse("4K resolución OR resolution \"video mode\" OR xrand*").unwrap();
        let g: Vec<String> = q.must.iter().map(|g| group_text(g)).collect();
        assert_eq!(
            g,
            [
                "4K",
                "(resolución OR resolution)",
                "(\"video mode\" OR xrand*)"
            ]
        );
    }
}
