//! Markdown structure with source locations (§10): sections, links, tags and
//! tasks of a note's body, via `pulldown-cmark` (CommonMark, GFM task lists,
//! Obsidian wikilinks). Line numbers are 1-based and refer to the whole file.

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag as MdTag, TagEnd};

/// Byte offset → 1-based line number.
pub struct Lines {
    starts: Vec<usize>,
}

impl Lines {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Lines { starts }
    }
    pub fn line_of(&self, offset: usize) -> usize {
        self.starts.partition_point(|&s| s <= offset)
    }
    /// Number of lines (a trailing newline does not start a new line).
    pub fn count(&self, text: &str) -> usize {
        if text.is_empty() {
            0
        } else if text.ends_with('\n') {
            self.starts.len() - 1
        } else {
            self.starts.len()
        }
    }
    pub fn start(&self, line: usize) -> usize {
        self.starts[line - 1]
    }
}

/// A heading and the lines up to the next heading (any level).
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    /// Heading text; empty for the text before the first heading.
    pub heading: String,
    /// 1–6; 0 for the text before the first heading.
    pub level: u8,
    /// Inclusive line range, heading included.
    pub line_start: usize,
    pub line_end: usize,
    /// Last line of the heading itself (a setext heading spans two lines);
    /// `line_start - 1` for the text before the first heading.
    pub heading_end: usize,
    /// Markdown text of the section without its heading line(s).
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// `[[target]]`, `[[target|text]]`, `[[target#heading]]`
    Wikilink,
    /// `[text](target)`
    Markdown,
    /// A `[[target]]` inside a frontmatter value.
    Property,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Wikilink => "wikilink",
            LinkKind::Markdown => "markdown",
            LinkKind::Property => "property",
        }
    }
}

/// A link as written (§14: raw target kept; resolution is done against the
/// vault's files by [`crate::links::Resolver`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub line: usize,
    pub kind: LinkKind,
    /// `![[…]]` or `![…](…)`.
    pub embed: bool,
    /// Target without `#heading`/`#^block` (percent-decoded for Markdown links).
    pub target: String,
    /// `heading` or `^block`, without the `#`.
    pub subpath: Option<String>,
    /// Display text when it differs from the target.
    pub display: Option<String>,
    /// URL with a scheme (`https:`, `mailto:` …).
    pub external: bool,
    /// Byte range in the note's text: the whole link in the body
    /// (`[[…]]`, `[…](…)`), or the frontmatter value that holds a property
    /// link. Empty for links not read from a note.
    pub span: std::ops::Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagSource {
    Frontmatter,
    Inline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    /// Without the leading `#`, as written (Obsidian matches tags case-insensitively).
    pub tag: String,
    pub source: TagSource,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub line: usize,
    /// The character between the brackets: ' ' open, 'x' done.
    pub status: char,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Structure {
    pub sections: Vec<Section>,
    pub links: Vec<Link>,
    pub tags: Vec<Tag>,
    pub tasks: Vec<Task>,
}

fn has_scheme(s: &str) -> bool {
    match s.split_once(':') {
        Some((scheme, _)) => {
            scheme.len() > 1
                && scheme
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        }
        None => false,
    }
}

/// `%20` and friends.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Split `target#sub` into target and subpath.
pub fn split_subpath(t: &str) -> (String, Option<String>) {
    match t.split_once('#') {
        Some((a, b)) => (
            a.trim().to_string(),
            Some(b.trim().to_string()).filter(|s| !s.is_empty()),
        ),
        None => (t.trim().to_string(), None),
    }
}

/// Wikilinks inside a text (for frontmatter values): `[[target#sub|display]]`.
pub fn wikilinks_in(text: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let Some(j) = after.find("]]") else { break };
        let inner = &after[..j];
        let (t, display) = match inner.split_once('|') {
            Some((t, d)) => (t, Some(d.trim().to_string())),
            None => (inner, None),
        };
        let (target, sub) = split_subpath(t);
        out.push((target, sub, display));
        rest = &after[j + 2..];
    }
    out
}

