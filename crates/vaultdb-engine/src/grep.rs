//! `grep`: exact-substring or regular-expression search over the vault's notes,
//! read from disk. The fallback for what full-text search cannot express
//! (regular expressions, punctuation-exact strings); its hits have the same
//! shape as search hits: path, section heading, line range, snippet.

use regex::{Regex, RegexBuilder};

/// What to look for and where.
#[derive(Debug, Clone)]
pub struct GrepOptions<'a> {
    pub pattern: &'a str,
    /// A regular expression (Rust `regex` syntax) instead of a plain substring.
    pub regex: bool,
    pub case_sensitive: bool,
    /// A VaultDB SQL condition on documents.
    pub filter: Option<&'a str>,
    /// Values for the placeholders of `filter`.
    pub params: Option<&'a vaultdb_index::Params>,
    /// Lines of context before and after each match.
    pub context: usize,
    /// Most hits returned (the counts still cover every match).
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GrepHit {
    pub path: String,
    /// Heading of the section holding the line; empty before the first
    /// heading and in the frontmatter.
    pub heading: String,
    /// The matching line.
    pub line: usize,
    /// The lines shown in `snippet`.
    pub line_start: usize,
    pub line_end: usize,
    /// The lines `line_start..=line_end`, matches in `[brackets]`.
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GrepResult {
    pub hits: Vec<GrepHit>,
    /// Matching lines in all notes searched.
    pub matches: usize,
    /// Notes with at least one match.
    pub notes: usize,
    pub notes_searched: usize,
    /// More matches than `limit`.
    pub truncated: bool,
}

/// Longest line shown; longer lines are cut around the first match.
const MAX_LINE: usize = 240;
/// Notes larger than this are skipped.
pub const MAX_FILE: u64 = 16 << 20;

pub fn compile(o: &GrepOptions) -> Result<Regex, String> {
    if o.pattern.is_empty() {
        return Err("the pattern is empty".into());
    }
    let source = if o.regex {
        o.pattern.to_string()
    } else {
        regex::escape(o.pattern)
    };
    RegexBuilder::new(&source)
        .case_insensitive(!o.case_sensitive)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| format!("invalid regular expression: {e}"))
}

