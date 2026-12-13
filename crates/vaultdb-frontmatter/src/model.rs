//! Span-preserving model of a frontmatter block.

use crate::resolve::{Typed, resolve_plain};
use crate::split::{Split, split};
use crate::{Error, Result};
use saphyr_parser::{Event, Parser, ScalarStyle};
use std::ops::Range;

/// How a scalar was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

impl From<ScalarStyle> for Style {
    fn from(s: ScalarStyle) -> Self {
        match s {
            ScalarStyle::Plain => Style::Plain,
            ScalarStyle::SingleQuoted => Style::SingleQuoted,
            ScalarStyle::DoubleQuoted => Style::DoubleQuoted,
            ScalarStyle::Literal => Style::Literal,
            ScalarStyle::Folded => Style::Folded,
        }
    }
}

/// A scalar: its decoded value and how it was written. The raw text is
/// `&doc[node.start..node.end]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Scalar {
    pub value: String,
    pub style: Style,
    /// Explicit tag, e.g. `tag:yaml.org,2002:str` for `!!str`.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Scalar(Scalar),
    Seq { flow: bool, items: Vec<Node> },
    Map { flow: bool, entries: Vec<Entry> },
    Alias(usize),
}

/// A YAML node with its byte range in the document.
///
/// `start..end` covers the node's text exactly, without trailing comments.
/// Block scalars (`|`, `>`) are the exception: their range runs to the start of
/// the next line after their content and so may include trailing blank lines.
/// A null value written as nothing (`key:`) has an empty range right after the colon.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    /// Has an anchor (`&a`) or an explicit tag (`!!str`).
    pub decorated: bool,
    /// For flow collections: byte offset of the closing `]` or `}`.
    pub flow_close: Option<usize>,
}

impl Node {
    pub fn is_null_empty(&self) -> bool {
        matches!(&self.kind, Kind::Scalar(s) if s.style == Style::Plain && s.value.is_empty())
            && self.start == self.end
    }

    /// Typed value, as a YAML 1.2 loader would produce.
    pub fn typed(&self) -> Typed {
        match &self.kind {
            Kind::Scalar(s) if s.tag.as_deref() == Some("tag:yaml.org,2002:str") => {
                Typed::Str(s.value.clone())
            }
            Kind::Scalar(s) if s.style == Style::Plain => resolve_plain(&s.value),
            Kind::Scalar(s) => Typed::Str(s.value.clone()),
            Kind::Seq { items, .. } => Typed::Seq(items.iter().map(Node::typed).collect()),
            Kind::Map { entries, .. } => Typed::Map(
                entries
                    .iter()
                    .map(|e| (e.key.clone(), e.value.typed()))
                    .collect(),
            ),
            Kind::Alias(id) => Typed::Alias(*id),
        }
    }
}

/// A `key: value` pair.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: String,
    pub key_style: Style,
    /// Byte range of the key's text.
    pub key_range: Range<usize>,
    /// Byte offset just after the `:` separator.
    pub colon_end: usize,
    pub value: Node,
}

/// The parsed top-level frontmatter mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct Frontmatter {
    pub entries: Vec<Entry>,
    /// Byte range of the YAML text between the fences.
    pub yaml: Range<usize>,
}

impl Frontmatter {
    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn count(&self, key: &str) -> usize {
        self.entries.iter().filter(|e| e.key == key).count()
    }

    pub fn typed(&self) -> Typed {
        Typed::Map(
            self.entries
                .iter()
                .map(|e| (e.key.clone(), e.value.typed()))
                .collect(),
        )
    }
}

/// A parsed document.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub split: Split,
    /// `None` when the document has no frontmatter.
    pub frontmatter: Option<Frontmatter>,
}

/// Parse a Markdown document's frontmatter.
pub fn parse(doc: &str) -> Result<Parsed> {
    let split = split(doc)?;
    let Some(yaml) = split.yaml.clone() else {
        return Ok(Parsed {
            split,
            frontmatter: None,
        });
    };
    let entries = parse_yaml(doc, yaml.clone())?;
    Ok(Parsed {
        split,
        frontmatter: Some(Frontmatter { entries, yaml }),
    })
}