/// Inline `#tags` in a run of text. `before` is the character preceding it.
fn tags_in(text: &str, before: Option<char>, mut push: impl FnMut(usize, String)) {
    let mut prev = before;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if c == '#' && prev.is_none_or(char::is_whitespace) {
            let start = i + 1;
            let mut end = start;
            while let Some(&(j, d)) = iter.peek() {
                if d.is_alphanumeric() || "_-/".contains(d) {
                    end = j + d.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            let tag = text[start..end].trim_end_matches('/');
            // Obsidian: at least one non-digit (`#2024` is not a tag).
            if !tag.is_empty() && !tag.chars().all(|c| c.is_ascii_digit()) {
                push(i, tag.to_string());
            }
            prev = text[..end].chars().last();
            continue;
        }
        prev = Some(c);
    }
}

/// Parse the body of a note (the bytes from `body_start`, after the frontmatter).
pub fn structure(content: &str, body_start: usize, lines: &Lines) -> Structure {
    let body = &content[body_start..];
    let mut s = Structure::default();
    let opts = Options::ENABLE_TASKLISTS
        | Options::ENABLE_WIKILINKS
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH;
    let mut code_depth = 0usize;
    // Open heading: (level, line_start, heading byte end, text)
    let mut heading: Option<(u8, usize, usize, String)> = None;
    // Headings found: (level, text, first line, last line of the heading itself)
    let mut heads: Vec<(u8, String, usize, usize)> = Vec::new();
    // Open link: (index in s.links, collected text)
    let mut link: Option<(usize, String)> = None;

    for (ev, range) in Parser::new_ext(body, opts).into_offset_iter() {
        let at = body_start + range.start;
        match ev {
            Event::Start(MdTag::Heading { level, .. }) => {
                heading = Some((
                    level as u8,
                    lines.line_of(at),
                    body_start + range.end,
                    String::new(),
                ));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, start, end, text)) = heading.take() {
                    let last = lines.line_of(end.saturating_sub(1).max(at));
                    heads.push((level, text.trim().to_string(), start, last));
                }
            }
            Event::Start(MdTag::CodeBlock(_)) => code_depth += 1,
            Event::End(TagEnd::CodeBlock) => code_depth = code_depth.saturating_sub(1),
            Event::Start(MdTag::Link {
                link_type,
                ref dest_url,
                ..
            })
            | Event::Start(MdTag::Image {
                link_type,
                ref dest_url,
                ..
            }) => {
                let embed = matches!(ev, Event::Start(MdTag::Image { .. }));
                let span = at..body_start + range.end;
                let l = make_link(link_type, dest_url, embed, lines.line_of(at), span);
                s.links.push(l);
                link = Some((s.links.len() - 1, String::new()));
            }
            Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => {
                if let Some((i, text)) = link.take() {
                    let l = &mut s.links[i];
                    let text = text.trim();
                    let as_written = match l.kind {
                        LinkKind::Wikilink => {
                            text == l.target
                                || text.is_empty()
                                || text
                                    == format!(
                                        "{}#{}",
                                        l.target,
                                        l.subpath.clone().unwrap_or_default()
                                    )
                        }
                        _ => text.is_empty() || text == l.target,
                    };
                    if !as_written {
                        l.display = Some(text.to_string());
                    }
                }
            }
            Event::TaskListMarker(_) => {
                let line = lines.line_of(at);
                let status = content[at..].chars().nth(1).unwrap_or(' ');
                let line_end = content[at..].find('\n').map_or(content.len(), |i| at + i);
                let after = content[at..line_end]
                    .find(']')
                    .map_or(line_end, |i| at + i + 1);
                s.tasks.push(Task {
                    line,
                    status,
                    text: content[after..line_end].trim().to_string(),
                });
            }
            Event::Text(ref t) | Event::Code(ref t) => {
                let t: &CowStr = t;
                if let Some((_, _, _, h)) = heading.as_mut() {
                    h.push_str(t);
                }
                if let Some((_, lt)) = link.as_mut() {
                    lt.push_str(t);
                }
                if code_depth == 0 && matches!(ev, Event::Text(_)) {
                    // Use the source text (offsets are exact) to see what precedes it.
                    let src = &content[at..(body_start + range.end).min(content.len())];
                    let before = content[..at].chars().last();
                    tags_in(src, before, |i, tag| {
                        s.tags.push(Tag {
                            tag,
                            source: TagSource::Inline,
                            line: lines.line_of(at + i),
                        });
                    });
                }
            }
            _ => {}
        }
    }

    // Sections: from each heading to the line before the next one.
    let first = lines.line_of(body_start);
    let last = lines.count(content).max(first.saturating_sub(1));
    let text_of = |from: usize, to: usize| -> String {
        if from > to || from > last {
            return String::new();
        }
        let a = lines.start(from);
        let b = if to >= last {
            content.len()
        } else {
            lines.start(to + 1)
        };
        content[a..b].to_string()
    };
    let pre_end = heads.first().map_or(last, |h| h.2 - 1);
    let pre = text_of(first, pre_end);
    if !pre.trim().is_empty() {
        s.sections.push(Section {
            heading: String::new(),
            level: 0,
            line_start: first,
            line_end: pre_end,
            heading_end: first - 1,
            text: pre,
        });
    }
    for (i, (level, text, start, head_last)) in heads.iter().enumerate() {
        let end = heads.get(i + 1).map_or(last, |n| n.2 - 1).max(*head_last);
        s.sections.push(Section {
            heading: text.clone(),
            level: *level,
            line_start: *start,
            line_end: end,
            heading_end: *head_last,
            text: text_of(head_last + 1, end),
        });
    }
    s
}

