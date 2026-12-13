//! Surgical edits of top-level frontmatter properties.

use crate::model::{Frontmatter, Kind, Node, Parsed, Style, parse};
use crate::render::{Rendered, Value, render_inline, render_key, render_value};
use crate::resolve::Typed;
use crate::{Error, Result};
use std::ops::Range;

/// An edit of one top-level property.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Set a property, creating it (and the frontmatter) if needed.
    Set { key: String, value: Value },
    /// Remove a property.
    Remove { key: String },
    /// Rename a property, keeping its value text untouched.
    Rename { from: String, to: String },
    /// Append an item to a list property. A missing or empty property becomes a list.
    Append { key: String, item: Value },
    /// Remove the item at `index` from a list property. Removing the last item leaves `[]`.
    RemoveItem { key: String, index: usize },
}

impl Op {
    fn key(&self) -> &str {
        match self {
            Op::Set { key, .. }
            | Op::Remove { key }
            | Op::Append { key, .. }
            | Op::RemoveItem { key, .. } => key,
            Op::Rename { from, .. } => from,
        }
    }
}

/// Apply one edit and return the new document.
///
/// The result is verified by re-parsing; on any doubt the edit is refused.
pub fn edit(doc: &str, op: &Op) -> Result<String> {
    let parsed = parse(doc)?;
    let (range, text) = plan(doc, &parsed, op)?;
    let mut out = String::with_capacity(doc.len() + text.len());
    out.push_str(&doc[..range.start]);
    out.push_str(&text);
    out.push_str(&doc[range.end..]);
    verify(doc, &parsed, op, &out)?;
    Ok(out)
}

/// Apply several edits in order. Either all succeed or an error is returned.
pub fn edit_all(doc: &str, ops: &[Op]) -> Result<String> {
    let mut cur = doc.to_string();
    for op in ops {
        cur = edit(&cur, op)?;
    }
    Ok(cur)
}

// ---------------------------------------------------------------------------
// Text helpers. Positions are byte offsets into the document.

fn line_start(doc: &str, pos: usize) -> usize {
    doc[..pos].rfind('\n').map_or(0, |i| i + 1)
}

/// Start of the line ending (or end of document) of the line containing `pos`.
fn line_content_end(doc: &str, pos: usize) -> usize {
    let nl = doc[pos..].find('\n').map_or(doc.len(), |i| pos + i);
    if nl > pos && doc.as_bytes()[nl - 1] == b'\r' {
        nl - 1
    } else {
        nl
    }
}

/// Start of the next line after the one containing `pos`. If `pos` is already
/// at the start of a line that follows consumed content, it is returned as is.
fn line_end_incl(doc: &str, pos: usize) -> usize {
    if pos > 0 && doc.as_bytes()[pos - 1] == b'\n' {
        return pos;
    }
    doc[pos..].find('\n').map_or(doc.len(), |i| pos + i + 1)
}

fn trim_end(doc: &str, start: usize, end: usize) -> usize {
    start
        + doc[start..end]
            .trim_end_matches([' ', '\t', '\r', '\n'])
            .len()
}

/// A `# comment` following `pos` on the same line, returned with its range.
fn trailing_comment(doc: &str, pos: usize) -> Option<Range<usize>> {
    let end = line_content_end(doc, pos);
    let rest = &doc[pos..end];
    let lead = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    rest[lead..].starts_with('#').then(|| pos + lead..end)
}

/// Offset of the `-` introducing a block sequence item that starts at `item_start`.
fn dash_of(doc: &str, item_start: usize) -> Result<usize> {
    let before = &doc[line_start(doc, item_start)..item_start];
    let t = before.trim_end_matches([' ', '\t']);
    if t.ends_with('-') && t[..t.len() - 1].chars().all(|c| c == ' ') {
        Ok(line_start(doc, item_start) + t.len() - 1)
    } else {
        Err(Error::Unsupported(
            "block sequence item not on its own '- ' line".into(),
        ))
    }
}

/// Indentation of the first block sequence's dashes, to match the document's style.
fn doc_seq_indent(doc: &str, fm: &Frontmatter) -> String {
    for e in &fm.entries {
        if let Kind::Seq { flow: false, items } = &e.value.kind
            && let Some(first) = items.first()
            && let Ok(d) = dash_of(doc, first.start)
        {
            return " ".repeat(d - line_start(doc, d));
        }
    }
    "  ".to_string()
}

fn render_entry(key: &str, value: &Value, seq_indent: &str, eol: &str) -> String {
    let mut s = render_key(key);
    s.push(':');
    match render_value(value, None, seq_indent, eol) {
        Rendered::Inline(t) if t.is_empty() => {}
        Rendered::Inline(t) => {
            s.push(' ');
            s.push_str(&t);
        }
        Rendered::Block(t) => s.push_str(&t),
    }
    s.push_str(eol);
    s
}

