//! Texts that are not on disk: a session's overlay (`change`, not yet committed) and the unsaved text of the user's
//! editor. A query takes one [`Asides`] value at its start and reads these texts in place of the stored rows of the same
//! paths. The value lives for one query (a retry of the query makes it again): no store row, no cache, and neither a
//! remote embedder nor a remote reranker ever gets one of these texts.

use crate::files::Caller;
use crate::rules::Allow;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// Where a text that is not on disk comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The overlay of the session that asks.
    Overlay,
    /// Unsaved in the editor.
    Unsaved,
}

/// What a path holds in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Text(Arc<[u8]>),
    /// The overlay deletes the path.
    Gone,
}

/// One path whose text is not the text on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Aside {
    /// Relative to the root of the view.
    pub path: String,
    pub body: Body,
    pub source: Source,
    /// The body is the overlay's, and the editor also has unsaved text of this path.
    pub unsaved_also: bool,
}

/// At most one [`Aside`] for each path.
#[derive(Clone, Debug, Default)]
pub struct Asides {
    by_path: BTreeMap<String, Aside>,
}

impl Asides {
    /// The texts that a query of CALLER reads under ROOT. An agent sees its session's OVERLAY first, then the UNSAVED
    /// texts of the other paths; the user sees the unsaved texts alone. A path that ALLOW refuses is dropped, and so is a
    /// text with the bytes of the file on disk.
    pub fn of(
        _b: &saman::Blocking,
        _root: &Path,
        _caller: Caller,
        _overlay: Vec<(String, Body)>,
        _unsaved: Vec<(String, Arc<[u8]>)>,
        _allow: &Allow<'_>,
    ) -> Asides {
        Asides::default()
    }

    /// The entry of PATH.
    pub fn get(&self, path: &str) -> Option<&Aside> {
        self.by_path.get(path)
    }

    /// The entries, in path order.
    pub fn iter(&self) -> impl Iterator<Item = &Aside> {
        self.by_path.values()
    }

    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }
}
