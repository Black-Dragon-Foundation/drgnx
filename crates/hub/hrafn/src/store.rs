//! The code store: files, chunks, FTS columns, symbols and the content keys of chunks and paths in one SQLite file,
//! opened through `urdr` (one owning thread, WAL, migrations as data). The vectors of those keys are in the machine-wide
//! vector cache (`cache.rs`), which the store's connection attaches read-only as `vc`.
//!
//! Every write of the corpus goes through [`CodeStore::apply`] (`snapshot.rs`, the one writer). [`CodeStore::handle`]
//! is for reads: its closures run with `query_only` set, so a read that tries to write fails. The methods below that
//! write (`put_file`, `write_file`, `tree_seeding`, …) are shapes of one [`Change`] each.

use crate::snapshot::{Change, Content, Outcome};
use crate::tree::View;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use urdr::{Handle, Mode, Store, StoreSpec};

#[derive(Debug)]
pub enum StoreError {
    Store(urdr::Error),
    Sqlite(rusqlite::Error),
    /// A read of a checkout or its git, for the overlay.
    Io(std::io::Error),
    /// The vector cache has a writer already (`cache::VectorCache::open_writer`): the holder's PID (as its lock file
    /// says it) and the cache file; [`crate::VectorCache::writer_released`] ends when the holder lets go.
    Busy {
        holder: String,
        file: PathBuf,
    },
    /// The vector cache's file is of another fingerprint than the one asked for.
    Mismatch(String),
    /// A blocking class did not run the work (`saman::blocking`: its queue was full, or the task ended): the villa
    /// error, kind and context kept.
    Blocking(villa::Error),
    /// A file's cut needs a token count, and no text may go to the tokenizer now (`tokens::held`), with why: nothing of
    /// the file is stored, and a later pass cuts it.
    Held(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Store(e) => write!(f, "code store: {e}"),
            StoreError::Sqlite(e) => write!(f, "code store: {e}"),
            StoreError::Io(e) => write!(f, "code store: {e}"),
            StoreError::Busy { holder, file } => write!(
                f,
                "vector cache: the cache is written by hub PID {holder} ({})",
                file.display()
            ),
            StoreError::Mismatch(why) => write!(f, "vector cache: {why}"),
            StoreError::Blocking(e) => write!(f, "code store: {e}"),
            StoreError::Held(why) => write!(f, "code store: a file is not cut now: {why}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<urdr::Error> for StoreError {
    fn from(e: urdr::Error) -> Self {
        StoreError::Store(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl From<villa::Error> for StoreError {
    fn from(e: villa::Error) -> Self {
        StoreError::Blocking(e)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Store(urdr::Error::Sqlite(e))
    }
}

/// One row of `file` (the tree is the caller's: the base, or a worktree's view). A `blob` of none is a tombstone: the
/// worktree does not have the path (or does not admit it) while the base does; only a worktree's row can be one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub path: String,
    pub blob: Option<String>,
    pub class: String,
    pub lang: String,
    pub generated: bool,
    pub size: u64,
    pub indexed_at: i64,
    /// Whether the content is parsed (chunks, symbols, references, vectors): false for a visible text file over
    /// [`crate::files::MAX_FILE_BYTES`] or one `.gitattributes` marks generated or vendored, which has a row and no
    /// content, for the exact modes alone.
    pub parsed: bool,
}

/// A chunk to write. `symbols` is the raw symbol text: it is encoded (see [`crate::encode_symbol`]) on its way into the
/// FTS column. `key` is [`chunk_key`] of `embed_text`.
#[derive(Clone, Debug)]
pub struct ChunkIn {
    pub start: u32,
    pub end: u32,
    pub line_start: u32,
    pub line_end: u32,
    pub symbol: Option<String>,
    pub key: [u8; 32],
    pub embed: bool,
    pub embed_text: String,
    pub symbols: String,
    pub doc: String,
    pub body: String,
}

/// A symbol to write; `chunk` is an index into the chunks of the same content.
#[derive(Clone, Debug, Default)]
pub struct SymbolIn {
    pub name: String,
    pub kind: String,
    pub start: u32,
    pub end: u32,
    pub chunk: usize,
    pub definer: String,
    pub doc1: Option<String>,
    pub line_start: u32,
    pub line_end: u32,
    pub sig: String,
}

/// A name the content uses (`chunk::Ref`): how often, and its first lines (at most 8 are kept).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefIn {
    pub name: String,
    pub n: u32,
    pub lines: Vec<u32>,
}

/// What a vector embeds: a chunk's text, or a path's (the cache's `chunk_vec` and `path_vec`, `held.kind` 0 and 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyKind {
    Chunk,
    Path,
}

impl KeyKind {
    /// Its number in `held.kind`.
    pub fn as_i64(self) -> i64 {
        match self {
            KeyKind::Chunk => 0,
            KeyKind::Path => 1,
        }
    }

    /// The key of TEXT as this kind's text: sha256 over length-prefixed fields, the version of the kind's text
    /// ([`crate::chunk::EMBED_TEXT_VERSION`], [`PATH_TEXT_VERSION`]) and then the text itself. Nothing else goes in: one
    /// text is one key in any path, branch, clone or repo.
    pub fn key(self, text: &str) -> [u8; 32] {
        let version = match self {
            KeyKind::Chunk => crate::chunk::EMBED_TEXT_VERSION,
            KeyKind::Path => PATH_TEXT_VERSION,
        };
        let mut h = Sha256::new();
        h.update(4u64.to_be_bytes());
        h.update(version.to_be_bytes());
        h.update((text.len() as u64).to_be_bytes());
        h.update(text.as_bytes());
        h.finalize().into()
    }
}

/// The version of [`path_text`], hashed into every path key.
pub const PATH_TEXT_VERSION: u32 = 1;

/// The key of a chunk's embedded text (`chunk::embed_text_and_key` is how tier 1 gets it).
pub fn chunk_key(embed_text: &str) -> [u8; 32] {
    KeyKind::Chunk.key(embed_text)
}

/// What a path vector embeds: the whole path, a newline, then its words, split on `/ _ - .` and camelCase boundaries.
pub fn path_text(path: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for part in path.split(['/', '_', '-', '.']).filter(|p| !p.is_empty()) {
        let cs: Vec<char> = part.chars().collect();
        let mut word = String::new();
        for (i, &ch) in cs.iter().enumerate() {
            // a word starts at an upper-case letter after a lower-case one or a digit (`queueTest`), and at the last
            // upper-case letter of a run that a lower-case one follows (`HTTPServer`)
            let cut = i > 0
                && ch.is_uppercase()
                && (!cs[i - 1].is_uppercase() || cs.get(i + 1).is_some_and(|n| n.is_lowercase()));
            if cut && !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            word.push(ch);
        }
        words.push(word);
    }
    format!("{path}\n{}", words.join(" "))
}

/// The key of PATH's vector: [`KeyKind::Path`]'s key of its [`path_text`].
pub fn path_key(path: &str) -> [u8; 32] {
    KeyKind::Path.key(&path_text(path))
}

impl FileRow {
    /// The key of the rows parsed from this file's content (`chunk.parse`, `symbol.parse`, `ref.parse`): its blob, and
    /// the two things of its path the parse reads, its language and its no-embed flag. So a rename, a copy or a branch
    /// switch that keeps the three reads the rows already there, and the same bytes under another language or flag are
    /// their own rows. None: a tombstone, or a file listed unparsed (it has no rows).
    pub fn parse_key(&self) -> Option<String> {
        let blob = self.blob.as_deref()?;
        self.parsed
            .then(|| format!("{blob}:{}:{}", self.lang, u8::from(self.generated)))
    }

    /// A worktree's tombstone of PATH.
    pub fn tombstone(path: &str) -> FileRow {
        FileRow {
            path: path.to_string(),
            blob: None,
            class: String::new(),
            lang: String::new(),
            generated: false,
            size: 0,
            indexed_at: 0,
            parsed: true,
        }
    }
}

/// How many reader threads a store has, each with a connection of its own. One of them is what the work of the index (a
/// pass, a worktree's job, the vectors) can take at a time ([`CodeStore::work`]), so two are always free for questions,
/// and a long question by meaning leaves one for the short ones. Each connection keeps a page cache (SQLite's 2 MB, for
/// the store and again for the vector cache), so more readers are more memory for each open project.
pub const READERS: usize = 3;

/// The store's reads: closures on the store's reader threads, whose connections cannot write. A read never waits for a
/// write, a commit or a merge step of the store thread.
#[derive(Clone)]
pub struct Reader {
    lane: Handle,
    /// The one place of the index's own work in the lane; none for a question's reads.
    place: Option<Arc<tokio::sync::Semaphore>>,
}

impl Reader {
    /// Run F on a reader's connection, in one read transaction: all its statements see the store as one commit left it.
    #[track_caller]
    pub fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = urdr::Result<R>> + Send {
        self.read_with(None, f)
    }

    /// [`read`](Self::read) with the vector cache at PATH (when there is one) attached read-only as `vc`, so the vector
    /// route and the lag are one connection's SQL over both files. A connection is in no transaction before F's, so the
    /// attach is done first.
    #[track_caller]
    pub fn read_with<R: Send + 'static>(
        &self,
        path: Option<PathBuf>,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = urdr::Result<R>> + Send {
        let place = self.place.clone();
        let read = self.lane.read(move |c| {
            if let Some(path) = &path {
                attach_vc(c, path)?;
            }
            // deferred: the snapshot starts at F's first statement; the guard rolls back at the end, `Ok` or `Err`
            let tx = c.unchecked_transaction()?;
            let out = f(&tx);
            drop(tx);
            out
        });
        async move {
            let _place = match &place {
                Some(place) => Some(place.acquire().await.map_err(|_| urdr::Error::Closed)?),
                None => None,
            };
            read.await
        }
    }
}

pub struct CodeStore {
    /// The store thread, until [`CodeStore::closer`] takes it to end it.
    store: Mutex<Option<Store>>,
    /// The reads of questions, and those of the index's own work: one lane of threads.
    reader: Reader,
    work: Reader,
    /// The store thread's one writer: only `snapshot.rs` and its children can call it (the type's methods are private
    /// there), so no other module writes a row.
    pub(crate) writer: crate::snapshot::Writer,
    memo: crate::memo::Shared,
    /// The published snapshot, the read pool and the settings of the reads (`reads.rs`).
    shared: Arc<crate::reads::Shared>,
    path: PathBuf,
    /// The embedding model's tokenizer, when the hub has set one (`tokens.rs`): what tier 1 and the overlay fit their
    /// chunks to.
    tokens: Mutex<Option<Arc<dyn crate::tokens::TokenCount>>>,
    /// The hub's change bus and this store's name on it, once the hub made the store its owner
    /// ([`CodeStore::publish_to`]): each published snapshot is one change.
    pub(crate) bus: std::sync::OnceLock<(straumr::Bus, straumr::StoreId)>,
    /// The parser set the passes chunk with, shared with the hub's other stores.
    parsers: Arc<crate::chunk::Parsers>,
}

/// `file:PATH?mode=ro`, with what a SQLite URI treats specially percent-encoded.
fn ro_uri(path: &Path) -> String {
    let mut out = String::from("file:");
    for c in path.to_string_lossy().chars() {
        match c {
            '%' | '?' | '#' => out.push_str(&format!("%{:02X}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push_str("?mode=ro");
    out
}

/// The vector cache at PATH attached read-only as `vc` on the reader's connection C, unless it is already (another one
/// is detached first). What is attached is the connection's own state, so the connection is asked. SQLite names a file by
/// its true path: a PATH with a link in it is attached again for each read, which is right and a little slower. Outside
/// a transaction only.
pub fn attach_vc(c: &Connection, path: &Path) -> rusqlite::Result<()> {
    let attached: Option<String> = c
        .prepare("select file from pragma_database_list where name = 'vc'")?
        .query_map([], |r| r.get(0))?
        .next()
        .transpose()?;
    match attached {
        Some(file) if Path::new(&file) == path => return Ok(()),
        Some(_) => c.execute_batch("detach database vc")?,
        None => {}
    }
    c.execute("attach database ?1 as vc", [ro_uri(path)])?;
    Ok(())
}

impl CodeStore {
    /// Open (creating) the store at `path`, WAL, mode 0600. The binary passes `<state>/code/<project-id>.db`. A store
    /// of another schema version is not migrated: it is removed and made anew, and the next pass rebuilds it from the
    /// tree (no migrations before the launch; [`crate::schema`]). urdr's open decides that, as for every store (the
    /// store's `urdr::Schema`, `urdr::schema::open`): only a schema read as another number resets the file; one that
    /// cannot be read fails the open and stays.
    ///
    /// This is the text-only open: its parser set has no grammar, so every file reads as text. It stays `pub` for the
    /// integration tests (ten files open a store this way); product code opens through [`CodeStore::open_with`], which
    /// takes the hub's shared parsers.
    pub fn open(b: &saman::Blocking, path: &Path) -> Result<CodeStore, StoreError> {
        CodeStore::open_with(b, path, Arc::new(crate::chunk::Parsers::text_only()))
    }

    /// [`CodeStore::open`] with PARSERS, the holder of the parser set its passes chunk with (the hub's, shared by every
    /// store; a store opened without one reads every file as text).
    pub fn open_with(
        b: &saman::Blocking,
        path: &Path,
        parsers: Arc<crate::chunk::Parsers>,
    ) -> Result<CodeStore, StoreError> {
        CodeStore::open_in(b, path, parsers, &urdr::disk::Disks::default())
    }

    /// [`CodeStore::open_with`] on DISKS: the store shares its disk's one pressure with every store opened on the same
    /// `Disks` (the hub's caches hold one, [`CodeStores::disks`]).
    pub fn open_in(
        b: &saman::Blocking,
        path: &Path,
        parsers: Arc<crate::chunk::Parsers>,
        disks: &urdr::disk::Disks,
    ) -> Result<CodeStore, StoreError> {
        let spec = || StoreSpec {
            path: path.to_path_buf(),
            mode: Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&crate::schema::SCHEMA_CHAIN),
        };
        let (store, handle) = Store::spawn_readers(b, spec(), disks, READERS)?;
        // a merge a kill cut left a `building` segment: it was never live, and it is gone before anything reads: the
        // store thread's first request, so the file has one writer from its first statement
        saman::apart(b, "hrafn-open-code", async {
            handle.write(crate::snapshot::drop_building).await
        })??;
        // every read is on the store's read lane; what the writer does to its own connection (a vacuum, its page cache)
        // stays on the store thread
        let shared = Arc::new(crate::reads::Shared::open(b, handle.clone())?);
        // a graph is of one state of the file: every change frees the ones kept
        let memo = crate::memo::Shared::default();
        let kept = memo.clone();
        handle.on_commit(Arc::new(move |now| {
            crate::memo::lock(&kept).graphs.clear(now);
        }));
        Ok(CodeStore {
            store: Mutex::new(Some(store)),
            writer: crate::snapshot::Writer::new(handle.on_owner()),
            work: Reader {
                lane: handle.clone(),
                place: Some(Arc::new(tokio::sync::Semaphore::new(1))),
            },
            reader: Reader {
                lane: handle,
                place: None,
            },
            memo,
            shared,
            path: path.to_path_buf(),
            tokens: Mutex::new(None),
            bus: std::sync::OnceLock::new(),
            parsers,
        })
    }

    /// The holder of the parser set this store's passes chunk with: each pass takes the set once at its start.
    pub fn parsers(&self) -> &Arc<crate::chunk::Parsers> {
        &self.parsers
    }

    /// This store is the owner of NAME on BUS: registered at the instance and epoch its file holds (a subscriber of the
    /// same instance at that epoch resumes, any other resyncs once), and every snapshot published from now on is one
    /// change there, once it is made (data-flow design §3).
    pub async fn publish_to(&self, bus: straumr::Bus, name: &str) -> Result<(), StoreError> {
        let store = straumr::StoreId::from(name);
        bus.register(
            store.clone(),
            &self.instance_id().await?,
            self.epoch().await?,
        );
        // the store thread's pressure is a fact on the same bus (`store-pressure/code/<id>.db`)
        self.reader.lane.publish_pressure(&bus);
        if self.bus.set((bus, store)).is_err() {
            tracing::warn!("{name}: the store publishes on a bus already");
        }
        Ok(())
    }

    /// The tokenizer the chunks are fitted to from now on (none: the byte bound alone; `tokens.rs`). Files already
    /// chunked keep their rows: they are fitted when their content next changes.
    pub fn set_token_count(&self, tokens: Option<Arc<dyn crate::tokens::TokenCount>>) {
        *saman::lock(&self.tokens) = tokens;
    }

    /// The tokenizer chunks are fitted to now.
    pub(crate) fn token_count(&self) -> Option<Arc<dyn crate::tokens::TokenCount>> {
        saman::lock(&self.tokens).clone()
    }

    /// The store's file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The store's version now ([`urdr::Handle::version`]): it moves with every commit of the store thread. What is kept
    /// beside the store is keyed by it, so a write makes it a miss.
    pub fn version(&self) -> urdr::Version {
        self.reader.lane.version()
    }

    /// The versions that a read which begins now has to be of: this store's, and CACHE's when the read attaches it.
    pub(crate) fn now(&self, cache: Option<&crate::cache::VectorCache>) -> crate::memo::Now {
        crate::memo::Now {
            store: self.version(),
            cache: cache.map(crate::cache::VectorCache::version),
        }
    }

    /// The store's name as a holder of the vector cache's keys: its file's stem (`<id>` of `<state>/code/<id>.db`).
    pub fn holder_id(&self) -> String {
        self.path
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
    }

    /// F run on a reader's connection with the vector cache at PATH attached read-only as `vc`: the read of the index's
    /// own work (what has no vector yet, what a cache holds for this store), one at a time with its other reads
    /// ([`CodeStore::work`]).
    pub async fn attach_cache<R: Send + 'static>(
        &self,
        path: &Path,
        f: impl FnOnce(&rusqlite::Connection) -> urdr::Result<R> + Send + 'static,
    ) -> Result<R, StoreError> {
        Ok(self.work.read_with(Some(path.to_path_buf()), f).await?)
    }

    /// The store's reads for a question, on its reader threads.
    pub fn handle(&self) -> &Reader {
        &self.reader
    }

    /// The reads of the index's own work (a pass, a worktree's job, the vectors): one at a time, so they never hold the
    /// readers that questions need.
    pub(crate) fn work(&self) -> &Reader {
        &self.work
    }

    /// What the store thread says of its disk now (the pressure and when it last measured it): the thread is its one
    /// writer, and a producer reads it (`urdr::pressure`).
    pub fn pressure(&self) -> urdr::pressure::Reading {
        self.reader.lane.pressure()
    }

    /// The thread's readings for a producer that waits on them (read the value, then wait for a change).
    pub fn pressure_watch(&self) -> urdr::pressure::Watch {
        self.reader.lane.pressure_watch()
    }

    /// The store's disk and the store that holds it ([`urdr::Handle::disk_view`]).
    pub fn disk_view(&self) -> Option<urdr::disk::DiskView> {
        self.reader.lane.disk_view()
    }

    /// The store thread takes EVENT as a measurement of its own: a test's way to put the store under pressure.
    #[cfg(feature = "test-hooks")]
    pub async fn observe_pressure(&self, event: urdr::pressure::Event) -> Result<(), StoreError> {
        Ok(self.reader.lane.observe(event).await?)
    }

    /// The store thread itself: a test's way to hold the writer while it asks questions.
    #[cfg(feature = "test-hooks")]
    pub fn store_thread(&self) -> urdr::Handle {
        self.reader.lane.on_owner()
    }

    /// The published snapshot and the read pool (`reads.rs`).
    pub(crate) fn shared(&self) -> Arc<crate::reads::Shared> {
        Arc::clone(&self.shared)
    }

    /// What queries keep between two changes of the store (`memo.rs`).
    pub(crate) fn memo(&self) -> crate::memo::Shared {
        self.memo.clone()
    }

    /// Insert or replace a file's base row (its content must be stored: a row of a parsed file without content is
    /// refused). The content the row named before is swept when nothing else names it.
    pub async fn put_file(&self, f: FileRow) -> Result<(), StoreError> {
        self.apply(vec![Change::Put {
            view: View::Base,
            row: f,
            content: None,
            force: false,
            edit_at: None,
        }])
        .await?
        .outcomes()
        .map(drop)
    }

    /// Replace everything stored for the base row of PATH's content BLOB: its row (from the one there, or a code row)
    /// and its chunks and symbols, in one transaction. Returns the new chunk ids, in order.
    pub async fn replace_chunks(
        &self,
        path: &str,
        blob: &str,
        chunks: Vec<ChunkIn>,
        symbols: Vec<SymbolIn>,
    ) -> Result<Vec<i64>, StoreError> {
        let p = path.to_string();
        let row = self
            .reader
            .read(move |c| {
                Ok(c.query_row(
                    "select class, lang, generated, size, indexed_at, parsed from file where tree = 0 and path = ?1",
                    [&p],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? != 0,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )
                .ok())
            })
            .await?;
        let (class, lang, generated, size, indexed_at) =
            row.unwrap_or_else(|| ("code".into(), "text".into(), false, 0, 0));
        let row = FileRow {
            path: path.to_string(),
            blob: Some(blob.to_string()),
            class,
            lang,
            generated,
            size: size.try_into().unwrap_or(0),
            indexed_at,
            parsed: true,
        };
        let out = self
            .apply(vec![Change::Put {
                view: View::Base,
                row,
                content: Some(Content {
                    chunks,
                    symbols,
                    ..Content::default()
                }),
                force: true,
                edit_at: None,
            }])
            .await?
            .outcomes()?;
        Ok(chunks_of(out))
    }

    /// Remove a file's base row, with its chunks, FTS rows and symbols unless a worktree's row still names them.
    pub async fn delete_file(&self, path: &str) -> Result<(), StoreError> {
        self.apply(vec![Change::Remove {
            view: View::Base,
            path: path.to_string(),
        }])
        .await?
        .outcomes()
        .map(drop)
    }

    pub async fn meta_get(&self, key: &str) -> Result<Option<String>, StoreError> {
        let key = key.to_string();
        Ok(self.reader.read(move |c| urdr::meta(c, &key)).await?)
    }

    pub async fn meta_set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.apply(vec![Change::Meta {
            key: key.to_string(),
            value: value.to_string(),
        }])
        .await?
        .outcomes()
        .map(drop)
    }

    /// Stop the store thread and close the connection. Blocking: not for an async worker.
    pub fn shutdown(self) {
        let taken = saman::lock(&self.store).take();
        if let Some(s) = taken {
            s.shutdown();
        }
    }

    /// What ends this store's thread, whoever else holds the store: [`Closer::close`] queues the stop behind the writes
    /// already queued, waits for the thread to end and so for the connection to close. It blocks, so it runs on a
    /// blocking pool and never on an async worker. After it every call on the store (any clone of its `Arc`) is
    /// `Closed`, and [`CodeStore::is_closed`] is true.
    pub fn closer(&self) -> Closer {
        Closer(saman::lock(&self.store).take())
    }

    /// Whether the store's thread has ended (or is ending): a closed store answers no call, and its file is free for
    /// another opener.
    pub fn is_closed(&self) -> bool {
        saman::lock(&self.store).is_none()
    }
}

/// The end of one store's thread ([`CodeStore::closer`]).
pub struct Closer(Option<Store>);

impl Closer {
    /// Queue the stop and wait for the thread to end, and with it the read lane (a read in flight ends first, a read that
    /// begins after is refused): when this returns the store holds no connection on its file. Blocking.
    pub fn close(self) {
        if let Some(s) = self.0 {
            s.shutdown();
        }
    }
}

/// The open code stores of one state, by file: the one owner of "which handle is on this file". While a store of a file is
/// open, a second open gets that store and not a second thread on the file; a closed store ([`CodeStore::closer`]) is
/// never handed out. The hub's caches hold one ([`CodeStores::open_project`] is the project's, the manager's and the packs'
/// sweep's one opener).
#[derive(Default)]
pub struct CodeStores {
    open: Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<CodeStore>>>,
    /// The open of a store, one opener at a time.
    opening: saman::Serial,
    /// The disks of the stores opened here, and of the other stores of the same owner (the caches' vectors, the history):
    /// one pressure for each device.
    disks: urdr::disk::Disks,
}

impl CodeStores {
    /// The opener whose stores share DISKS.
    pub fn with_disks(disks: urdr::disk::Disks) -> CodeStores {
        CodeStores {
            disks,
            ..CodeStores::default()
        }
    }

    /// The disks of this owner's stores.
    pub fn disks(&self) -> &urdr::disk::Disks {
        &self.disks
    }

    /// Project ID's store under STATE as [`CodeStore::open_project`] opens it, or the one already open on that file.
    pub fn open_project(
        &self,
        b: &saman::Blocking,
        state: &Path,
        id: &str,
        parsers: Arc<crate::chunk::Parsers>,
    ) -> Result<Arc<CodeStore>, StoreError> {
        let path = CodeStore::path_of(state, id);
        // one opener at a time (`opening`): two openers of one file never both open it. The map is locked to look and to
        // enter, never over the open.
        let _turn = self.opening.enter(b);
        let held = {
            let mut open = saman::lock(&self.open);
            open.retain(|_, w| w.upgrade().is_some_and(|s| !s.is_closed()));
            open.get(&path).and_then(std::sync::Weak::upgrade)
        };
        if let Some(store) = held {
            return Ok(store);
        }
        let store = Arc::new(CodeStore::open_project_in(
            b,
            state,
            id,
            parsers,
            &self.disks,
        )?);
        saman::lock(&self.open).insert(path, Arc::downgrade(&store));
        Ok(store)
    }
}

/// The chunk ids of a one-change batch's `Put`.
pub(crate) fn chunks_of(out: Vec<Outcome>) -> Vec<i64> {
    out.into_iter()
        .find_map(|o| match o {
            Outcome::Chunks(ids) => Some(ids),
            _ => None,
        })
        .unwrap_or_default()
}