fn make_link(
    link_type: LinkType,
    dest: &str,
    embed: bool,
    line: usize,
    span: std::ops::Range<usize>,
) -> Link {
    match link_type {
        LinkType::WikiLink { .. } => {
            // In a table, `[[Note\|text]]` escapes the pipe; the backslash is
            // not part of the target.
            let dest = dest.strip_suffix('\\').unwrap_or(dest);
            let (target, subpath) = split_subpath(dest);
            Link {
                line,
                kind: LinkKind::Wikilink,
                embed,
                target,
                subpath,
                display: None,
                external: false,
                span,
            }
        }
        _ => {
            let external = has_scheme(dest) || matches!(link_type, LinkType::Email);
            let (target, subpath) = if external {
                (dest.to_string(), None)
            } else {
                split_subpath(&percent_decode(dest))
            };
            Link {
                line,
                kind: LinkKind::Markdown,
                embed,
                target,
                subpath,
                display: None,
                external,
                span,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(doc: &str) -> Structure {
        structure(doc, 0, &Lines::new(doc))
    }

    #[test]
    fn sections_with_line_ranges() {
        let doc = "intro\n\n# One\ntext\n```\n# not a heading\n```\n## Two\nmore\n";
        let s = parse(doc).sections;
        let got: Vec<_> = s
            .iter()
            .map(|x| (x.heading.as_str(), x.level, x.line_start, x.line_end))
            .collect();
        assert_eq!(got, [("", 0, 1, 2), ("One", 1, 3, 7), ("Two", 2, 8, 9)]);
        assert_eq!(s[1].text, "text\n```\n# not a heading\n```\n");
    }

    #[test]
    fn links_of_every_kind() {
        let doc = "See [[Note]], [[Folder/Other#Part|shown]] and ![[img.png]].\n\
                   [md](Sub/My%20File.md#h) [web](https://example.com) <mailto:a@b.c>\n";
        let l = parse(doc).links;
        let got: Vec<_> = l
            .iter()
            .map(|x| {
                (
                    x.kind,
                    x.embed,
                    x.target.as_str(),
                    x.subpath.as_deref(),
                    x.display.as_deref(),
                    x.external,
                    x.line,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (LinkKind::Wikilink, false, "Note", None, None, false, 1),
                (
                    LinkKind::Wikilink,
                    false,
                    "Folder/Other",
                    Some("Part"),
                    Some("shown"),
                    false,
                    1
                ),
                (LinkKind::Wikilink, true, "img.png", None, None, false, 1),
                (
                    LinkKind::Markdown,
                    false,
                    "Sub/My File.md",
                    Some("h"),
                    Some("md"),
                    false,
                    2
                ),
                (
                    LinkKind::Markdown,
                    false,
                    "https://example.com",
                    None,
                    Some("web"),
                    true,
                    2
                ),
                (
                    LinkKind::Markdown,
                    false,
                    "mailto:a@b.c",
                    None,
                    None,
                    true,
                    2
                ),
            ]
        );
    }

    #[test]
    fn tags_outside_code_only() {
        let doc = "# Head #topic\nText #alpha/beta, #2024 and a#b.\n`#code` and\n```\n#fenced\n```\n#última\n";
        let t: Vec<_> = parse(doc)
            .tags
            .into_iter()
            .map(|t| (t.tag, t.line))
            .collect();
        assert_eq!(
            t,
            [
                ("topic".to_string(), 1),
                ("alpha/beta".to_string(), 2),
                ("última".to_string(), 7)
            ]
        );
    }

    #[test]
    fn tasks() {
        let doc = "- [ ] open one\n- [x] done\n  - [-] cancelled?\n* not a task\n";
        let t: Vec<_> = parse(doc)
            .tasks
            .into_iter()
            .map(|t| (t.line, t.status, t.text))
            .collect();
        assert_eq!(t[0], (1, ' ', "open one".to_string()));
        assert_eq!(t[1], (2, 'x', "done".to_string()));
    }

    #[test]
    fn property_wikilinks() {
        assert_eq!(
            wikilinks_in("[[Shelf A#Top|top shelf]] and [[B]]"),
            [
                (
                    "Shelf A".to_string(),
                    Some("Top".to_string()),
                    Some("top shelf".to_string())
                ),
                ("B".to_string(), None, None)
            ]
        );
    }
}
