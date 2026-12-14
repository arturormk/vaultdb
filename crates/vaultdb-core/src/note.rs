//! One note, parsed: properties (§9) and structure (§10).
//!
//! Properties keep every scalar as text (late typing, §9.2): `quantity: 2` is
//! the string `"2"`; YAML nulls are JSON null. A note whose frontmatter cannot be
//! parsed is still a document (`fm_status = "error"`) with no properties (C27:
//! nothing makes a document inaccessible).

use std::ops::Range;

use serde_json::{Map, Value as Json};
use vaultdb_frontmatter::{Kind, Node, Style, Typed};

use crate::markdown::{Lines, structure, wikilinks_in};
pub use crate::markdown::{Link, LinkKind, Section, Tag, TagSource, Task};

/// One row of the `properties` relation: a property (`idx` = None) or one item
/// of a list property (`idx` = position).
#[derive(Debug, Clone, PartialEq)]
pub struct PropRow {
    pub key: String,
    pub idx: Option<i64>,
    /// Text of a scalar; JSON text of a list or map; None for null.
    pub value: Option<String>,
    /// text | list | map | null
    pub kind: &'static str,
}

#[derive(Debug, Clone)]
pub struct Note {
    /// `ok`, `none` (no frontmatter) or `error` (unparseable; see `fm_error`).
    pub fm_status: &'static str,
    pub fm_error: Option<String>,
    /// Properties as a JSON object.
    pub props: Json,
    pub prop_rows: Vec<PropRow>,
    /// Text of the frontmatter's string values, for full-text search.
    pub props_text: String,
    /// Markdown after the frontmatter.
    pub body: String,
    /// Line number of the body's first line.
    pub body_line: usize,
    pub lines: usize,
    pub sections: Vec<Section>,
    pub links: Vec<Link>,
    pub tags: Vec<Tag>,
    pub tasks: Vec<Task>,
}

fn to_json(n: &Node) -> Json {
    match &n.kind {
        Kind::Scalar(s) => {
            if s.style == Style::Plain && s.tag.is_none() && n.typed() == Typed::Null {
                Json::Null
            } else {
                Json::String(s.value.clone())
            }
        }
        Kind::Seq { items, .. } => Json::Array(items.iter().map(to_json).collect()),
        Kind::Map { entries, .. } => Json::Object(
            entries
                .iter()
                .map(|e| (e.key.clone(), to_json(&e.value)))
                .collect(),
        ),
        // Aliases are rare in vaults; resolving them can come later.
        Kind::Alias(_) => Json::Null,
    }
}

fn kind_of(j: &Json) -> &'static str {
    match j {
        Json::Null => "null",
        Json::Array(_) => "list",
        Json::Object(_) => "map",
        _ => "text",
    }
}

