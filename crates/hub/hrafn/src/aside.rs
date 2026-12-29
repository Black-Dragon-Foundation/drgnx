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

/// The texts of a session's overlay: each path with what it holds.
pub type Overlaid = Vec<(String, Body)>;

/// The texts that the editor holds and has not saved: each path with its text.
pub type Unsaved = Vec<(String, Arc<[u8]>)>;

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
    /// text with the bytes of the file on disk. An unsaved text with a secret inside is dropped too: the index leaves such
    /// a file out under any name ([`crate::files::secret_content`]).
    pub fn of(
        b: &saman::Blocking,
        root: &Path,
        caller: Caller,
        overlay: Overlaid,
        unsaved: Unsaved,
        allow: &Allow<'_>,
    ) -> Asides {
        let disk = Disk::open(b, root);
        let mut by_path = BTreeMap::new();
        let mine = match caller {
            Caller::Agent => overlay,
            Caller::User => Vec::new(),
        };
        for (path, body) in mine {
            if !allow(b, &path) || disk.holds(b, &path, &body) {
                continue;
            }
            let aside = Aside {
                path: path.clone(),
                body,
                source: Source::Overlay,
                unsaved_also: false,
            };
            by_path.insert(path, aside);
        }
        for (path, text) in unsaved {
            if crate::files::secret_content(&text) {
                continue;
            }
            let body = Body::Text(text);
            if !allow(b, &path) || disk.holds(b, &path, &body) {
                continue;
            }
            by_path
                .entry(path.clone())
                .and_modify(|a: &mut Aside| a.unsaved_also = a.source == Source::Overlay)
                .or_insert(Aside {
                    path,
                    body,
                    source: Source::Unsaved,
                    unsaved_also: false,
                });
        }
        Asides { by_path }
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

/// The files on disk under the root of a view, read through the pinned root (no link is followed).
struct Disk(Option<eitri::Pinned>);

impl Disk {
    fn open(b: &saman::Blocking, root: &Path) -> Disk {
        Disk(eitri::open_path(b, root, eitri::Kind::Dir).ok())
    }

    /// Whether the disk says what BODY says of PATH. A file that cannot be read says nothing, so the aside stays.
    fn holds(&self, b: &saman::Blocking, path: &str, body: &Body) -> bool {
        use std::os::fd::AsFd;
        let Some(root) = &self.0 else {
            return false;
        };
        let read = eitri::read_regular_meta(
            b,
            root.fd.as_fd(),
            Path::new(path),
            crate::files::MAX_FILE_BYTES,
        );
        match (read, body) {
            (Ok((bytes, _, _)), Body::Text(t)) => bytes[..] == t[..],
            (Err(eitri::FsError::Io(e)), Body::Gone) => e.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        }
    }
}