// ---------------------------------------------------------------------------
// Planning: compute one splice (range to replace, replacement text).

type Splice = (Range<usize>, String);

fn plan(doc: &str, parsed: &Parsed, op: &Op) -> Result<Splice> {
    let eol = parsed.split.eol;
    let Some(fm) = &parsed.frontmatter else {
        // No frontmatter: only creating properties is possible.
        let value = match op {
            Op::Set { value, .. } => value.clone(),
            Op::Append { item, .. } => Value::List(vec![item.clone()]),
            _ => return Err(Error::NotFound(op.key().to_string())),
        };
        let at = parsed.split.bom;
        let text = format!(
            "---{eol}{}---{eol}",
            render_entry(op.key(), &value, "  ", eol)
        );
        return Ok((at..at, text));
    };

    let key = op.key();
    if fm.count(key) > 1 {
        return Err(Error::Unsupported(format!("duplicate property {key}")));
    }
    let entry = fm.get(key);

    match op {
        Op::Set { value, .. } => match entry {
            None => {
                let at = fm.yaml.end;
                Ok((
                    at..at,
                    render_entry(key, value, &doc_seq_indent(doc, fm), eol),
                ))
            }
            Some(e) => plan_replace(doc, fm, e.colon_end, &e.value, value, eol),
        },
        Op::Remove { .. } => {
            let e = entry.ok_or_else(|| Error::NotFound(key.to_string()))?;
            if e.value.decorated {
                return Err(Error::Unsupported("anchored or tagged value".into()));
            }
            let start = line_start(doc, e.key_range.start);
            let end = line_end_incl(doc, e.value.end.max(e.colon_end));
            Ok((start..end, String::new()))
        }
        Op::Rename { to, .. } => {
            let e = entry.ok_or_else(|| Error::NotFound(key.to_string()))?;
            if to != key && fm.get(to).is_some() {
                return Err(Error::AlreadyExists(to.clone()));
            }
            Ok((e.key_range.clone(), render_key(to)))
        }
        Op::Append { item, .. } => {
            let Some(e) = entry else {
                return plan(
                    doc,
                    parsed,
                    &Op::Set {
                        key: key.into(),
                        value: Value::List(vec![item.clone()]),
                    },
                );
            };
            let v = &e.value;
            if v.is_null_empty() {
                return plan_replace(
                    doc,
                    fm,
                    e.colon_end,
                    v,
                    &Value::List(vec![item.clone()]),
                    eol,
                );
            }
            if v.decorated {
                return Err(Error::Unsupported("anchored or tagged value".into()));
            }
            match &v.kind {
                Kind::Seq { flow: true, items } => match items.last() {
                    None => {
                        let at = v.flow_close.expect("flow sequence has a close");
                        Ok((at..at, render_inline(item, None, true)))
                    }
                    Some(last) => Ok((
                        last.end..last.end,
                        format!(", {}", render_inline(item, None, true)),
                    )),
                },
                Kind::Seq { flow: false, items } => {
                    let last = items.last().expect("block sequences are never empty");
                    if !matches!(last.kind, Kind::Scalar(_) | Kind::Alias(_)) {
                        return Err(Error::Unsupported(
                            "appending to a list of collections".into(),
                        ));
                    }
                    // Copy the last item's "  - " prefix. An empty item (`  -`) has no
                    // space after its dash, so rebuild the prefix from the dash position.
                    let dash = dash_of(doc, last.start)?;
                    let gap = &doc[dash + 1..last.start];
                    let prefix = format!(
                        "{}{}",
                        &doc[line_start(doc, dash)..=dash],
                        if gap.is_empty() { " " } else { gap }
                    );
                    let at = line_end_incl(doc, last.end);
                    let mut line = format!("{prefix}{}", render_inline(item, None, false));
                    while line.ends_with(' ') {
                        line.pop();
                    }
                    line.push_str(eol);
                    Ok((at..at, line))
                }
                _ => Err(Error::TypeMismatch {
                    key: key.into(),
                    expected: "list",
                }),
            }
        }
        Op::RemoveItem { index, .. } => {
            let e = entry.ok_or_else(|| Error::NotFound(key.to_string()))?;
            let v = &e.value;
            let Kind::Seq { flow, items } = &v.kind else {
                return Err(Error::TypeMismatch {
                    key: key.into(),
                    expected: "list",
                });
            };
            if v.decorated {
                return Err(Error::Unsupported("anchored or tagged value".into()));
            }
            let index = *index;
            if index >= items.len() {
                return Err(Error::IndexOutOfRange {
                    key: key.into(),
                    index,
                });
            }
            if items.len() == 1 {
                return plan_replace(doc, fm, e.colon_end, v, &Value::List(vec![]), eol);
            }
            let item = &items[index];
            if *flow {
                if index + 1 < items.len() {
                    Ok((item.start..items[index + 1].start, String::new()))
                } else {
                    Ok((items[index - 1].end..item.end, String::new()))
                }
            } else {
                let dash = dash_of(doc, item.start)?;
                Ok((
                    line_start(doc, dash)..line_end_incl(doc, item.end),
                    String::new(),
                ))
            }
        }
    }
}

