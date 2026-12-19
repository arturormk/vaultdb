//! Updating links when files move or are renamed (§14).
//!
//! [`relink`] rewrites the links of one note so that every link that pointed
//! to a file still points to it after the moves, and nothing else changes.
//!
//! - Which links: every link that resolves to a file before the moves (with
//!   the old set of paths) and would not resolve to the same file after them
//!   as it is written. That includes links to a moved file, relative Markdown
//!   links of a note that moved itself, and links that a new name would make
//!   ambiguous.
//! - How: only the link's own text changes, at the byte range the parser
//!   found it (`[[…]]`, `[…](…)`, or the frontmatter value). The form is kept:
//!   a wikilink stays a wikilink, with its heading, block and display text; it
//!   gets the shortest target that resolves to the file uniquely (a full vault
//!   path stays a full path). A Markdown link gets the path relative to the
//!   note, encoded as before.
//! - Check: after each rewrite the note is parsed again. The rewritten link
//!   must resolve to the moved file; every other link, the properties, tags,
//!   tasks and headings must be as before. A rewrite that fails the check is
//!   not made; the link is reported as one that could not be updated, with
//!   the reason.
//!
//! Links that the parsers do not see (HTML, plugin syntax, plain text) are
//! neither updated nor reported here.

use std::collections::HashMap;
use std::ops::Range;

use crate::links::{Resolution, Resolver, is_relative};
use crate::markdown::{Link, LinkKind};
use crate::note::{Note, parse_note};

/// A link that was rewritten.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub line: usize,
    /// The text of the link (or frontmatter value) before and after.
    pub old: String,
    pub new: String,
}

/// A link that should change but could not be rewritten exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct Unfixed {
    pub line: usize,
    pub text: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Relinked {
    pub content: String,
    pub changes: Vec<Change>,
    pub unfixed: Vec<Unfixed>,
}

/// One link to rewrite: its target as parsed, and the file it must reach.
struct Job {
    link: Link,
    want: String,
    new_target: String,
}

/// Rewrite the links of the note `content`, at `source` before the moves and
/// at `source_after` after them. `before` and `after` resolve against the
/// vault's paths before and after; `moved` maps old paths to new ones.
pub fn relink(
    content: &str,
    source: &str,
    source_after: &str,
    before: &Resolver,
    after: &Resolver,
    moved: &HashMap<String, String>,
) -> Relinked {
    let note = parse_note(content);
    let mut jobs: Vec<Job> = Vec::new();
    for link in &note.links {
        let Resolution::Resolved(p) = before.resolve(source, link) else {
            continue;
        };
        let want = moved.get(&p).cloned().unwrap_or(p.clone());
        if after.resolve(source_after, link) == Resolution::Resolved(want.clone()) {
            continue;
        }
        let new_target = match link.kind {
            LinkKind::Wikilink | LinkKind::Property => {
                wiki_target(link, &p, &want, source_after, after)
            }
            LinkKind::Markdown => md_target(link, &want, source_after, after),
        };
        jobs.push(Job {
            link: link.clone(),
            want,
            new_target,
        });
    }

    // By span, last first, so earlier spans keep their offsets.
    let mut spans: Vec<Range<usize>> = jobs.iter().map(|j| j.link.span.clone()).collect();
    spans.sort_by_key(|r| std::cmp::Reverse(r.start));
    spans.dedup();

    let mut out = Relinked {
        content: content.to_string(),
        changes: Vec::new(),
        unfixed: Vec::new(),
    };
    let mut cur_note = note;
    for span in spans {
        let here: Vec<&Job> = jobs.iter().filter(|j| j.link.span == span).collect();
        let line = here[0].link.line;
        let old = content[span.clone()].to_string();
        let unfixed = |reason: &str| Unfixed {
            line,
            text: old.clone(),
            reason: reason.to_string(),
        };
        let new = match here[0].link.kind {
            LinkKind::Wikilink => rewrite_wikilink(&old, &here),
            LinkKind::Property => rewrite_property(&old, &here),
            LinkKind::Markdown => rewrite_markdown(&old, &here[0].new_target, &here[0].want),
        };
        let new = match new {
            Ok(n) => n,
            Err(reason) => {
                out.unfixed.push(unfixed(&reason));
                continue;
            }
        };
        let mut candidate = out.content.clone();
        candidate.replace_range(span.clone(), &new);
        let shift = new.len() as isize - old.len() as isize;
        match check(
            &cur_note,
            &candidate,
            &span,
            shift,
            &here,
            source_after,
            after,
        ) {
            Ok(n) => {
                out.content = candidate;
                cur_note = n;
                out.changes.push(Change { line, old, new });
            }
            Err(reason) => out.unfixed.push(unfixed(&reason)),
        }
    }
    out.changes.reverse();
    out.unfixed.reverse();
    out
}

