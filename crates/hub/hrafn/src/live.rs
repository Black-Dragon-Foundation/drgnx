//! The read-time closure of the structural answers (Hrafn redesign, "Read-time closure for outline, symbols and
//! find_usages"; the cache rule of `AGENTS.md` "State: one owner, one writer": a derived index closes its gap at read time
//! or says that it lags).
//!
//! A file that was saved has its row at once (its text is searched at once), but its symbols and references come with
//! the next pass: the row is **owed** (`file.owed`). The structural answers (`outline`, `find`, `usages`) read the index
//! alone, so an owed file would be missing from them, or show the lines of the version before the save. [`read`] takes the
//! owed files of a view, reads their bytes under the view's root and parses them with the index's own parser; the
//! `*_in` functions of [`crate::symbols`] and [`crate::map`] then answer from the rows of every file that is not owed and
//! from these parses for the ones that are.
//!
//! - **A budget** bounds the work of one answer: at most [`OWED_MAX`] files and [`OWED_BUDGET`] of parse on `stund`'s
//!   clock. A file past it is **unread**: its rows are out of the answer (they would mislead), and the caller names it in
//!   the answer's lag.
//! - **Visibility.** A path the hub's deny-list refuses is never read and never named; the bytes are read through a pinned
//!   root (`eitri`: no link followed), bounded by the index's own file size limit.

use crate::chunk::{Ref, Symbol};
use crate::files::Lang;
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The owed files one answer reads at most.
pub const OWED_MAX: usize = 32;

/// The parse time one answer spends at most, on `stund`'s clock.
pub const OWED_BUDGET: Duration = Duration::from_millis(150);

/// An owed file, read and parsed now.
#[derive(Clone, Debug)]
pub struct LiveFile {
    pub path: String,
    /// `code`, `test` or `docs`, as the file's row says.
    pub class: String,
    pub lang: Lang,
    /// The git blob id of the bytes parsed.
    pub blob: String,
    pub symbols: Vec<Symbol>,
    pub refs: Vec<Ref>,
}

/// What a view owes, as far as one answer closed it.
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// The owed files that were read, by path.
    pub files: Vec<LiveFile>,
    /// The owed files past the budget (or unreadable): their stored rows are out of the answer, and the lag names them.
    pub unread: Vec<String>,
}

impl Live {
    /// Whether the stored rows of PATH are out of the answer: the file is owed, read or not.
    pub fn holds(&self, path: &str) -> bool {
        self.files.iter().any(|f| f.path == path) || self.unread.iter().any(|p| p == path)
    }

    /// PATH's parse, when it was read.
    pub fn file(&self, path: &str) -> Option<&LiveFile> {
        self.files.iter().find(|f| f.path == path)
    }
}

/// The owed files of VIEW read under ROOT (the view's checkout), ALLOW saying which paths the hub's deny-list lets in.
pub async fn read(
    store: &CodeStore,
    view: View,
    root: &Path,
    allow: Arc<dyn Fn(&str) -> bool + Send + Sync>,
) -> Result<Live, StoreError> {
    // the red stub: nothing is read yet
    let _stub = (store, view, root, allow);
    Ok(Live::default())
}