/// Matches of `re` in one note's `content`, appended to `out` up to `room`.
/// Returns the number of matching lines.
pub fn scan(
    re: &Regex,
    path: &str,
    content: &str,
    context: usize,
    room: usize,
    out: &mut Vec<GrepHit>,
) -> usize {
    let lines: Vec<&str> = content.lines().collect();
    let matching: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| re.is_match(l))
        .map(|(i, _)| i)
        .collect();
    if matching.is_empty() || room == 0 {
        return matching.len();
    }
    let sections = vaultdb_core::parse_note(content).sections;
    for &i in matching.iter().take(room) {
        let line = i + 1;
        let heading = sections
            .iter()
            .filter(|s| s.line_start <= line && line <= s.line_end)
            .max_by_key(|s| s.line_start)
            .map(|s| s.heading.clone())
            .unwrap_or_default();
        let (a, b) = (
            i.saturating_sub(context),
            (i + context).min(lines.len() - 1),
        );
        let snippet = (a..=b)
            .map(|j| {
                if j == i {
                    mark(re, lines[j])
                } else {
                    cut(lines[j], 0)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        out.push(GrepHit {
            path: path.to_string(),
            heading,
            line,
            line_start: a + 1,
            line_end: b + 1,
            snippet,
        });
    }
    matching.len()
}

/// `line` with its matches in brackets, cut to about MAX_LINE characters
/// around the first match.
fn mark(re: &Regex, line: &str) -> String {
    let first = re.find(line).map_or(0, |m| m.start());
    let shown = cut(line, first);
    let mut out = String::with_capacity(shown.len() + 8);
    let mut last = 0;
    for m in re.find_iter(&shown) {
        if m.is_empty() {
            continue;
        }
        out.push_str(&shown[last..m.start()]);
        out.push('[');
        out.push_str(m.as_str());
        out.push(']');
        last = m.end();
    }
    out.push_str(&shown[last..]);
    out
}

/// `line` cut to about MAX_LINE characters, keeping byte offset `keep` in view.
fn cut(line: &str, keep: usize) -> String {
    if line.chars().count() <= MAX_LINE {
        return line.to_string();
    }
    let start = floor(line, keep.saturating_sub(MAX_LINE / 4));
    let end = floor(line, (start + MAX_LINE).min(line.len()));
    let (pre, post) = (start > 0, end < line.len());
    format!(
        "{}{}{}",
        if pre { "…" } else { "" },
        &line[start..end],
        if post { "…" } else { "" }
    )
}

fn floor(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pattern: &str) -> GrepOptions<'_> {
        GrepOptions {
            pattern,
            regex: false,
            case_sensitive: false,
            filter: None,
            params: None,
            context: 1,
            limit: 10,
        }
    }

    const NOTE: &str = "---\nport: card1-HDMI-A-1\n---\n# Setup\n\nRun xrandr --mode 1920x1080.\nThen (maybe) reboot.\n\n## Check\n\nxrandr -q\n";

    #[test]
    fn literal_by_default_case_insensitive() {
        let re = compile(&opts("(MAYBE)")).unwrap();
        let mut out = Vec::new();
        assert_eq!(scan(&re, "n.md", NOTE, 1, 10, &mut out), 1);
        let h = &out[0];
        assert_eq!((h.line, h.line_start, h.line_end), (7, 6, 8));
        assert_eq!(h.heading, "Setup");
        assert_eq!(
            h.snippet,
            "Run xrandr --mode 1920x1080.\nThen [(maybe)] reboot.\n"
        );
    }

    #[test]
    fn regex_headings_and_frontmatter() {
        let re = compile(&GrepOptions {
            regex: true,
            ..opts(r"xrandr\s+-")
        })
        .unwrap();
        let mut out = Vec::new();
        assert_eq!(scan(&re, "n.md", NOTE, 0, 10, &mut out), 2);
        let found: Vec<(usize, &str, &str)> = out
            .iter()
            .map(|h| (h.line, h.heading.as_str(), h.snippet.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (6, "Setup", "Run [xrandr -]-mode 1920x1080."),
                (11, "Check", "[xrandr -]q")
            ]
        );
        let re = compile(&opts("HDMI-A-1")).unwrap();
        let mut out = Vec::new();
        scan(&re, "n.md", NOTE, 0, 10, &mut out);
        assert_eq!((out[0].line, out[0].heading.as_str()), (2, ""));
        // Room limits the hits, not the count.
        let re = compile(&opts("xrandr")).unwrap();
        let mut out = Vec::new();
        assert_eq!(scan(&re, "n.md", NOTE, 0, 1, &mut out), 2);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn case_sensitive_and_bad_patterns() {
        let re = compile(&GrepOptions {
            case_sensitive: true,
            ..opts("XRANDR")
        })
        .unwrap();
        assert_eq!(scan(&re, "n.md", NOTE, 0, 10, &mut Vec::new()), 0);
        assert!(compile(&opts("")).is_err());
        assert!(
            compile(&GrepOptions {
                regex: true,
                ..opts("(unclosed")
            })
            .is_err()
        );
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "a".repeat(500), "b".repeat(500));
        let re = compile(&opts("needle")).unwrap();
        let m = mark(&re, &line);
        assert!(
            m.starts_with('…') && m.ends_with('…') && m.contains("[needle]"),
            "{m}"
        );
        assert!(m.chars().count() < MAX_LINE + 10);
        let wide = "é".repeat(300);
        // Byte 301 is inside a two-byte character: cuts stay on char boundaries.
        let c = cut(&wide, 301);
        assert!(c.starts_with('…') && c.ends_with('…'), "{c}");
    }
}