fn strip_md(p: &str) -> &str {
    // By bytes: `.md` is ASCII, but the name before it may not be.
    match p.len().checked_sub(3) {
        Some(i) if i > 0 && p.as_bytes()[i..].eq_ignore_ascii_case(b".md") => &p[..i],
        _ => p,
    }
}

/// The wikilink target for `want`: a full vault path if the link was written
/// as the full path of `old`, a path relative to the note if it was written
/// relative (`./`, `../`), else the shortest path suffix that resolves to
/// `want` alone. `.md` only if the link had it.
fn wiki_target(link: &Link, old: &str, want: &str, source_after: &str, after: &Resolver) -> String {
    let written = link.target.trim_start_matches('/');
    let had_md = strip_md(written).len() != written.len();
    let base = if had_md { want } else { strip_md(want) };
    if is_relative(&link.target) {
        let rel = relative(source_after, base);
        return if rel.starts_with("../") {
            rel
        } else {
            format!("./{rel}")
        };
    }
    let full = written.contains('/') && strip_md(written).eq_ignore_ascii_case(strip_md(old));
    if full {
        let slash = if link.target.starts_with('/') {
            "/"
        } else {
            ""
        };
        return format!("{slash}{base}");
    }
    let parts: Vec<&str> = base.split('/').collect();
    for k in 1..=parts.len() {
        let cand = parts[parts.len() - k..].join("/");
        let probe = Link {
            target: cand.clone(),
            ..link.clone()
        };
        if after.resolve(source_after, &probe) == Resolution::Resolved(want.to_string()) {
            return cand;
        }
    }
    base.to_string()
}

/// The shortest wikilink target that reaches `path` alone from `source`
/// (`.md` left out for notes): what a new link or embed to it should say.
pub fn shortest_target(path: &str, source: &str, resolver: &Resolver) -> String {
    let probe = Link {
        line: 0,
        kind: LinkKind::Wikilink,
        embed: false,
        target: String::new(),
        subpath: None,
        display: None,
        external: false,
        span: 0..0,
    };
    wiki_target(&probe, "", path, source, resolver)
}

/// `want` relative to the folder of `source_after`; or, for a link written
/// as a bare file name, the new file name if it still finds the file alone.
fn md_target(link: &Link, want: &str, source_after: &str, after: &Resolver) -> String {
    if !link.target.contains('/') {
        let name = want.rsplit('/').next().unwrap_or(want);
        let probe = Link {
            target: name.to_string(),
            ..link.clone()
        };
        if after.resolve(source_after, &probe) == Resolution::Resolved(want.to_string()) {
            return name.to_string();
        }
    }
    relative(source_after, want)
}

/// The path `want` relative to the folder of the note `source`.
fn relative(source: &str, want: &str) -> String {
    let from: Vec<&str> = source.split('/').collect();
    let from = &from[..from.len() - 1];
    let to: Vec<&str> = want.split('/').collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(a, b)| a == b)
        .count()
        .min(to.len() - 1);
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    parts.extend(&to[common..]);
    parts.join("/")
}

