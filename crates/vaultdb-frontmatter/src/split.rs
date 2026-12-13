//! Locating the frontmatter block inside a Markdown document.

use crate::{Error, Result};
use std::ops::Range;

/// Where the frontmatter is, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct Split {
    /// Length of a UTF-8 byte-order mark at the start of the document (0 or 3).
    pub bom: usize,
    /// Line ending used by the frontmatter (or the document, if it has none).
    pub eol: &'static str,
    /// The `---` opening line, including its line ending.
    pub open: Option<Range<usize>>,
    /// The YAML text between the fences.
    pub yaml: Option<Range<usize>>,
    /// The closing `---` line, including its line ending if present.
    pub close: Option<Range<usize>>,
}

fn is_fence(line: &str) -> bool {
    line.trim_end_matches(['\n', '\r'])
        .trim_end_matches([' ', '\t'])
        == "---"
}

/// Split a document into BOM, frontmatter and body.
///
/// A frontmatter block starts with a `---` line at the very top of the document
/// (after an optional BOM) and ends at the next `---` line, as in Obsidian.
pub fn split(doc: &str) -> Result<Split> {
    let bom = if doc.starts_with('\u{feff}') { 3 } else { 0 };
    let rest = &doc[bom..];
    let first_end = rest.find('\n').map_or(rest.len(), |i| i + 1);
    let first = &rest[..first_end];
    if !is_fence(first) {
        let eol = if doc.contains("\r\n") { "\r\n" } else { "\n" };
        return Ok(Split {
            bom,
            eol,
            open: None,
            yaml: None,
            close: None,
        });
    }
    let eol = if first.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if !first.ends_with('\n') {
        // A lone "---" with nothing after it.
        return Err(Error::Unterminated);
    }
    let open = bom..bom + first_end;
    let mut pos = open.end;
    while pos < doc.len() {
        let end = doc[pos..].find('\n').map_or(doc.len(), |i| pos + i + 1);
        if is_fence(&doc[pos..end]) {
            return Ok(Split {
                bom,
                eol,
                open: Some(open.clone()),
                yaml: Some(open.end..pos),
                close: Some(pos..end),
            });
        }
        pos = end;
    }
    Err(Error::Unterminated)
}
