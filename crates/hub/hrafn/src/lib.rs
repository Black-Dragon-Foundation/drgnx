//! hrafn: code search for drgnx.
//!
//! The crate is generic: it has no hub types, and the binary passes in its paths. `store` is the code store
//! (`<state>/code/<project-id>.db`), `schema` its migrations and the symbol encoding. `cache` is the machine-wide vector
//! cache (`<state>/vectors/<fingerprint-hex16>.db`). `index` is tier 1 and the store side of tier 2, `state` tier 1's
//! state (the dirty set, the pass, fresh, the skipped keys), `fresh` a query's diff of a project with no watches, and
//! `watch` the file watcher behind a trait.

pub mod aside;
pub mod cache;
pub mod chunk;
pub mod coverage;
pub mod current;
pub mod door;
pub mod eval;
pub mod exact;
pub mod files;
pub mod fresh;
pub mod freshness;
pub mod graph;
pub mod held;
pub mod index;
pub mod inline_scan;
pub mod live;
pub mod map;
mod memo;
pub use memo::kept_sign_bytes;
pub mod ngram;
pub mod notebook;
pub mod overlay;
mod proc;
mod published;
pub use published::kept_snapshot_bytes;
mod platform;
pub mod query;
pub mod rank;
mod reads;
pub mod refs;
pub mod rerank;
pub mod resolve;
pub mod rules;
pub mod save;
pub mod schema;
pub mod snapshot;
pub mod stamp;
pub mod state;
pub mod store;
pub mod structural;
pub mod symbols;
pub mod tokens;
pub mod tree;
pub mod unread;
pub mod vector_pack;
pub use platform::watch;
pub mod work;
pub use cache::{QuantRow, VectorCache};
pub use coverage::{CoverageError, class_counts, coverage};
pub use door::{Blob, DoorKind, Head, Obj, Status, TreeChange, TreeEntry, TreeGit};
#[cfg(feature = "host")]
pub use door::{GixDoor, door};
#[cfg(any(test, feature = "test-hooks"))]
pub use files::classify;
pub use files::{Change, Class, Commit, Config, Git, Lang, Listed, list};
#[cfg(feature = "host")]
pub use files::{GitCli, ignored_dirs, is_ignored_dir};
pub use freshness::{Freshness, LagWhy, Lagging};
pub use index::{
    Lag, ReadFile, Refresh, Window, forget, hold, lag, missing, missing_first, missing_of,
    missing_ordered, missing_window, missing_with, read_with, refresh, refused, reset, rows_lag,
};
pub use ngram::merge::maintain;
pub use proc::GIT_CONFIG_VARS;
pub use query::{
    Answer, Hit, NoModelWhy, NoticeKind, NowText, Part, Query, RerankWhy, Scope, VectorsWhy,
    now_with, search,
};
pub use watch::{
    AddError, MAIN_TREE, ProjectWatch, Router, TreeSpec, Watch, WatchEvent, WatchState,
};
#[cfg(feature = "host")]
pub use watch::{Adder, HostWatch, Walker};

pub use schema::{SCHEMA_CHAIN, encode_symbol};
pub use snapshot::{Applied, Content, Entry, Outcome, Snapshot};
pub use snapshot::{revive_keys as revive_key_rows, skip_key as skip_key_row};
pub use store::{
    ChunkIn, Closer, CodeStore, CodeStores, FileRow, KeyKind, PATH_TEXT_VERSION, RefIn, StoreError,
    SymbolIn, attach_vc, chunk_key, path_key, path_text,
};
pub use tokens::TokenCount;
pub use tree::{SeedWhy, TreeId, TreeRow, TreeStage, View};
pub use unread::{Found, Unread};
pub use vector_pack::{
    ExportScope, PACK_FORMAT, PackHeader, PackReader, export_keys, read_pack, write_pack,
    write_pack_with_history,
};
