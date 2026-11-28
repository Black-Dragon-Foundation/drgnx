//! History: the commits of a project, searched (Hrafn redesign §11B). STUB.

pub mod graph;

use super::sources::{Item, Slot};
use hrafn::{KeyKind, VectorCache};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A commit touching more than this many files keeps its list, and only the first [`WIDE_KEEP`] files' hunks.
pub const WIDE_FILES: usize = 200;
pub const WIDE_KEEP: usize = 50;
/// How long a commit no indexed ref reaches stays (MP-29), in seconds.
pub const GRACE_SECS: i64 = 14 * 24 * 3600;
/// The most commits `git log -L` gives.
pub const EXACT_CAP: usize = 50;

/// How a file's hunks are kept (§11's rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Treat {
    Names,
    Keyword,
    Embed,
}

/// §11's rules for the files of a commit.
#[derive(Clone)]
pub struct Filter {
    _rules: Arc<hrafn::rules::Rules>,
    _allow: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Filter {
    pub fn read(
        _repo: &Path,
        user: &hrafn::rules::RuleSet,
        allow: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> std::io::Result<Filter> {
        Ok(Filter {
            _rules: Arc::new(hrafn::rules::Rules::new(
                &hrafn::rules::builtin_rules(),
                &Default::default(),
                user,
                &[],
            )),
            _allow: allow,
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub read: usize,
    pub dropped: usize,
    pub more: bool,
    pub removed_keys: Vec<(KeyKind, [u8; 32])>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub commits: u64,
    pub hunks: u64,
    pub keys: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HunkHit {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommitHit {
    pub sha: String,
    pub subject: String,
    pub time: i64,
    pub author: String,
    pub score: f64,
    pub routes: Vec<&'static str>,
    pub hunk: Option<HunkHit>,
    pub change: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileView {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub treat: Treat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommitView {
    pub sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub time: i64,
    pub merge: bool,
    pub cut: bool,
    pub files: Vec<FileView>,
    pub hunks: Vec<HunkHit>,
}

#[derive(Clone, Debug, Default)]
pub struct CommitsQuery {
    pub query: Option<String>,
    pub path: Option<String>,
    pub symbol: Option<String>,
    pub author: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub only: Option<HashSet<String>>,
    pub k: usize,
}

#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    Path(&'a str),
    Symbol(&'a str),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Backfill {
    pub embedded: usize,
    pub waiting: Option<String>,
}

/// What a project's history index says of itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryStatus {
    pub commits: u64,
    /// Vectors still to make.
    pub missing: u64,
    /// Why they wait, in the words of the file index's state.
    pub waiting: Option<String>,
}

pub struct History {
    _repo: PathBuf,
}

impl History {
    pub fn open(_db: &Path, repo: &Path) -> villa::Result<History> {
        Ok(History {
            _repo: repo.to_path_buf(),
        })
    }
    pub async fn sync(
        &self,
        _filter: &Filter,
        _now: i64,
        _limit: Option<usize>,
    ) -> villa::Result<SyncReport> {
        Ok(SyncReport::default())
    }
    pub async fn counts(&self) -> villa::Result<Counts> {
        Ok(Counts::default())
    }
    pub async fn missing(&self, _cache: &VectorCache, _limit: usize) -> villa::Result<Vec<Item>> {
        Ok(Vec::new())
    }
    pub async fn backfill(
        &self,
        _slots: &mut [Slot],
        _now: tokio::time::Instant,
        _limit: usize,
    ) -> villa::Result<Backfill> {
        Ok(Backfill::default())
    }
    pub async fn commits(
        &self,
        _q: &CommitsQuery,
        _qvec: Option<(&VectorCache, &[f32])>,
    ) -> villa::Result<Vec<CommitHit>> {
        Ok(Vec::new())
    }
    pub async fn commit(
        &self,
        _sha: &str,
        _query: Option<&str>,
    ) -> villa::Result<Option<CommitView>> {
        Ok(None)
    }
    pub async fn changed_since(&self, _t: Target<'_>, _since: &str) -> villa::Result<Vec<String>> {
        Ok(Vec::new())
    }
    pub async fn exact_symbol(&self, _name: &str, _file: &str) -> villa::Result<Vec<String>> {
        Ok(Vec::new())
    }
    pub async fn commit_keys(&self, _sha: &str) -> villa::Result<Vec<[u8; 32]>> {
        Ok(Vec::new())
    }
}