struct Builder<'a> {
    doc: &'a str,
    /// (event, start byte, end byte)
    events: Vec<(Event<'a>, usize, usize)>,
    pos: usize,
}

fn parse_yaml(doc: &str, yaml: Range<usize>) -> Result<Vec<Entry>> {
    let text = &doc[yaml.clone()];
    // Marker indices are in characters; convert them to byte offsets in `doc`.
    let byte_of: Vec<usize> = text
        .char_indices()
        .map(|(b, _)| yaml.start + b)
        .chain(std::iter::once(yaml.end))
        .collect();
    let line_offset = doc[..yaml.start].matches('\n').count();
    let mut events = Vec::new();
    for ev in Parser::new_from_str(text) {
        match ev {
            Ok((e, sp)) => events.push((e, byte_of[sp.start.index()], byte_of[sp.end.index()])),
            Err(e) => {
                return Err(Error::Syntax {
                    line: e.marker().line() + line_offset,
                    col: e.marker().col() + 1,
                    msg: e.info().to_string(),
                });
            }
        }
    }
    let mut b = Builder {
        doc,
        events,
        pos: 0,
    };
    b.expect(|e| matches!(e, Event::StreamStart))?;
    match b.peek() {
        Some(Event::StreamEnd) | None => return Ok(Vec::new()),
        _ => {}
    }
    b.expect(|e| matches!(e, Event::DocumentStart(_)))?;
    let entries = match b.peek() {
        Some(Event::MappingStart(..)) => {
            let node = b.node()?;
            match node.kind {
                Kind::Map {
                    flow: false,
                    entries,
                } => entries,
                Kind::Map { flow: true, .. } => {
                    return Err(Error::Unsupported("top-level flow mapping".into()));
                }
                _ => unreachable!(),
            }
        }
        // A frontmatter with only comments or blank lines.
        Some(Event::Scalar(v, ScalarStyle::Plain, 0, None)) if v.is_empty() => {
            b.pos += 1;
            Vec::new()
        }
        Some(Event::DocumentEnd) => Vec::new(),
        _ => return Err(Error::Unsupported("frontmatter is not a mapping".into())),
    };
    b.expect(|e| matches!(e, Event::DocumentEnd))?;
    match b.peek() {
        Some(Event::StreamEnd) => Ok(entries),
        _ => Err(Error::Unsupported("more than one YAML document".into())),
    }
}