/// The target part of a wikilink's inner text (`name` of `name#sub|text`):
/// its byte range within `inner`.
fn wiki_name(inner: &str) -> Range<usize> {
    let mut end = inner.find('|').unwrap_or(inner.len());
    // `\|` in a table: the backslash belongs to the separator.
    if inner[..end].ends_with('\\') && end < inner.len() {
        end -= 1;
    }
    let end = inner[..end].find('#').unwrap_or(end);
    let name = &inner[..end];
    let start = name.len() - name.trim_start().len();
    start..name.trim_end().len().max(start)
}

fn rewrite_wikilink(old: &str, jobs: &[&Job]) -> Result<String, String> {
    let open = old.find("[[").ok_or("not written as [[…]]")?;
    let close = old
        .rfind("]]")
        .filter(|&c| c > open)
        .ok_or("not written as [[…]]")?;
    let inner = &old[open + 2..close];
    let name = wiki_name(inner);
    let mut new = old.to_string();
    new.replace_range(
        open + 2 + name.start..open + 2 + name.end,
        &jobs[0].new_target,
    );
    Ok(new)
}

fn rewrite_property(old: &str, jobs: &[&Job]) -> Result<String, String> {
    let quote = old.chars().next().filter(|c| *c == '"' || *c == '\'');
    let escape = |s: &str| match quote {
        Some('"') => s.replace('\\', "\\\\").replace('"', "\\\""),
        Some('\'') => s.replace('\'', "''"),
        _ => s.to_string(),
    };
    let mut new = String::new();
    let mut rest = old;
    let mut done = 0;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let Some(j) = after.find("]]") else { break };
        let inner = &after[..j];
        let name = wiki_name(inner);
        new.push_str(&rest[..i + 2]);
        match jobs
            .iter()
            .find(|job| job.link.target == inner[name.clone()])
        {
            Some(job) => {
                new.push_str(&inner[..name.start]);
                new.push_str(&escape(&job.new_target));
                new.push_str(&inner[name.end..]);
                done += 1;
            }
            None => new.push_str(inner),
        }
        new.push_str("]]");
        rest = &after[j + 2..];
    }
    new.push_str(rest);
    if done == 0 {
        return Err("the property value writes the link with escapes".into());
    }
    Ok(new)
}

/// Percent-encode what a Markdown link destination cannot hold as is.
fn md_encode(p: &str) -> String {
    let mut out = String::new();
    for c in p.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '%' => out.push_str("%25"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            _ => out.push(c),
        }
    }
    out
}