/// Replace the value `v` of a property whose `:` ends at `colon_end`.
fn plan_replace(
    doc: &str,
    fm: &Frontmatter,
    colon_end: usize,
    v: &Node,
    new: &Value,
    eol: &str,
) -> Result<Splice> {
    if v.decorated {
        return Err(Error::Unsupported("anchored or tagged value".into()));
    }
    let prefer = match &v.kind {
        Kind::Scalar(s) if matches!(s.style, Style::SingleQuoted | Style::DoubleQuoted) => {
            Some(s.style)
        }
        _ => None,
    };
    let seq_indent = match &v.kind {
        Kind::Seq { flow: false, items } => {
            let d = dash_of(doc, items[0].start)?;
            " ".repeat(d - line_start(doc, d))
        }
        _ => doc_seq_indent(doc, fm),
    };
    let rendered = render_value(new, prefer, &seq_indent, eol);
    let key_line_end = line_content_end(doc, colon_end);
    let on_key_line = v.is_null_empty() || v.start < key_line_end;
    let end = if v.is_null_empty() {
        colon_end
    } else {
        trim_end(doc, v.start, v.end)
    };

    if on_key_line {
        match rendered {
            Rendered::Inline(t) if v.is_null_empty() => Ok((
                colon_end..colon_end,
                if t.is_empty() { t } else { format!(" {t}") },
            )),
            Rendered::Inline(t) if t.is_empty() => Ok((colon_end..end, t)),
            Rendered::Inline(t) => Ok((v.start..end, t)),
            Rendered::Block(t) => match trailing_comment(doc, end) {
                // Keep a trailing comment on the key line rather than on the last item.
                Some(c) => Ok((colon_end..c.end, format!(" {}{t}", &doc[c]))),
                None => Ok((colon_end..end, t)),
            },
        }
    } else {
        // The value starts on a later line (block list or map, or a scalar on its own line).
        match rendered {
            Rendered::Inline(t) => {
                let mut s = String::new();
                if !t.is_empty() {
                    s.push(' ');
                    s.push_str(&t);
                }
                if let Some(c) = trailing_comment(doc, colon_end) {
                    s.push(' ');
                    s.push_str(&doc[c]);
                }
                Ok((colon_end..end, s))
            }
            Rendered::Block(t) => Ok((key_line_end..end, t)),
        }
    }
}

// ---------------------------------------------------------------------------
// Verification.

fn expected_after(before: Typed, op: &Op) -> Typed {
    let Typed::Map(mut m) = before else {
        unreachable!("frontmatter is a map")
    };
    let pos = m.iter().position(|(k, _)| k == op.key());
    match op {
        Op::Set { key, value } => match pos {
            Some(i) => m[i].1 = value.typed(),
            None => m.push((key.clone(), value.typed())),
        },
        Op::Remove { .. } => {
            m.remove(pos.expect("checked in plan"));
        }
        Op::Rename { to, .. } => m[pos.expect("checked in plan")].0 = to.clone(),
        Op::Append { key, item } => match pos {
            None => m.push((key.clone(), Typed::Seq(vec![item.typed()]))),
            Some(i) => match &mut m[i].1 {
                Typed::Seq(v) => v.push(item.typed()),
                other => *other = Typed::Seq(vec![item.typed()]),
            },
        },
        Op::RemoveItem { index, .. } => {
            if let Typed::Seq(v) = &mut m[pos.expect("checked in plan")].1 {
                v.remove(*index);
            }
        }
    }
    Typed::Map(m)
}

fn body_start(p: &Parsed) -> usize {
    p.split.close.as_ref().map_or(p.split.bom, |c| c.end)
}

fn verify(doc: &str, before: &Parsed, op: &Op, out: &str) -> Result<()> {
    let after =
        parse(out).map_err(|e| Error::Verification(format!("result does not parse: {e}")))?;
    let typed_before = before
        .frontmatter
        .as_ref()
        .map_or(Typed::Map(vec![]), Frontmatter::typed);
    let expected = expected_after(typed_before, op);
    let actual = after
        .frontmatter
        .as_ref()
        .map_or(Typed::Map(vec![]), Frontmatter::typed);
    if expected != actual {
        return Err(Error::Verification(format!(
            "expected {expected:?}, got {actual:?}"
        )));
    }
    if doc[body_start(before)..] != out[body_start(&after)..]
        || doc[..before.split.bom] != out[..after.split.bom]
    {
        return Err(Error::Verification(
            "text outside the frontmatter changed".into(),
        ));
    }
    Ok(())
}
