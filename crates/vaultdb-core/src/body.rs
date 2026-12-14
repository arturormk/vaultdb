//! Targeted edits of a note's body (§17): change one task, add to a section,
//! replace a section's text or one exact piece of text, without rewriting the
//! rest of the note.
//!
//! [`apply`] is pure (text in, text out) and checks its own result, as the
//! frontmatter editor does (D1):
//!
//! - every edit addresses the note *as it was read*: line numbers and headings
//!   refer to the input, not to the text left by an earlier edit of the same
//!   call; overlapping edits are refused;
//! - the frontmatter never changes (property edits have their own operations);
//! - after the edits the note is parsed again, and every heading, task, link
//!   and tag outside the edited text must be exactly as before (moved by the
//!   lines added or removed). This catches inserted text that would change the
//!   rest of the note, such as an unclosed code fence;
//! - each edit must have done what it says: the task has its new status, and
//!   text added to a section does not start a heading that would split it.
//!
//! New text takes the note's line ending (`\r\n` if the note uses it), and
//! text added as lines always ends with one.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::markdown::{Lines, Section};
use crate::note::{Note, parse_note};

/// A heading of the note: by its text, by its line, or both.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    /// Heading text as shown (`Tasks`); leading `#`s (`## Tasks`) also fix the level.
    pub heading: Option<String>,
    /// Line of the heading, to choose among headings with the same text.
    pub line: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BodyEdit {
    /// Replace a piece of the body that occurs exactly once.
    ReplaceText { old: String, new: String },
    /// Mark a task done (`[x]`) or open (`[ ]`), found by its text (exactly,
    /// then ignoring case and spacing, then as a unique part of one task's
    /// text), by its line, or both (they must agree).
    SetTask {
        text: Option<String>,
        line: Option<usize>,
        done: bool,
    },
    /// Add lines after the last non-blank line of a section's own text (up to
    /// its first subheading), or of the whole note when `target` is `None`.
    Append {
        target: Option<Target>,
        text: String,
    },
    /// Replace the text under a heading (the heading line stays). Blank lines
    /// around the old text are kept. With `with_subsections`, the subsections
    /// are replaced too.
    ReplaceSection {
        target: Target,
        text: String,
        with_subsections: bool,
    },
}

impl BodyEdit {
    pub fn name(&self) -> &'static str {
        match self {
            BodyEdit::ReplaceText { .. } => "replace_text",
            BodyEdit::SetTask { .. } => "set_task",
            BodyEdit::Append { .. } => "append",
            BodyEdit::ReplaceSection { .. } => "replace_section",
        }
    }
}

/// Lines of the new text an edit wrote, 1-based and inclusive. When an edit
/// only removed text, `line_end = line_start - 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    pub line_start: usize,
    pub line_end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub content: String,
    /// One range per edit, in the order given.
    pub ranges: Vec<LineRange>,
    /// Advice for next time: an edit that worked but that a more specific
    /// edit does more safely (agents default to generic text replacement).
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct BodyError(pub String);

/// The note as read.
struct Doc<'a> {
    text: &'a str,
    lines: Lines,
    note: Note,
    body_start: usize,
    eol: &'static str,
}

impl<'a> Doc<'a> {
    fn new(text: &'a str) -> Self {
        let note = parse_note(text);
        Doc {
            lines: Lines::new(text),
            body_start: text.len() - note.body.len(),
            eol: if text.contains("\r\n") { "\r\n" } else { "\n" },
            note,
            text,
        }
    }
    fn count(&self) -> usize {
        self.lines.count(self.text)
    }
    /// Byte offset just after line `l` (its line break included); 0 for line 0.
    fn end_of(&self, l: usize) -> usize {
        if l == 0 {
            0
        } else if l >= self.count() {
            self.text.len()
        } else {
            self.lines.start(l + 1)
        }
    }
    /// `pos` is not at the start of a line (only at the end of a note
    /// whose last line has no line break, for the positions used here).
    fn mid_line(&self, pos: usize) -> bool {
        pos > 0 && self.text.as_bytes()[pos - 1] != b'\n'
    }
    fn line_text(&self, l: usize) -> &str {
        &self.text[self.lines.start(l)..self.end_of(l)]
    }
    /// Last line in `a..=b` with something other than whitespace.
    fn last_nonblank(&self, a: usize, b: usize) -> Option<usize> {
        (a..=b)
            .rev()
            .find(|&l| !self.line_text(l).trim().is_empty())
    }
    fn first_nonblank(&self, a: usize, b: usize) -> Option<usize> {
        (a..=b).find(|&l| !self.line_text(l).trim().is_empty())
    }
    /// Text in the note's line ending; with `as_lines`, ending with one.
    fn norm(&self, text: &str, as_lines: bool) -> String {
        let mut t = text.replace("\r\n", "\n");
        if as_lines && !t.is_empty() && !t.ends_with('\n') {
            t.push('\n');
        }
        if self.eol == "\r\n" {
            t = t.replace('\n', "\r\n");
        }
        t
    }
    fn headings(&self) -> impl Iterator<Item = (usize, &Section)> {
        self.note
            .sections
            .iter()
            .enumerate()
            .filter(|(_, s)| s.level > 0)
    }
    /// Last line of a section with its subsections.
    fn subtree_end(&self, i: usize) -> usize {
        let s = &self.note.sections;
        let mut j = i + 1;
        while j < s.len() && s[j].level > s[i].level {
            j += 1;
        }
        s[j - 1].line_end
    }
}