/// `rel` is the target relative to the note, `want` its vault path (for links
/// written from the vault root, `/…`).
fn rewrite_markdown(old: &str, rel: &str, want: &str) -> Result<String, String> {
    // The text in brackets, then `(destination "title")`.
    let b = old.as_bytes();
    let mut i = old.find('[').ok_or("not written as [text](target)")? + 1;
    let mut depth = 1;
    while i < b.len() && depth > 0 {
        match b[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    if b.get(i) != Some(&b'(') {
        return Err("a reference-style link: its target is defined elsewhere in the note".into());
    }
    let mut start = i + 1;
    while b.get(start).is_some_and(|c| c.is_ascii_whitespace()) {
        start += 1;
    }
    let (dest, angle) = if b.get(start) == Some(&b'<') {
        let end = old[start..].find('>').ok_or("unclosed <")? + start;
        (start + 1..end, true)
    } else {
        let mut end = start;
        let mut paren = 0;
        while end < b.len() {
            match b[end] {
                b'\\' => end += 1,
                b'(' => paren += 1,
                b')' if paren == 0 => break,
                b')' => paren -= 1,
                c if c.is_ascii_whitespace() => break,
                _ => {}
            }
            end += 1;
        }
        (start..end.min(b.len()), false)
    };
    let raw = &old[dest.clone()];
    let frag = raw.find('#').map_or("", |h| &raw[h..]);
    let path = &raw[..raw.len() - frag.len()];
    let had_md = strip_md(path).len() != path.len();
    let (rel, want) = if had_md {
        (rel, want)
    } else {
        (strip_md(rel), strip_md(want))
    };
    let mut target = if path.starts_with('/') {
        format!("/{want}")
    } else {
        rel.to_string()
    };
    if path.starts_with("./") && !target.starts_with("..") {
        target = format!("./{target}");
    }
    let encoded = if angle { target } else { md_encode(&target) };
    let mut new = old.to_string();
    new.replace_range(dest, &format!("{encoded}{frag}"));
    Ok(new)
}

/// Parse `candidate` and compare it with `before`: only the links in `span`
/// may differ, and they must now reach the files their jobs want.
fn check(
    before: &Note,
    candidate: &str,
    span: &Range<usize>,
    shift: isize,
    jobs: &[&Job],
    source_after: &str,
    after: &Resolver,
) -> Result<Note, String> {
    let n = parse_note(candidate);
    // Offsets after the rewritten text move; a link around it (an image
    // inside a link) keeps its start and its end moves.
    let at = |x: usize| {
        if x >= span.end {
            (x as isize + shift) as usize
        } else {
            x
        }
    };
    let moved_span = |r: &Range<usize>| at(r.start)..at(r.end);
    let fail = |what: &str| Err(format!("rewriting it would change {what}"));
    if n.fm_status != before.fm_status || n.lines != before.lines {
        return fail("the note's frontmatter or lines");
    }
    if n.links.len() != before.links.len() {
        return fail("which links the note has");
    }
    for (a, b) in before.links.iter().zip(&n.links) {
        let same_shape = a.kind == b.kind
            && a.embed == b.embed
            && a.subpath == b.subpath
            && a.external == b.external
            && a.line == b.line;
        if !same_shape {
            return fail("another part of a link");
        }
        if a.span == *span {
            let Some(job) = jobs.iter().find(|j| j.link.target == a.target) else {
                // A link in the same frontmatter value that was not to change.
                if a.target != b.target {
                    return fail("another link in the same value");
                }
                continue;
            };
            if after.resolve(source_after, b) != Resolution::Resolved(job.want.clone()) {
                return Err(format!(
                    "the rewritten link would not reach {} (as {:?})",
                    job.want, b.target
                ));
            }
            if a.display != b.display && a.kind != LinkKind::Wikilink {
                return fail("the link's text");
            }
        } else if a.target != b.target || a.display != b.display || moved_span(&a.span) != b.span {
            return fail("another link");
        }
    }
    let rows = |x: &Note| -> Vec<(String, Option<i64>, &'static str, Option<String>)> {
        x.prop_rows
            .iter()
            .map(|r| {
                let v = r.value.clone().filter(|v| !v.contains("[["));
                (r.key.clone(), r.idx, r.kind, v)
            })
            .collect()
    };
    if rows(before) != rows(&n) {
        return fail("the note's properties");
    }
    let tags = |x: &Note| {
        x.tags
            .iter()
            .map(|t| (t.tag.clone(), t.line))
            .collect::<Vec<_>>()
    };
    let tasks = |x: &Note| {
        x.tasks
            .iter()
            .map(|t| (t.line, t.status))
            .collect::<Vec<_>>()
    };
    let heads = |x: &Note| {
        x.sections
            .iter()
            .map(|s| (s.level, s.line_start, s.line_end))
            .collect::<Vec<_>>()
    };
    if tags(before) != tags(&n) || tasks(before) != tasks(&n) || heads(before) != heads(&n) {
        return fail("the note's tags, tasks or headings");
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(paths: &[&str], moves: &[(&str, &str)], source: &str, content: &str) -> Relinked {
        let moved: HashMap<String, String> = moves
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let before = Resolver::new(paths.iter().copied());
        let after_paths: Vec<String> = paths
            .iter()
            .map(|p| moved.get(*p).cloned().unwrap_or(p.to_string()))
            .collect();
        let after = Resolver::new(after_paths.iter().map(|s| s.as_str()));
        let source_after = moved.get(source).map_or(source, |s| s.as_str());
        relink(content, source, source_after, &before, &after, &moved)
    }

    const PATHS: &[&str] = &[
        "Projects/Old.md",
        "Daily/2026-12-14.md",
        "Archive/Other.md",
        "img/pic.png",
        "Areas/Note.md",
    ];

    #[test]
    fn wikilinks_keep_heading_block_display_and_embed() {
        let doc = "See [[Old]], [[old#Plan|the plan]], ![[Old#^b1]], [[Other]].\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Projects/New Name.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content,
            "See [[New Name]], [[New Name#Plan|the plan]], ![[New Name#^b1]], [[Other]].\n"
        );
        assert_eq!(r.changes.len(), 3);
        assert_eq!(r.changes[0].old, "[[Old]]");
        assert!(r.unfixed.is_empty());
    }

    #[test]
    fn shortest_unique_form_and_full_paths() {
        // Renaming to a name that exists elsewhere: the link needs its folder.
        let doc = "[[Old]] [[Projects/Old]] [[Projects/Old.md]] [[Note]]\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Projects/Note.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content, "[[Projects/Note]] [[Projects/Note]] [[Projects/Note.md]] [[Areas/Note]]\n",
            "{r:?}"
        );
        // Only moving keeps a unique name working as it is: nothing changes.
        let doc = "[[Old]] and [[Projects/Old]]\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Archive/Old.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(r.content, "[[Old]] and [[Archive/Old]]\n");
        assert_eq!(r.changes.len(), 1);
    }

    /// Pages with the same names in several folders, linked by bare name
    /// from beside them (Obsidian takes the one in the linking note's folder).
    #[test]
    fn same_names_in_several_folders() {
        let paths = &[
            "Wiki1/Home.md",
            "Wiki1/Other.md",
            "Wiki2/Home.md",
            "Wiki2/Other.md",
            "Wiki2/Start.md",
        ];
        let doc = "[[Home]] [[Home#Top|home]] [[Wiki1/Home]] [[Wiki2/Home]]\n";
        let r = run(
            paths,
            &[("Wiki1/Home.md", "Wiki1/Start.md")],
            "Wiki1/Other.md",
            doc,
        );
        // `Start` is also in Wiki2, but from Wiki1 the bare name reaches Wiki1's.
        assert_eq!(
            r.content, "[[Start]] [[Start#Top|home]] [[Wiki1/Start]] [[Wiki2/Home]]\n",
            "{r:?}"
        );
        assert!(r.unfixed.is_empty());
        // The same link beside the other Home is not touched.
        let r = run(
            paths,
            &[("Wiki1/Home.md", "Wiki1/Start.md")],
            "Wiki2/Other.md",
            "[[Home]]\n",
        );
        assert!(r.changes.is_empty() && r.unfixed.is_empty(), "{r:?}");
        // A link from elsewhere that reached Wiki1/Home by its folder needs it still.
        let r = run(
            paths,
            &[("Wiki1/Home.md", "Wiki1/Start.md")],
            "Wiki2/Other.md",
            "[[Wiki1/Home]]\n",
        );
        assert_eq!(r.content, "[[Wiki1/Start]]\n");
        // Written relative, it stays relative.
        let r = run(
            paths,
            &[("Wiki1/Home.md", "Wiki1/Start.md")],
            "Wiki1/Other.md",
            "[[./Home|h]] [[../Wiki1/Home.md]]\n",
        );
        assert_eq!(r.content, "[[./Start|h]] [[./Start.md]]\n", "{r:?}");
        let r = run(
            paths,
            &[("Wiki1/Home.md", "Wiki3/Home.md")],
            "Wiki1/Other.md",
            "[[./Home]]\n",
        );
        assert_eq!(r.content, "[[../Wiki3/Home]]\n", "{r:?}");
        // With a `Home` at the root, a bare `[[Home]]` reaches it (as in
        // Obsidian), so a rename beside the note is written `./`-relative
        // only if it was; else by the shortest suffix that is unique.
        let mut rooted = paths.to_vec();
        rooted.push("Start.md");
        let r = run(
            &rooted,
            &[("Wiki1/Home.md", "Wiki1/Start.md")],
            "Wiki1/Other.md",
            "[[Home]]\n",
        );
        assert_eq!(r.content, "[[Wiki1/Start]]\n", "{r:?}");
        // A note that moves away from its Home keeps reaching it.
        let r = run(
            paths,
            &[("Wiki1/Other.md", "Other.md")],
            "Wiki1/Other.md",
            "[[Home]]\n",
        );
        assert_eq!(r.content, "[[Wiki1/Home]]\n", "{r:?}");
    }

    #[test]
    fn markdown_links_relative_encoded_with_fragment() {
        let doc = "[a](../Projects/Old.md#Plan) ![p](../img/pic.png) [b](<../Projects/Old.md>) [c](/Projects/Old.md \"t\")\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Projects/Sub/New Name.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content,
            "[a](../Projects/Sub/New%20Name.md#Plan) ![p](../img/pic.png) [b](<../Projects/Sub/New Name.md>) [c](/Projects/Sub/New%20Name.md \"t\")\n",
            "{r:?}"
        );
    }

    #[test]
    fn a_moved_note_keeps_its_relative_links() {
        let doc = "[o](../Archive/Other.md) [[Other]] ![](../img/pic.png) [self](#top)\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Old.md")],
            "Projects/Old.md",
            doc,
        );
        assert_eq!(
            r.content, "[o](Archive/Other.md) [[Other]] ![](img/pic.png) [self](#top)\n",
            "{r:?}"
        );
    }

    #[test]
    fn property_links_in_quoted_values() {
        let doc = "---\nup: \"[[Old]]\"\nrel:\n  - '[[Other]] and [[Old|x]]'\n---\nbody\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Projects/It's new.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content,
            "---\nup: \"[[It's new]]\"\nrel:\n  - '[[Other]] and [[It''s new|x]]'\n---\nbody\n",
            "{r:?}"
        );
        assert!(r.unfixed.is_empty());
    }

    #[test]
    fn links_that_cannot_be_rewritten_exactly_are_reported() {
        let doc = "---\nup: \"[[Old \\\"draft\\\"]]\"\n---\n[r][ref]\n\n[ref]: ../Projects/Old%20%22draft%22.md\n";
        let paths = &["Projects/Old \"draft\".md", "Daily/2026-12-14.md"];
        let r = run(
            paths,
            &[("Projects/Old \"draft\".md", "Projects/New.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(r.content, doc);
        assert_eq!(r.unfixed.len(), 2, "{r:?}");
        assert_eq!(r.unfixed[0].line, 2);
        assert!(r.unfixed[0].reason.contains("escapes"));
        assert!(r.unfixed[1].reason.contains("reference-style"));
    }

    #[test]
    fn an_image_inside_a_link() {
        let doc = "[![alt](../img/pic.png)](https://example.com/x) [[Old]]\n";
        let r = run(
            PATHS,
            &[("img/pic.png", "img/new pic.png")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content, "[![alt](../img/new%20pic.png)](https://example.com/x) [[Old]]\n",
            "{r:?}"
        );
    }

    #[test]
    fn names_ending_in_non_ascii_characters() {
        let paths = &["Notes/It Doesn’t.md", "Daily/2026-12-14.md", "Notes/Café"];
        let doc = "[[It Doesn’t]] [[Café]] [x](../Notes/It%20Doesn’t.md)\n";
        let r = run(
            paths,
            &[("Notes/It Doesn’t.md", "Notes/Now It Does’.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content, "[[Now It Does’]] [[Café]] [x](../Notes/Now%20It%20Does’.md)\n",
            "{r:?}"
        );
    }

    #[test]
    fn code_and_unresolved_links_are_left_alone() {
        let doc =
            "`[[Old]]`\n\n```\n[[Old]]\n```\n[[Missing]] [[Old]]\n| a | [[Old\\|x]] |\n|---|---|\n";
        let r = run(
            PATHS,
            &[("Projects/Old.md", "Projects/New.md")],
            "Daily/2026-12-14.md",
            doc,
        );
        assert_eq!(
            r.content,
            "`[[Old]]`\n\n```\n[[Old]]\n```\n[[Missing]] [[New]]\n| a | [[New\\|x]] |\n|---|---|\n",
            "{r:?}"
        );
    }
}