impl<'a> Builder<'a> {
    fn peek(&self) -> Option<&Event<'a>> {
        self.events.get(self.pos).map(|(e, _, _)| e)
    }

    fn expect(&mut self, f: impl Fn(&Event) -> bool) -> Result<()> {
        match self.events.get(self.pos) {
            Some((e, _, _)) if f(e) => {
                self.pos += 1;
                Ok(())
            }
            other => Err(Error::Unsupported(format!(
                "unexpected YAML event {:?}",
                other.map(|x| &x.0)
            ))),
        }
    }

    /// End of a quoted scalar starting at (or, with an anchor or tag, after) `start`.
    fn quoted_end(&self, start: usize, quote: char) -> Result<usize> {
        let s = self.doc;
        let open = s[start..]
            .find(quote)
            .map(|i| start + i)
            .ok_or_else(|| Error::Unsupported("quoted scalar without quote".into()))?;
        let bytes = s.as_bytes();
        let mut i = open + 1;
        while i < bytes.len() {
            match (quote, bytes[i]) {
                ('"', b'\\') => i += 2,
                ('"', b'"') => return Ok(i + 1),
                ('\'', b'\'') if bytes.get(i + 1) == Some(&b'\'') => i += 2,
                ('\'', b'\'') => return Ok(i + 1),
                _ => i += 1,
            }
        }
        Err(Error::Unsupported("unterminated quoted scalar".into()))
    }

    fn node(&mut self) -> Result<Node> {
        let (ev, start, end) = self.events[self.pos].clone();
        self.pos += 1;
        match ev {
            Event::Scalar(value, style, anchor, tag) => {
                let style = Style::from(style);
                let decorated = anchor != 0 || tag.is_some();
                let tag = tag.map(|t| format!("{}{}", t.handle, t.suffix));
                let (start, end) = match style {
                    Style::SingleQuoted => (start, self.quoted_end(start, '\'')?),
                    Style::DoubleQuoted => (start, self.quoted_end(start, '"')?),
                    // Null written as nothing: the parser puts an empty span on the colon.
                    Style::Plain if value.is_empty() && start == end && !decorated => {
                        let after = self.after_colon(start);
                        (after, after)
                    }
                    _ => (start, end),
                };
                Ok(Node {
                    kind: Kind::Scalar(Scalar {
                        value: value.into_owned(),
                        style,
                        tag,
                    }),
                    start,
                    end,
                    decorated,
                    flow_close: None,
                })
            }
            Event::Alias(id) => Ok(Node {
                kind: Kind::Alias(id),
                start,
                end,
                decorated: false,
                flow_close: None,
            }),
            Event::SequenceStart(anchor, tag) => {
                let flow = self.doc[start..end].starts_with('[');
                let mut items = Vec::new();
                loop {
                    if let Some(Event::SequenceEnd) = self.peek() {
                        break;
                    }
                    items.push(self.node()?);
                }
                let (_, close_start, close_end) = self.events[self.pos].clone();
                self.pos += 1;
                let (node_end, flow_close) = if flow {
                    (close_end, Some(close_start))
                } else {
                    (items.iter().map(|n| n.end).max().unwrap_or(start), None)
                };
                let node_start = if flow {
                    start
                } else {
                    items.first().map_or(start, |n| n.start).min(start)
                };
                Ok(Node {
                    kind: Kind::Seq { flow, items },
                    start: node_start,
                    end: node_end,
                    decorated: anchor != 0 || tag.is_some(),
                    flow_close,
                })
            }
            Event::MappingStart(anchor, tag) => {
                let flow = self.doc[start..end].starts_with('{');
                let mut entries: Vec<Entry> = Vec::new();
                loop {
                    if let Some(Event::MappingEnd) = self.peek() {
                        break;
                    }
                    let key = self.node()?;
                    let Kind::Scalar(k) = &key.kind else {
                        return Err(Error::Unsupported(
                            "complex (non-scalar) mapping key".into(),
                        ));
                    };
                    if key.decorated {
                        return Err(Error::Unsupported("anchored or tagged mapping key".into()));
                    }
                    let colon_end = self.colon_after(key.end)?;
                    let value = self.node()?;
                    entries.push(Entry {
                        key: k.value.clone(),
                        key_style: k.style,
                        key_range: key.start..key.end,
                        colon_end,
                        value,
                    });
                }
                let (_, close_start, close_end) = self.events[self.pos].clone();
                self.pos += 1;
                let (node_end, flow_close) = if flow {
                    (close_end, Some(close_start))
                } else {
                    (
                        entries
                            .iter()
                            .map(|e| e.value.end.max(e.colon_end))
                            .max()
                            .unwrap_or(start),
                        None,
                    )
                };
                Ok(Node {
                    kind: Kind::Map { flow, entries },
                    start,
                    end: node_end,
                    decorated: anchor != 0 || tag.is_some(),
                    flow_close,
                })
            }
            other => Err(Error::Unsupported(format!(
                "unexpected YAML event {other:?}"
            ))),
        }
    }

    /// Offset just after the `:` that follows a key ending at `key_end`.
    fn colon_after(&self, key_end: usize) -> Result<usize> {
        let rest = &self.doc[key_end..];
        let skipped = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if rest[skipped..].starts_with(':') {
            Ok(key_end + skipped + 1)
        } else {
            Err(Error::Unsupported(
                "mapping key without ':' separator".into(),
            ))
        }
    }

    /// The parser reports an empty null value as an empty span at the colon;
    /// move it to just after the colon.
    fn after_colon(&self, at: usize) -> usize {
        if self.doc[at..].starts_with(':') {
            at + 1
        } else {
            at
        }
    }
}
