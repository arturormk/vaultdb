//! Lossless reading and surgical editing of YAML frontmatter in Markdown documents.
//!
//! Design (see `docs/CHOOSING-TECH-STACK.md` §4.1):
//!
//! * The frontmatter is parsed with `saphyr-parser`. A model is built that keeps,
//!   for every node, its byte range in the document, its raw text and its scalar style.
//! * Edits are computed as a single text splice inside the target property's region.
//!   Every byte outside that region is preserved: comments, key order, quoting, other
//!   formatting, line endings, the Markdown body.
//! * After each edit the result is re-parsed and compared with the expected value tree.
//!   If they differ, the edit is refused with [`Error::Verification`]: a lossy or wrong
//!   edit is never returned.
//! * Constructs the editor does not handle safely (anchors, tags, complex keys, top-level
//!   flow mappings, duplicate keys) are refused with [`Error::Unsupported`] instead of
//!   rewriting the frontmatter.
//!
//! Only top-level properties are edited, matching Obsidian's Properties model.

mod edit;
mod model;
mod render;
mod resolve;
mod split;

pub use edit::{Op, edit, edit_all};
pub use model::{Entry, Frontmatter, Kind, Node, Parsed, Scalar, Style, parse};
pub use render::{Value, plain_safe};
pub use resolve::{Typed, resolve_plain};
pub use split::{Split, split};

/// Errors from parsing or editing frontmatter.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("frontmatter opening fence has no closing fence")]
    Unterminated,
    #[error("YAML syntax error at line {line}, column {col}: {msg}")]
    Syntax {
        line: usize,
        col: usize,
        msg: String,
    },
    #[error("unsupported construct: {0}")]
    Unsupported(String),
    #[error("property not found: {0}")]
    NotFound(String),
    #[error("property already exists: {0}")]
    AlreadyExists(String),
    #[error("property {key} is not a {expected}")]
    TypeMismatch { key: String, expected: &'static str },
    #[error("index {index} out of range for property {key}")]
    IndexOutOfRange { key: String, index: usize },
    #[error("edit verification failed: {0}")]
    Verification(String),
}

pub type Result<T> = std::result::Result<T, Error>;