fn text_of(j: &Json) -> Option<String> {
    match j {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn strings(j: &Json, out: &mut Vec<String>) {
    match j {
        Json::String(s) => out.push(s.clone()),
        Json::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Json::Object(m) => m.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// Parse a note. `content` is the file's text.
/// Text values in a frontmatter value, with their byte ranges (what
/// [`strings`] reads from the JSON form).
fn scalars(n: &Node, out: &mut Vec<(String, Range<usize>)>) {
    match &n.kind {
        Kind::Scalar(sc) => {
            if to_json(n).is_string() {
                out.push((sc.value.clone(), n.start..n.end));
            }
        }
        Kind::Seq { items, .. } => items.iter().for_each(|x| scalars(x, out)),
        Kind::Map { entries, .. } => entries.iter().for_each(|e| scalars(&e.value, out)),
        Kind::Alias(_) => {}
    }
}

pub fn parse_note(content: &str) -> Note {
    let lines = Lines::new(content);
    let mut props = Map::new();
    // Per key: its line and the text values under it with their byte ranges.
    type KeyLine = (String, usize, Vec<(String, Range<usize>)>);
    let mut key_lines: Vec<KeyLine> = Vec::new();
    let (fm_status, fm_error, body_start) = match vaultdb_frontmatter::parse(content) {
        Ok(p) => {
            let body_start = p.split.close.as_ref().map_or(p.split.bom, |c| c.end);
            match p.frontmatter {
                Some(fm) => {
                    for e in &fm.entries {
                        props.insert(e.key.clone(), to_json(&e.value));
                        let mut vals = Vec::new();
                        scalars(&e.value, &mut vals);
                        key_lines.push((e.key.clone(), lines.line_of(e.key_range.start), vals));
                    }
                    ("ok", None, body_start)
                }
                None => ("none", None, body_start),
            }
        }
        // Unparseable frontmatter: the note is still indexed. Its body starts
        // after the closing fence when there is one.
        Err(e) => {
            let body_start = vaultdb_frontmatter::split(content)
                .ok()
                .and_then(|s| s.close.map(|c| c.end))
                .unwrap_or(0);
            ("error", Some(e.to_string()), body_start)
        }
    };
    let props = Json::Object(props);

    let mut prop_rows = Vec::new();
    for (k, v) in props.as_object().into_iter().flatten() {
        prop_rows.push(PropRow {
            key: k.clone(),
            idx: None,
            value: text_of(v),
            kind: kind_of(v),
        });
        if let Json::Array(items) = v {
            for (i, it) in items.iter().enumerate() {
                prop_rows.push(PropRow {
                    key: k.clone(),
                    idx: Some(i as i64),
                    value: text_of(it),
                    kind: kind_of(it),
                });
            }
        }
    }
    let mut texts = Vec::new();
    strings(&props, &mut texts);

    let mut s = structure(content, body_start, &lines);

    // Links and tags from properties.
    for (key, line, scalars) in &key_lines {
        for (v, range) in scalars {
            for (target, subpath, display) in wikilinks_in(v) {
                s.links.push(Link {
                    line: *line,
                    kind: LinkKind::Property,
                    embed: false,
                    target,
                    subpath,
                    display,
                    external: false,
                    span: range.clone(),
                });
            }
        }
        let mut vals = Vec::new();
        strings(&props[key], &mut vals);
        if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
            for v in &vals {
                for t in v
                    .split([',', ' '])
                    .map(|t| t.trim().trim_start_matches('#'))
                    .filter(|t| !t.is_empty())
                {
                    s.tags.push(Tag {
                        tag: t.to_string(),
                        source: TagSource::Frontmatter,
                        line: *line,
                    });
                }
            }
        }
    }
    s.links.sort_by_key(|l| l.line);
    s.tags.sort_by_key(|t| t.line);

    Note {
        fm_status,
        fm_error,
        props,
        prop_rows,
        props_text: texts.join("\n"),
        body: content[body_start..].to_string(),
        body_line: lines.line_of(body_start),
        lines: lines.count(content),
        sections: s.sections,
        links: s.links,
        tags: s.tags,
        tasks: s.tasks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_rows_and_structure() {
        let doc = "---\ntitle: USB-C Adapter\nquantity: 2\nlocation: \"[[Shelf A]]\"\ntags: [usb-c, '#video']\nnote:\n---\n# Specs\nSupports #4k output. See [[Monitors]].\n- [ ] test it\n";
        let n = parse_note(doc);
        assert_eq!(n.fm_status, "ok");
        assert_eq!(n.props["quantity"], "2"); // text: typed at query time
        assert_eq!(n.props["note"], Json::Null);
        let rows: Vec<_> = n
            .prop_rows
            .iter()
            .map(|r| (r.key.as_str(), r.idx, r.value.as_deref(), r.kind))
            .collect();
        assert!(rows.contains(&("tags", None, Some(r##"["usb-c","#video"]"##), "list")));
        assert!(rows.contains(&("tags", Some(1), Some("#video"), "text")));
        assert!(rows.contains(&("note", None, None, "null")));
        assert_eq!(n.body_line, 8);
        assert_eq!(n.lines, 10);
        let tags: Vec<_> = n
            .tags
            .iter()
            .map(|t| (t.tag.as_str(), t.source, t.line))
            .collect();
        assert_eq!(
            tags,
            [
                ("usb-c", TagSource::Frontmatter, 5),
                ("video", TagSource::Frontmatter, 5),
                ("4k", TagSource::Inline, 9)
            ]
        );
        let links: Vec<_> = n
            .links
            .iter()
            .map(|l| (l.kind, l.target.as_str(), l.line))
            .collect();
        assert_eq!(
            links,
            [
                (LinkKind::Property, "Shelf A", 4),
                (LinkKind::Wikilink, "Monitors", 9)
            ]
        );
        assert_eq!(n.sections[0].heading, "Specs");
        assert_eq!((n.sections[0].line_start, n.sections[0].line_end), (8, 10));
        assert_eq!(n.tasks[0].line, 10);
        assert!(n.props_text.contains("USB-C Adapter"));
    }

    #[test]
    fn broken_frontmatter_is_still_a_document() {
        let n = parse_note("---\na: [unclosed\n---\nBody #tag\n");
        assert_eq!(n.fm_status, "error");
        assert!(n.fm_error.is_some());
        assert_eq!(n.body, "Body #tag\n");
        assert_eq!(n.tags[0].tag, "tag");
        let n = parse_note("no frontmatter\n");
        assert_eq!((n.fm_status, n.body_line), ("none", 1));
    }
}
