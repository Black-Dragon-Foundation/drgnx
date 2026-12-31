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

use crate::aside::{Asides, Body, Source};
use crate::chunk::{Ref, Symbol};
use crate::files::Lang;
use crate::rules::Allow;
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The owed files one answer reads at most.
pub const OWED_MAX: usize = 32;

/// The parse time one answer spends at most, on `stund`'s clock.
pub const OWED_BUDGET: Duration = Duration::from_millis(150);

/// The owed rows of the view of tree ?1 (0: the base): its own row of a path, else the base's. A tombstone has no blob and is
/// owed nothing. The query names its index: by itself the planner takes the primary key, and reads every row of the tree.
pub const OWED_SQL: &str = "select f.path, f.class from file f indexed by file_owed
     where f.owed = 1 and f.tree in (0, ?1) and f.blob is not null
       and f.tree =(select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)
     order by f.path";

/// An owed file, read and parsed now.
#[derive(Clone, Debug)]
pub struct LiveFile {
    pub path: String,
    /// `code`, `test` or `docs`, as the file's row says.
    pub class: String,
    pub lang: Lang,
    /// Where the bytes parsed come from when they are not the disk's.
    pub source: Option<Source>,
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
    /// The paths that an aside deletes: their stored rows are out of the answer, and nothing replaces them.
    pub removed: Vec<String>,
}

impl Live {
    /// Whether the stored rows of PATH are out of the answer: the file is owed, read or not, or an aside deletes it.
    pub fn holds(&self, path: &str) -> bool {
        self.files.iter().any(|f| f.path == path)
            || self.unread.iter().any(|p| p == path)
            || self.removed.iter().any(|p| p == path)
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
    allow: Arc<Allow<'static>>,
) -> Result<Live, StoreError> {
    read_within(store, view, root, allow, OWED_BUDGET).await
}

/// [`read`] with BUDGET as the parse time, so a test fixes it (`Duration::MAX` reads every file up to [`OWED_MAX`] on any
/// machine; zero reads none) and never races the clock.
pub async fn read_within(
    store: &CodeStore,
    view: View,
    root: &Path,
    allow: Arc<Allow<'static>>,
    budget: Duration,
) -> Result<Live, StoreError> {
    read_asides(store, view, root, allow, None, budget).await
}

/// [`read_within`] with the texts that are not on disk ([`Asides`]): each is parsed with its own bytes in place of the
/// stored rows of its path, a deleted path is held out, and the other files are as [`read`] has them. The texts of ASIDES
/// are parsed first, within the same [`OWED_MAX`] and BUDGET. ASIDES none is [`read_within`].
pub async fn read_asides(
    store: &CodeStore,
    view: View,
    root: &Path,
    allow: Arc<Allow<'static>>,
    asides: Option<&Asides>,
    budget: Duration,
) -> Result<Live, StoreError> {
    let v = view.tree();
    let owed: Vec<(String, String)> = store
        .handle()
        .read(move |c| {
            Ok(c.prepare(OWED_SQL)?
                .query_map([v], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?)
        })
        .await?;
    let asides = asides.cloned().unwrap_or_default();
    if owed.is_empty() && asides.is_empty() {
        return Ok(Live::default());
    }
    let (set, root) = (store.parsers().current(), root.to_path_buf());
    // the deny-list reads files: it is asked on the blocking thread
    let live = saman::blocking::GIT
        .run("hrafn-live", move |b| {
            // the asides were judged by the deny-list when they were made
            let owed: Vec<(String, String)> = owed
                .into_iter()
                .filter(|(p, _)| asides.get(p).is_none() && allow(b, p))
                .collect();
            parse_owed(b, &set, &root, &asides, owed, budget)
        })
        .await
        .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    Ok(live)
}

/// The texts of ASIDES, then the owed files OWED (path and class, in path order) read under ROOT, parsed with SET, up to
/// [`OWED_MAX`] files and BUDGET of parse time.
fn parse_owed(
    b: &saman::Blocking,
    set: &crate::chunk::ParserSet,
    root: &Path,
    asides: &Asides,
    owed: Vec<(String, String)>,
    budget: Duration,
) -> Live {
    use std::os::fd::AsFd;
    let mut live = Live::default();
    let started = stund::Instant::now();
    let full = |live: &Live| live.files.len() >= OWED_MAX || started.elapsed() >= budget;
    for aside in asides.iter() {
        let Body::Text(bytes) = &aside.body else {
            live.removed.push(aside.path.clone());
            continue;
        };
        if full(&live) {
            live.unread.push(aside.path.clone());
            continue;
        }
        let class = set
            .kinds()
            .classify(&aside.path, bytes)
            .1
            .as_str()
            .to_owned();
        let file = parse(b, set, aside.path.clone(), class, Some(aside.source), bytes);
        live.files.push(file);
    }
    let Ok(root_fd) = eitri::open_path(b, root, eitri::Kind::Dir) else {
        live.unread.extend(owed.into_iter().map(|(p, _)| p));
        return live;
    };
    for (path, class) in owed {
        if full(&live) {
            live.unread.push(path);
            continue;
        }
        let Ok((bytes, _, _)) = eitri::read_regular_meta(
            b,
            root_fd.fd.as_fd(),
            Path::new(&path),
            crate::files::MAX_FILE_BYTES,
        ) else {
            live.unread.push(path);
            continue;
        };
        let file = parse(b, set, path, class, None, &bytes);
        live.files.push(file);
    }
    live.files.sort_by(|a, b| a.path.cmp(&b.path));
    live.unread.sort();
    live
}

/// PATH's BYTES parsed with SET.
fn parse(
    b: &saman::Blocking,
    set: &crate::chunk::ParserSet,
    path: String,
    class: String,
    source: Option<Source>,
    bytes: &[u8],
) -> LiveFile {
    let text = String::from_utf8_lossy(bytes);
    let (lang, _) = set.kinds().classify(&path, bytes);
    let (_, symbols, refs) =
        crate::chunk::chunk_file_refs(b, set, &path, lang, false, &text, crate::chunk::BUDGET);
    LiveFile {
        blob: crate::exact::blob_id(bytes),
        path,
        class,
        lang,
        source,
        symbols,
        refs,
    }
}
