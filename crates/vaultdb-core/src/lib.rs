//! VaultDB core: the vault as the authoritative store.
//!
//! - [`scan`]: walk a vault and list its files with cheap metadata.
//! - [`revision`]: content revisions (`blake3:<hex>`, D4).
//! - [`body`]: targeted, self-checking edits of a note's body (§17).
//! - [`links`]: resolve links against the vault's files (§14).
//! - [`relink`]: rewrite a note's links when files move, checked by parsing
//!   the result again (§14).
//! - [`note`]: parse one Markdown note into properties (frontmatter, D1) and
//!   structure (sections, links, tags, tasks) with line numbers (§9, §10, §14).
//!
//! Nothing here keeps state: the derived index lives in `vaultdb-index` (C1).

pub mod body;
pub mod links;
pub mod markdown;
pub mod note;
pub mod relink;
pub mod revision;
pub mod scan;

pub use body::{Applied, BodyEdit, BodyError, LineRange, Target};
pub use links::{Resolution, Resolver, link_key, path_keys};
pub use note::{Link, LinkKind, Note, PropRow, Section, Tag, TagSource, Task, parse_note};
pub use revision::{file_revision, revision};
pub use scan::{
    DEFAULT_EXCLUDES, DEFAULT_INCLUDE_HIDDEN, FileEntry, OPS_DIR, Scan, ScanOptions,
    is_conflict_copy, is_temp, scan, stat_file,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("not a directory: {0}")]
    NotADirectory(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn io_err(path: &std::path::Path, source: std::io::Error) -> Error {
    Error::Io {
        path: path.display().to_string(),
        source,
    }
}
