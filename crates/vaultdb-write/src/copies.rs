//! Every conflict copy VaultDB makes is noted here, on the thread that made
//! it, so that the call which caused it can say so (C14): a version kept
//! aside that nobody reports is as good as lost to the user. The engine runs
//! each call on one thread: it [`take`]s the list before the call (to start
//! empty) and after it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// Whose content a conflict copy holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// What the call tried to write, kept because it could not be.
    Yours,
    /// Another program's version (a late write, or content the call would
    /// otherwise have overwritten or deleted), kept beside the call's.
    Other,
}

thread_local! {
    static MADE: RefCell<Vec<(PathBuf, Holds)>> = const { RefCell::new(Vec::new()) };
}

/// Note a conflict copy just made at `path`.
pub(crate) fn note(path: &Path, holds: Holds) {
    MADE.with(|m| m.borrow_mut().push((path.to_path_buf(), holds)));
}

/// The copies made on this thread since the last call, oldest first.
pub fn take() -> Vec<(PathBuf, Holds)> {
    MADE.with(|m| std::mem::take(&mut *m.borrow_mut()))
}