/// One replacement of `start..end` (bytes of the input) by `text`.
struct Splice {
    start: usize,
    end: usize,
    text: String,
    /// Bytes at the start of `text` that only end the previous line.
    lead: usize,
    /// Level of the section this edit adds to: no heading at this level or
    /// above may appear in its text.
    section_level: Option<u8>,
    /// Task line to check afterwards, and whether it must be done.
    task: Option<bool>,
    hint: Option<String>,
}

fn split_level(h: &str) -> (Option<u8>, &str) {
    let t = h.trim();
    let hashes = t.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with([' ', '\t']) {
        (Some(hashes as u8), t[hashes..].trim())
    } else {
        (None, t)
    }
}

fn fold(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn list_headings(d: &Doc) -> String {
    let all: Vec<String> = d
        .headings()
        .map(|(_, s)| format!("{:?} (line {})", s.heading, s.line_start))
        .collect();
    match all.len() {
        0 => "the note has no headings".into(),
        n if n > 15 => format!(
            "its headings include {} … ({n} in all)",
            all[..15].join(", ")
        ),
        _ => format!("its headings are {}", all.join(", ")),
    }
}

fn find_section(d: &Doc, t: &Target) -> Result<usize, String> {
    let wanted = t.heading.as_deref().map(split_level);
    if let Some(line) = t.line {
        let Some((i, s)) = d.headings().find(|(_, s)| s.line_start == line) else {
            return Err(format!(
                "line {line} is not a heading; {}",
                list_headings(d)
            ));
        };
        if let Some((level, name)) = wanted
            && (fold(&s.heading) != fold(name) || level.is_some_and(|l| l != s.level))
        {
            return Err(format!(
                "the heading on line {line} is {:?}, not {:?}",
                s.heading,
                t.heading.as_deref().unwrap_or_default()
            ));
        }
        return Ok(i);
    }
    let Some((level, name)) = wanted else {
        return Err("give `heading` (its text) or `heading_line`".into());
    };
    let level_ok = |s: &Section| level.is_none_or(|l| l == s.level);
    let mut found: Vec<usize> = d
        .headings()
        .filter(|(_, s)| s.heading.trim() == name && level_ok(s))
        .map(|(i, _)| i)
        .collect();
    if found.is_empty() {
        found = d
            .headings()
            .filter(|(_, s)| fold(&s.heading) == fold(name) && level_ok(s))
            .map(|(i, _)| i)
            .collect();
    }
    match found.as_slice() {
        [i] => Ok(*i),
        [] => Err(format!(
            "no heading {name:?} in the note; {}",
            list_headings(d)
        )),
        many => Err(format!(
            "{} headings are {name:?} (lines {}); give `heading_line` to choose one",
            many.len(),
            many.iter()
                .map(|&i| d.note.sections[i].line_start.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Every non-overlapping-or-overlapping start of `needle` in `hay`.
fn occurrences(hay: &str, needle: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        out.push(from + i);
        from += i + hay[from + i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// Text of a task as written: `- [ ] call Ana` → `call Ana`; other text as is.
fn task_text(s: &str) -> &str {
    let t = s.trim();
    match box_at(t) {
        Some(i) => t[i..].split_once(']').map_or(t, |(_, r)| r.trim()),
        None => t,
    }
}

/// Byte offset of the status character of a task line (`- [ ] …`, `1. [x] …`,
/// `> - [ ] …`), if it looks like one.
fn box_at(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t' || b[i] == b'>') {
        i += 1;
    }
    if i < b.len() && matches!(b[i], b'-' | b'*' | b'+') {
        i += 1;
    } else {
        let d = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == d || i >= b.len() || !matches!(b[i], b'.' | b')') {
            return None;
        }
        i += 1;
    }
    let ws = i;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i == ws || i >= b.len() || b[i] != b'[' {
        return None;
    }
    let c = line[i + 1..].chars().next()?;
    line[i + 1 + c.len_utf8()..]
        .starts_with(']')
        .then_some(i + 1)
}

fn find_task(d: &Doc, text: Option<&str>, line: Option<usize>) -> Result<usize, String> {
    let tasks = &d.note.tasks;
    let show = |ls: &[usize]| -> String {
        ls.iter()
            .take(10)
            .map(|l| {
                let t = tasks.iter().find(|t| t.line == *l).map_or("", |t| &t.text);
                format!("line {l}: {t:?}")
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    if let Some(line) = line {
        let Some(t) = tasks.iter().find(|t| t.line == line) else {
            let mut near: Vec<usize> = tasks.iter().map(|t| t.line).collect();
            near.sort_by_key(|l| l.abs_diff(line));
            near.truncate(3);
            near.sort();
            return Err(if near.is_empty() {
                format!("line {line} is not a task, and the note has no tasks")
            } else {
                format!("line {line} is not a task; tasks nearby: {}", show(&near))
            });
        };
        if let Some(want) = text
            && !fold(&t.text).contains(&fold(task_text(want)))
        {
            return Err(format!(
                "the task on line {line} is {:?}, not {:?}",
                t.text,
                task_text(want)
            ));
        }
        return Ok(line);
    }
    let Some(want) = text.map(task_text).filter(|t| !t.is_empty()) else {
        return Err("give the task's `text` (or its `line`)".into());
    };
    let f = fold(want);
    let tiers: [&dyn Fn(&str) -> bool; 3] = [
        &|t: &str| t.trim() == want,
        &|t: &str| fold(t) == f,
        &|t: &str| fold(t).contains(&f),
    ];
    for tier in tiers {
        let found: Vec<usize> = tasks
            .iter()
            .filter(|t| tier(&t.text))
            .map(|t| t.line)
            .collect();
        match found.as_slice() {
            [] => continue,
            [l] => return Ok(*l),
            many => {
                return Err(format!(
                    "{} tasks match {want:?} ({}): give more of the text, or `line`",
                    many.len(),
                    show(many)
                ));
            }
        }
    }
    Err(if tasks.is_empty() {
        format!("no task matches {want:?}: the note has no tasks")
    } else {
        let all: Vec<usize> = tasks.iter().map(|t| t.line).collect();
        format!("no task matches {want:?}; the note's tasks: {}", show(&all))
    })
}

/// A replace_text that a more specific edit does better.
fn replace_hint(old: &str, new: &str) -> Option<String> {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let boxes_only = o.len() == n.len()
        && o != n
        && o.iter().zip(&n).all(|(a, b)| {
            a == b
                || match (box_at(a), box_at(b)) {
                    (Some(i), Some(j)) if i == j => {
                        let skip = |s: &str| s[i..].chars().next().map_or(0, char::len_utf8);
                        a[..i] == b[..j] && a[i + skip(a)..] == b[j + skip(b)..]
                    }
                    _ => false,
                }
        });
    if boxes_only {
        let first = o
            .iter()
            .zip(&n)
            .find(|(a, b)| a != b)
            .map_or("", |(a, _)| task_text(a));
        return Some(format!(
            "this only ticked or unticked task boxes: next time use set_task with the \
             task's text, e.g. {{\"op\": \"set_task\", \"text\": {first:?}}}; it changes \
             only the box, so it cannot damage the line"
        ));
    }
    if !old.is_empty()
        && let Some(rest) = new.strip_prefix(old)
        && (rest.starts_with('\n') || rest.starts_with("\r\n") || old.ends_with('\n'))
        && !rest.trim().is_empty()
    {
        return Some(
            "this only added lines after existing text: to add to the end of a section, \
             use append with its heading; it needs no copy of the existing text"
                .into(),
        );
    }
    None
}

fn plan(d: &Doc, e: &BodyEdit) -> Result<Splice, String> {
    let body = &d.text[d.body_start..];
    match e {
        BodyEdit::ReplaceText { old, new } => {
            if old.is_empty() {
                return Err("`old` is empty: give the exact text to replace".into());
            }
            let needle = d.norm(old, false);
            let found = occurrences(body, &needle);
            match found.as_slice() {
                [i] => {
                    let new = d.norm(new, false);
                    Ok(Splice {
                        start: d.body_start + i,
                        end: d.body_start + i + needle.len(),
                        hint: replace_hint(&needle, &new),
                        text: new,
                        lead: 0,
                        section_level: None,
                        task: None,
                    })
                }
                [] if d.text[..d.body_start].contains(&needle) => Err(
                    "the text is in the frontmatter: change properties with update_properties"
                        .into(),
                ),
                [] if body.to_lowercase().contains(&needle.to_lowercase()) => Err(
                    "the text is not in the body as written (it is, ignoring case): copy it exactly"
                        .into(),
                ),
                [] => Err(
                    "the text is not in the body: read the note again and copy it exactly, \
                     line breaks and spaces included"
                        .into(),
                ),
                many => Err(format!(
                    "the text occurs {} times (lines {}): include more of the text around it \
                     so it occurs once",
                    many.len(),
                    many.iter()
                        .take(10)
                        .map(|&i| d.lines.line_of(d.body_start + i).to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        }
        BodyEdit::SetTask { text, line, done } => {
            let line = &find_task(d, text.as_deref(), *line)?;
            let at = d.lines.start(*line);
            let lt = d.line_text(*line);
            let bad = || format!("line {line}: cannot find the task's [ ] box");
            let open = lt.find('[').ok_or_else(bad)?;
            let status = lt[open + 1..].chars().next().ok_or_else(bad)?;
            if !lt[open + 1 + status.len_utf8()..].starts_with(']') {
                return Err(bad());
            }
            let already = if *done {
                matches!(status, 'x' | 'X')
            } else {
                status == ' '
            };
            let new = if already {
                status.to_string()
            } else if *done {
                "x".into()
            } else {
                " ".into()
            };
            Ok(Splice {
                start: at + open + 1,
                end: at + open + 1 + status.len_utf8(),
                text: new,
                lead: 0,
                section_level: None,
                task: Some(*done),
                hint: None,
            })
        }
        BodyEdit::Append { target, text } => {
            let (first, last, after, level) = match target {
                Some(t) => {
                    let i = find_section(d, t)?;
                    let s = &d.note.sections[i];
                    // Own text: up to the first subheading.
                    (s.heading_end + 1, s.line_end, s.heading_end, Some(s.level))
                }
                None => {
                    let first = d.note.body_line;
                    (first, d.count(), first - 1, None)
                }
            };
            let text = d.norm(text, true);
            if text.is_empty() {
                return Err("`text` is empty: nothing to append".into());
            }
            let pos = match d.last_nonblank(first, last) {
                Some(l) => d.end_of(l),
                None => d.end_of(after).max(d.body_start),
            };
            // The note's last line has no line break: give it one first.
            let lead = if d.mid_line(pos) { d.eol.len() } else { 0 };
            let text = if lead > 0 {
                format!("{}{text}", d.eol)
            } else {
                text
            };
            Ok(Splice {
                start: pos,
                end: pos,
                text,
                lead,
                section_level: level,
                task: None,
                hint: None,
            })
        }
        BodyEdit::ReplaceSection {
            target,
            text,
            with_subsections,
        } => {
            let i = find_section(d, target)?;
            let s = &d.note.sections[i];
            let last = if *with_subsections {
                d.subtree_end(i)
            } else {
                s.line_end
            };
            let mut text = d.norm(text, true);
            let (start, end, lead) = match (
                d.first_nonblank(s.heading_end + 1, last),
                d.last_nonblank(s.heading_end + 1, last),
            ) {
                (Some(a), Some(b)) => {
                    let end = d.end_of(b);
                    // The note's last line had no line break: keep it that way.
                    if end == d.text.len() && !d.text.ends_with('\n') {
                        text.truncate(text.trim_end_matches(['\r', '\n']).len());
                    }
                    (d.lines.start(a), end, 0)
                }
                _ => {
                    let pos = d.end_of(s.heading_end);
                    if d.mid_line(pos) && !text.is_empty() {
                        text = format!("{}{text}", d.eol);
                        (pos, pos, d.eol.len())
                    } else {
                        (pos, pos, 0)
                    }
                }
            };
            Ok(Splice {
                start,
                end,
                text,
                lead,
                section_level: Some(s.level),
                task: None,
                hint: None,
            })
        }
    }
}

/// What the note contains, by line: headings, tasks, links, tags.
fn items(n: &Note) -> Vec<(usize, String)> {
    let mut v = Vec::new();
    for s in n.sections.iter().filter(|s| s.level > 0) {
        v.push((
            s.line_start,
            format!("heading {:?} (level {})", s.heading, s.level),
        ));
    }
    for t in &n.tasks {
        v.push((t.line, format!("task [{}] {:?}", t.status, t.text)));
    }
    for l in &n.links {
        v.push((
            l.line,
            format!(
                "{} link to {:?}{}",
                l.kind.as_str(),
                l.target,
                l.subpath
                    .as_deref()
                    .map(|s| format!(" #{s}"))
                    .unwrap_or_default()
            ),
        ));
    }
    for t in &n.tags {
        v.push((t.line, format!("tag #{}", t.tag)));
    }
    v
}

/// Lines of the input that the edits leave whole: no edit falls inside them,
/// and in the output they still start and end at line boundaries. Maps each
/// to its line in the output.
fn untouched(
    d: &Doc,
    after: &Doc,
    splices: &[Splice],
    new_at: &[(usize, usize)],
) -> HashMap<usize, usize> {
    let out = after.text.as_bytes();
    let mut map = HashMap::new();
    for l in 1..=d.count() {
        let (ls, le) = (d.lines.start(l), d.end_of(l));
        let hit = splices.iter().any(|s| {
            if s.start == s.end {
                ls < s.start && s.start < le
            } else {
                s.start < le && s.end > ls
            }
        });
        if hit {
            continue;
        }
        // Where its bytes are now: moved by every edit before it.
        let mut m = ls as isize;
        for (i, s) in splices.iter().enumerate() {
            if s.end <= ls {
                m += (new_at[i].1 - new_at[i].0) as isize - (s.end - s.start) as isize;
            }
        }
        let m = m as usize;
        let me = m + (le - ls);
        if (m == 0 || out[m - 1] == b'\n') && (me == out.len() || out[me - 1] == b'\n') {
            map.insert(l, after.lines.line_of(m));
        }
    }
    map
}

/// Apply `edits` to a note's text, all against the text as given.
pub fn apply(content: &str, edits: &[BodyEdit]) -> Result<Applied, BodyError> {
    if edits.is_empty() {
        return Err(BodyError("no edits given".into()));
    }
    let d = Doc::new(content);
    let label = |i: usize| format!("edit {} ({})", i + 1, edits[i].name());
    let mut splices = Vec::with_capacity(edits.len());
    for (i, e) in edits.iter().enumerate() {
        splices.push(plan(&d, e).map_err(|m| BodyError(format!("{}: {m}", label(i))))?);
    }

    // Apply in text order; insertions at the same place keep the given order.
    let mut order: Vec<usize> = (0..splices.len()).collect();
    order.sort_by_key(|&i| (splices[i].start, splices[i].end));
    for w in order.windows(2) {
        let (a, b) = (&splices[w[0]], &splices[w[1]]);
        let both_insert = a.start == a.end && b.start == b.end;
        if a.end > b.start || (a.start == b.start && !both_insert) {
            let (x, y) = (w[0].min(w[1]), w[0].max(w[1]));
            return Err(BodyError(format!(
                "{} and {} change the same text: combine them into one edit",
                label(x),
                label(y)
            )));
        }
    }
    let mut out = String::with_capacity(content.len() + 64);
    let mut new_at = vec![(0usize, 0usize); splices.len()];
    let mut from = 0;
    for &i in &order {
        let s = &splices[i];
        out.push_str(&content[from..s.start]);
        let a = out.len();
        out.push_str(&s.text);
        new_at[i] = (a, out.len());
        from = s.end;
    }
    out.push_str(&content[from..]);

    // Check the result.
    let after = Doc::new(&out);
    if after.body_start != d.body_start
        || after.note.fm_status != d.note.fm_status
        || out[..after.body_start] != content[..d.body_start]
    {
        return Err(BodyError(
            "the edits would change where the frontmatter ends: properties change only \
             with update_properties"
                .into(),
        ));
    }
    // Outside the edited text, the note must hold the same things.
    let kept = untouched(&d, &after, &splices, &new_at);
    let kept_new: HashSet<usize> = kept.values().copied().collect();
    // (line in the output, item) → count, and where each came from.
    let mut want: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut origin: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for (l, what) in items(&d.note) {
        if let Some(&nl) = kept.get(&l) {
            let key = (nl, what);
            origin.insert(key.clone(), l);
            *want.entry(key).or_default() += 1;
        }
    }
    let mut got: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for (l, what) in items(&after.note) {
        if kept_new.contains(&l) {
            *got.entry((l, what)).or_default() += 1;
        }
    }
    if want != got {
        let lost = want.iter().find(|(k, n)| got.get(*k) != Some(n));
        let gained = got.iter().find(|(k, n)| want.get(*k) != Some(n));
        let what = match (lost, gained) {
            (Some((k, _)), _) => {
                format!("the {} on line {} would be lost or changed", k.1, origin[k])
            }
            (None, Some(((nl, w), _))) => format!("a {w} would appear on line {nl}"),
            (None, None) => "the note's structure would change".into(),
        };
        return Err(BodyError(format!(
            "the edits would change the note outside the edited text: {what}. Check the new \
             text for an unclosed code block (```), HTML block or table, and for text that \
             runs into the line after it (end it with an empty line)"
        )));
    }

    // Each edit did what it says.
    let mut ranges = Vec::with_capacity(splices.len());
    for (i, s) in splices.iter().enumerate() {
        let (a, b) = (new_at[i].0 + s.lead, new_at[i].1);
        let start = after.lines.line_of(a.min(out.len()));
        let range = if b > a {
            LineRange {
                line_start: start,
                line_end: after.lines.line_of(b - 1),
            }
        } else {
            LineRange {
                line_start: start,
                line_end: start - 1,
            }
        };
        if let Some(done) = s.task {
            let ok = after.note.tasks.iter().any(|t| {
                t.line == start
                    && if done {
                        matches!(t.status, 'x' | 'X')
                    } else {
                        t.status == ' '
                    }
            });
            if !ok {
                return Err(BodyError(format!(
                    "{}: the task on line {start} did not take the new status",
                    label(i)
                )));
            }
        }
        if let Some(level) = s.section_level
            && let Some(h) = after.note.sections.iter().find(|h| {
                h.level > 0
                    && h.level <= level
                    && h.line_start >= range.line_start
                    && h.line_start <= range.line_end
            })
        {
            return Err(BodyError(format!(
                "{}: the text starts a heading {:?} at level {} on line {}, which would \
                 split the section (level {level}); use deeper headings (level {} or more)",
                label(i),
                h.heading,
                h.level,
                h.line_start,
                level + 1
            )));
        }
        ranges.push(range);
    }
    let hints = splices
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.hint.as_ref().map(|h| format!("{}: {h}", label(i))))
        .collect();
    Ok(Applied {
        content: out,
        ranges,
        hints,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str) -> Target {
        Target {
            heading: Some(name.into()),
            line: None,
        }
    }
    fn ok(doc: &str, edits: &[BodyEdit]) -> String {
        apply(doc, edits).unwrap_or_else(|e| panic!("{e}")).content
    }
    fn err(doc: &str, edits: &[BodyEdit]) -> String {
        apply(doc, edits).expect_err("should fail").0
    }
    fn append(target: Option<&str>, text: &str) -> BodyEdit {
        BodyEdit::Append {
            target: target.map(h),
            text: text.into(),
        }
    }
    fn section(name: &str, text: &str, with_subsections: bool) -> BodyEdit {
        BodyEdit::ReplaceSection {
            target: h(name),
            text: text.into(),
            with_subsections,
        }
    }

    const DOC: &str = "---\ntitle: T # keep\n---\n# Plan\nIntro [[A]].\n\n## Tasks\n- [ ] one\n- [x] two\n\n### Archive\n- [x] old\n\n## Log\nstart\n";

    #[test]
    fn set_task_changes_only_the_box() {
        let out = ok(
            DOC,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(8),
                done: true,
            }],
        );
        assert_eq!(out, DOC.replace("- [ ] one", "- [x] one"));
        let out = ok(
            DOC,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(9),
                done: false,
            }],
        );
        assert_eq!(out, DOC.replace("- [x] two", "- [ ] two"));
        // Already done: unchanged.
        assert_eq!(
            ok(
                DOC,
                &[BodyEdit::SetTask {
                    text: None,
                    line: Some(9),
                    done: true
                }]
            ),
            DOC
        );
        let e = err(
            DOC,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(7),
                done: true,
            }],
        );
        assert!(
            e.contains("line 7 is not a task")
                && e.contains("line 8: \"one\"; line 9: \"two\"; line 12"),
            "{e}"
        );
    }

    fn task(text: &str) -> BodyEdit {
        BodyEdit::SetTask {
            text: Some(text.into()),
            line: None,
            done: true,
        }
    }

    #[test]
    fn set_task_by_text() {
        let tick = |t: &str| DOC.replace(&format!("- [ ] {t}"), &format!("- [x] {t}"));
        // Exactly, ignoring case and spacing, as a unique part, or as a whole line.
        assert_eq!(ok(DOC, &[task("one")]), tick("one"));
        let doc = "- [ ] Move DNS to the new provider\n- [ ] Renew the SSL certificate\n";
        let want = doc.replace("[ ] Move", "[x] Move");
        assert_eq!(ok(doc, &[task("move  dns to the NEW provider")]), want);
        assert_eq!(ok(doc, &[task("DNS")]), want);
        assert_eq!(ok(doc, &[task("- [ ] Move DNS to the new provider")]), want);
        // Ambiguous or missing: the error lists the tasks.
        let e = err(doc, &[task("the")]);
        assert!(
            e.contains("2 tasks match") && e.contains("line 2: \"Renew"),
            "{e}"
        );
        let e = err(doc, &[task("backup")]);
        assert!(
            e.contains("no task matches") && e.contains("line 1: \"Move"),
            "{e}"
        );
        // Text and line must agree.
        let both = |line| BodyEdit::SetTask {
            text: Some("Renew".into()),
            line: Some(line),
            done: true,
        };
        assert!(ok(doc, &[both(2)]).contains("[x] Renew"));
        assert!(err(doc, &[both(1)]).contains("the task on line 1 is \"Move"));
        // An exact match wins over a longer task containing it.
        let doc = "- [ ] call\n- [ ] call Ana\n";
        assert_eq!(ok(doc, &[task("call")]), "- [x] call\n- [ ] call Ana\n");
    }

    #[test]
    fn generic_edits_that_a_specific_one_does_better_get_a_hint() {
        let a = apply(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "- [ ] one\n- [x] two".into(),
                new: "- [x] one\n- [ ] two".into(),
            }],
        )
        .unwrap();
        assert_eq!(a.hints.len(), 1);
        assert!(
            a.hints[0].starts_with("edit 1 (replace_text): this only ticked"),
            "{:?}",
            a.hints
        );
        assert!(a.hints[0].contains("\"text\": \"one\""), "{:?}", a.hints);
        let a = apply(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "- [x] two".into(),
                new: "- [x] two\n- [ ] three".into(),
            }],
        )
        .unwrap();
        assert!(a.hints[0].contains("use append"), "{:?}", a.hints);
        // A real text change, or a specific edit: no hint.
        let a = apply(
            DOC,
            &[
                BodyEdit::ReplaceText {
                    old: "- [ ] one".into(),
                    new: "- [ ] uno".into(),
                },
                task("two"),
                append(Some("Log"), "x"),
            ],
        )
        .unwrap();
        assert!(a.hints.is_empty(), "{:?}", a.hints);
    }

    #[test]
    fn task_inside_code_is_not_a_task() {
        let doc = "```\n- [ ] not a task\n```\n- [ ] real\n";
        assert!(
            err(
                doc,
                &[BodyEdit::SetTask {
                    text: None,
                    line: Some(2),
                    done: true
                }]
            )
            .contains("not a task")
        );
        assert_eq!(
            ok(
                doc,
                &[BodyEdit::SetTask {
                    text: None,
                    line: Some(4),
                    done: true
                }]
            ),
            doc.replace("- [ ] real", "- [x] real")
        );
    }

    #[test]
    fn append_goes_after_the_sections_own_text() {
        let out = ok(DOC, &[append(Some("Tasks"), "- [ ] three")]);
        assert_eq!(out, DOC.replace("- [x] two\n", "- [x] two\n- [ ] three\n"));
        // With leading #s, and at the end of the note.
        let out = ok(DOC, &[append(Some("## Log"), "more"), append(None, "end")]);
        assert_eq!(out, format!("{DOC}more\nend\n"));
        let r = apply(DOC, &[append(Some("Tasks"), "a\nb")]).unwrap().ranges;
        assert_eq!(
            r,
            [LineRange {
                line_start: 10,
                line_end: 11
            }]
        );
    }

    #[test]
    fn append_to_an_empty_section_and_a_note_without_final_newline() {
        let doc = "# A\n\n# B\nlast";
        assert_eq!(ok(doc, &[append(Some("A"), "x")]), "# A\nx\n\n# B\nlast");
        let a = apply(doc, &[append(Some("B"), "y")]).unwrap();
        assert_eq!(a.content, "# A\n\n# B\nlast\ny\n");
        assert_eq!(
            a.ranges,
            [LineRange {
                line_start: 5,
                line_end: 5
            }]
        );
        assert_eq!(ok("", &[append(None, "hi")]), "hi\n");
        // A heading on the last line, without a line break.
        let a = apply("# A\n## B", &[append(Some("B"), "x")]).unwrap();
        assert_eq!(a.content, "# A\n## B\nx\n");
        assert_eq!(
            a.ranges,
            [LineRange {
                line_start: 3,
                line_end: 3
            }]
        );
        assert_eq!(
            ok("# A\n## B", &[section("B", "x", false)]),
            "# A\n## B\nx\n"
        );
        assert_eq!(
            ok("---\na: 1\n---\n", &[append(None, "hi")]),
            "---\na: 1\n---\nhi\n"
        );
    }

    #[test]
    fn replace_section_keeps_heading_blank_lines_and_subsections() {
        let out = ok(DOC, &[section("Tasks", "- [ ] new", false)]);
        assert_eq!(out, DOC.replace("- [ ] one\n- [x] two\n", "- [ ] new\n"));
        let out = ok(DOC, &[section("Tasks", "none", true)]);
        assert!(out.contains("## Tasks\nnone\n\n## Log"), "{out}");
        // Emptying a section.
        let out = ok(DOC, &[section("Log", "", false)]);
        assert_eq!(out, DOC.replace("start\n", ""));
        // Deeper headings are fine; one at the section's level is not.
        assert!(ok(DOC, &[section("Log", "### Day 1\nx", false)]).contains("### Day 1"));
        let e = err(DOC, &[section("Log", "## Other\nx", false)]);
        assert!(e.contains("split the section"), "{e}");
        let e = err(DOC, &[append(Some("Tasks"), "# Top")]);
        assert!(e.contains("split the section"), "{e}");
    }

    #[test]
    fn headings_by_text_line_and_ambiguity() {
        let doc = "# Day\na\n# Day\nb\n";
        let e = err(doc, &[append(Some("Day"), "x")]);
        assert!(e.contains("2 headings") && e.contains("lines 1, 3"), "{e}");
        let t = Target {
            heading: Some("Day".into()),
            line: Some(3),
        };
        let out = ok(
            doc,
            &[BodyEdit::Append {
                target: Some(t),
                text: "x".into(),
            }],
        );
        assert_eq!(out, "# Day\na\n# Day\nb\nx\n");
        let e = err(doc, &[append(Some("Nope"), "x")]);
        assert!(
            e.contains("no heading \"Nope\"") && e.contains("\"Day\" (line 1)"),
            "{e}"
        );
        // Case and spacing are forgiven when the match is unique.
        assert!(ok(DOC, &[append(Some("tasks"), "x")]).contains("two\nx\n"));
        // A fake heading in code is not a heading.
        let doc = "```\n# Code\n```\n# Real\n";
        assert!(err(doc, &[append(Some("Code"), "x")]).contains("no heading"));
    }

    #[test]
    fn replace_text_must_be_unique_and_in_the_body() {
        let out = ok(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "start".into(),
                new: "begin".into(),
            }],
        );
        assert_eq!(out, DOC.replace("start", "begin"));
        let e = err(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "- [x]".into(),
                new: "-".into(),
            }],
        );
        assert!(
            e.contains("occurs 2 times") && e.contains("lines 9, 12"),
            "{e}"
        );
        let e = err(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "keep".into(),
                new: "x".into(),
            }],
        );
        assert!(e.contains("update_properties"), "{e}");
        let e = err(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "START".into(),
                new: "x".into(),
            }],
        );
        assert!(e.contains("ignoring case"), "{e}");
    }

    #[test]
    fn edits_address_the_text_as_read() {
        // The task line is the line before the append shifted anything.
        let out = ok(
            DOC,
            &[
                append(Some("Plan"), "added\nlines"),
                BodyEdit::SetTask {
                    text: None,
                    line: Some(8),
                    done: true,
                },
            ],
        );
        assert!(out.contains("added\nlines\n\n## Tasks\n- [x] one"), "{out}");
        let e = err(
            DOC,
            &[
                BodyEdit::ReplaceText {
                    old: "- [ ] one".into(),
                    new: "x".into(),
                },
                BodyEdit::SetTask {
                    text: None,
                    line: Some(8),
                    done: true,
                },
            ],
        );
        assert!(
            e.contains("edit 1 (replace_text) and edit 2 (set_task)"),
            "{e}"
        );
    }

    #[test]
    fn joining_lines_is_an_edit_not_a_change_elsewhere() {
        // The next line (with a link) joins the edited one: allowed, since
        // the link is still there, now on the edited line.
        let doc = "# A\nfirst\nsee [[B]]\n# C\n";
        let out = ok(
            doc,
            &[BodyEdit::ReplaceText {
                old: "first\n".into(),
                new: "first, ".into(),
            }],
        );
        assert_eq!(out, "# A\nfirst, see [[B]]\n# C\n");
        // Removing whole lines moves what follows; nothing else changes.
        let out = ok(
            doc,
            &[BodyEdit::ReplaceText {
                old: "first\n".into(),
                new: "".into(),
            }],
        );
        assert_eq!(out, "# A\nsee [[B]]\n# C\n");
        // A line pulled into the edited one is part of the edit: replace_text
        // says exactly which bytes change, line breaks included.
        let out = ok(
            doc,
            &[BodyEdit::ReplaceText {
                old: "[[B]]\n".into(),
                new: "[[B]] ".into(),
            }],
        );
        assert_eq!(out, "# A\nfirst\nsee [[B]] # C\n");
    }

    #[test]
    fn crlf_notes_stay_crlf() {
        let doc = DOC.replace('\n', "\r\n");
        let out = ok(
            &doc,
            &[
                append(Some("Tasks"), "- [ ] three\n- [ ] four"),
                BodyEdit::ReplaceText {
                    old: "## Log\nstart".into(),
                    new: "## Log\nbegin".into(),
                },
            ],
        );
        assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
        assert!(out.contains("- [x] two\r\n- [ ] three\r\n- [ ] four\r\n"));
        assert!(out.contains("begin\r\n"));
    }

    #[test]
    fn text_that_changes_the_rest_of_the_note_is_refused() {
        // An unclosed fence would swallow the next heading and its tasks.
        let e = err(DOC, &[append(Some("Plan"), "```\ncode")]);
        assert!(
            e.contains("outside the edited text") && e.contains("unclosed"),
            "{e}"
        );
        let e = err(
            DOC,
            &[BodyEdit::ReplaceText {
                old: "Intro".into(),
                new: "```\nIntro".into(),
            }],
        );
        assert!(e.contains("outside the edited text"), "{e}");
        // At the end of the note there is nothing left to swallow.
        assert!(ok(DOC, &[append(None, "```\ncode")]).ends_with("```\ncode\n"));
        // Creating frontmatter in a note without it.
        let e = err(
            "text\n",
            &[BodyEdit::ReplaceText {
                old: "text".into(),
                new: "---\na: 1\n---\ntext".into(),
            }],
        );
        assert!(e.contains("frontmatter"), "{e}");
    }
}
