//! The machine-wide vector cache (Hrafn redesign §7.1, MP-6/7/21): one SQLite file per fingerprint,
//! `<state>/vectors/<fingerprint-hex16>.db`, written by one process (the hub) and read by every repo store's connection,
//! which attaches it read-only as `vc` (`store::attach_vc`).
//!
//! - **Tables.** `chunk_vec` and `path_vec` `(key, bits, vec, scale, last_used)`, one per [`KeyKind`]; `meta` holds the
//!   full fingerprint and its record (a file whose `fingerprint` is another is refused, so two fingerprints with the
//!   same first 16 hex characters never share one); `holder` and `held` say which repo stores hold which keys.
//! - **The centre.** Sign bits around zero keep little of a corpus whose values lean one way, so the first
//!   [`CENTRE_SAMPLE`] chunk vectors written make a mean, kept once in `meta` (`centre`), and every sign bit is taken
//!   around it ([`quantize_around`]: the stored rows' and the query's). The int8 values and the scale are the vector's
//!   own, so the rerank is unchanged. A vector that comes in the stored form of another source (a pack, a server) has
//!   its sign bits taken again from its int8 values.
//! - **One writer.** [`VectorCache::open_writer`] opens a writable `urdr::Store`, which takes the file's one lease,
//!   `<db>.writer` (it holds the writer's PID; urdr owns it): a writer in another process is refused with
//!   [`StoreError::Busy`], and one of this process is waited for until its end. Readers ([`VectorCache::open`], and the
//!   stores' `vc`) never block: WAL.
//! - **Collection.** A key is kept while a live holder holds it; of the rest, the most recently used are kept up to a
//!   cap in bytes ([`default_cap`]: twice the held keys' bytes, at least [`MIN_CAP`]). `last_used` is a logical clock,
//!   moved by a write and by a holder's taking or dropping the key.

use crate::store::{KeyKind, StoreError};
use rusqlite::{Connection, OptionalExtension, params};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use urdr::{Handle, Mode, Store, StoreSpec};

/// A vector as the cache stores it: `vec` holds the sign bits (`dims / 8` bytes, rounded up) and then the int8 values
/// (`urdr::graph::search::vec::quantize`), `scale` their scale; `bits` is 8.
#[derive(Clone, Debug, PartialEq)]
pub struct QuantRow {
    pub key: [u8; 32],
    pub bits: u8,
    pub vec: Vec<u8>,
    pub scale: f64,
}

/// The least cap [`default_cap`] gives: 1 GiB.
pub const MIN_CAP: u64 = 1 << 30;

/// MP-7's cap on unheld keys' bytes: twice what live holders hold, and at least [`MIN_CAP`].
pub fn default_cap(live_bytes: u64) -> u64 {
    live_bytes.saturating_mul(2).max(MIN_CAP)
}

/// The cache file's tables. A row's bytes, for the cap, are its key's 32 and its stored vector's.
const CACHE_TABLES: &str = "create table chunk_vec(key blob primary key, bits integer not null, vec blob not null, scale real not null,
                            last_used integer not null) without rowid;
     create index chunk_vec_used on chunk_vec(last_used);
     create table path_vec(key blob primary key, bits integer not null, vec blob not null, scale real not null,
                           last_used integer not null) without rowid;
     create index path_vec_used on path_vec(last_used);
     create table holder(id text primary key, root text not null, live integer not null,
                         last_refresh integer not null);
     create table held(holder text not null, kind integer not null, key blob not null,
                       primary key(holder, kind, key)) without rowid;
     create index held_key on held(kind, key);";

fn cache_create() -> String {
    CACHE_TABLES.to_string()
}

/// The cache file's schema chain: derived (content-keyed; the embedder fills it again), number 1 in `meta.schema`,
/// beside the `fingerprint` and `record` rows the writer adds.
pub static CACHE_SCHEMA: urdr::Schema = urdr::Schema {
    file: "vectors/<fingerprint>.db",
    place: urdr::schema::Place::Pattern(urdr::schema::Root::State, "vectors/*.db"),
    class: urdr::schema::Class::Derived,
    base: 1,
    create: cache_create,
    steps: &[],
    refill: urdr::schema::Refill::OwnerPass,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&CACHE_SCHEMA));

/// How many chunk vectors the centre is the mean of: the first this many written to a fingerprint's cache.
pub const CENTRE_SAMPLE: usize = 256;

/// The centre in `meta`, if it was made.
fn centre_in(c: &Connection) -> rusqlite::Result<Option<Vec<f32>>> {
    let text: Option<String> = c
        .query_row("select value from meta where key = 'centre'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

/// The number of dimensions of a stored vector of LEN bytes (its sign bits, then a byte a dimension).
fn dims_of_len(len: usize) -> Option<usize> {
    (1..=len).find(|d| d + d.div_ceil(8) == len)
}

/// Whether the eval turned centring off for this cache (`meta.centring = 'off'`).
fn centring_off(c: &Connection) -> rusqlite::Result<bool> {
    Ok(
        c.query_row("select value from meta where key = 'centring'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .is_some_and(|v| v == "off"),
    )
}

/// VEC (sign bits, then int8 values, SCALE) with its sign bits taken around CENTRE: bit `i` is set when
/// `value[i] - centre[i] > 0`. A vector of another size is left as it is.
fn recentre(vec: &mut [u8], scale: f64, centre: &[f32]) {
    let dims = centre.len();
    let bytes = dims.div_ceil(8);
    if vec.len() != bytes + dims {
        return;
    }
    for (i, c) in centre.iter().enumerate() {
        let x = f64::from(vec[bytes + i] as i8) * scale - f64::from(*c);
        if x > 0.0 {
            vec[i >> 3] |= 1 << (i & 7);
        } else {
            vec[i >> 3] &= !(1 << (i & 7));
        }
    }
}

/// V, the vector of KEY, in the stored form: its sign bits around zero, then one byte a dimension.
pub fn quant_row(key: [u8; 32], v: &[f32]) -> QuantRow {
    let (mut vec, ints, scale) = urdr::graph::search::vec::quantize(v);
    vec.extend(ints.iter().map(|&i| i as u8));
    QuantRow {
        key,
        bits: 8,
        vec,
        scale,
    }
}

/// The query vector V's sign bits, int8 values and scale as [`quantize`](urdr::graph::search::vec::quantize) gives
/// them, but with the sign bits taken around CENTRE (as the stored vectors' are). No centre, or one of another size:
/// around zero.
pub fn quantize_around(v: &[f32], centre: Option<&[f32]>) -> (Vec<u8>, Vec<i8>, f64) {
    let (mut bits, ints, scale) = urdr::graph::search::vec::quantize(v);
    if let Some(c) = centre.filter(|c| c.len() == v.len()) {
        for (i, (x, m)) in v.iter().zip(c).enumerate() {
            if x - m > 0.0 {
                bits[i >> 3] |= 1 << (i & 7);
            } else {
                bits[i >> 3] &= !(1 << (i & 7));
            }
        }
    }
    (bits, ints, scale)
}

/// Makes the centre when there is none and SAMPLE chunk vectors are stored: their mean (from their int8 values), written
/// to `meta`, and every stored vector's sign bits taken around it.
fn make_centre(c: &Connection, sample: usize) -> rusqlite::Result<()> {
    if centre_in(c)?.is_some() {
        return Ok(());
    }
    let mut st = c.prepare("select vec, scale from chunk_vec limit ?1")?;
    let rows: Vec<(Vec<u8>, f64)> = st
        .query_map([sample as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    if rows.len() < sample {
        return Ok(());
    }
    let Some(dims) = dims_of_len(rows[0].0.len()) else {
        return Ok(());
    };
    let bytes = dims.div_ceil(8);
    let mut sum = vec![0f64; dims];
    let mut used = 0usize;
    for (v, scale) in &rows {
        if v.len() != bytes + dims {
            continue;
        }
        used += 1;
        for (i, s) in sum.iter_mut().enumerate() {
            *s += f64::from(v[bytes + i] as i8) * scale;
        }
    }
    if used == 0 {
        return Ok(());
    }
    let centre: Vec<f32> = sum.iter().map(|s| (*s / used as f64) as f32).collect();
    let text: Vec<String> = centre.iter().map(f32::to_string).collect();
    c.execute(
        "insert or replace into meta(key, value) values ('centre', ?1)",
        [format!("[{}]", text.join(","))],
    )?;
    for t in ["chunk_vec", "path_vec"] {
        let all: Vec<(Vec<u8>, Vec<u8>, f64)> = {
            let mut st = c.prepare(&format!("select key, vec, scale from {t}"))?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut up = c.prepare(&format!("update {t} set vec = ?1 where key = ?2"))?;
        for (key, mut vec, scale) in all {
            recentre(&mut vec, scale, &centre);
            up.execute(params![vec, key])?;
        }
    }
    Ok(())
}

/// The table of KIND's vectors.
fn table(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Chunk => "chunk_vec",
        KeyKind::Path => "path_vec",
    }
}

/// Whether a live holder holds `v.key` of KIND (SQL over a row `v` of KIND's table).
fn held_sql(kind: KeyKind) -> String {
    format!(
        "exists (select 1 from held h join holder o on o.id = h.holder
                 where h.kind = {} and h.key = v.key and o.live = 1)",
        kind.as_i64()
    )
}

/// The next value of the logical clock `last_used`.
fn next_used(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row(
        "select coalesce(max(m), 0) + 1 from (select max(last_used) m from chunk_vec
                                              union all select max(last_used) from path_vec)",
        [],
        |r| r.get(0),
    )
}

/// One fingerprint's cache file.
pub struct VectorCache {
    // dropped before the lock: the connection's thread is told to stop first; taken by [`VectorCache::close`]
    store: Mutex<Option<Store>>,
    handle: Handle,
    path: PathBuf,
    fp_hex: String,
}

impl VectorCache {
    /// `<state>/vectors`: the folder of the caches (the one door to its name).
    pub fn dir_of(state: &Path) -> PathBuf {
        state.join("vectors")
    }

    /// `<dir>/<fp_hex[..16]>.db`.
    pub fn file_of(dir: &Path, fp_hex: &str) -> PathBuf {
        dir.join(format!("{}.db", &fp_hex[..fp_hex.len().min(16)]))
    }

    /// A reader of FP_HEX's cache in DIR (the file must exist). A file whose `meta.fingerprint` is not FP_HEX is
    /// refused ([`StoreError::Mismatch`]). (The record is the writer's to keep: a reader takes it only for symmetry.)
    pub fn open(
        b: &saman::Blocking,
        dir: &Path,
        fp_hex: &str,
        _record_json: &str,
    ) -> Result<VectorCache, StoreError> {
        let path = Self::file_of(dir, fp_hex);
        if !eitri::fs::present(b, &path) {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: no vector cache", path.display()),
            )));
        }
        check_fingerprint(&path, fp_hex)?;
        let (store, handle) = Store::spawn(
            b,
            StoreSpec {
                path: path.clone(),
                mode: Mode::ReadOnly {
                    readers: urdr::READERS,
                },
                must_exist: false,
                schema: None,
            },
        )?;
        Ok(VectorCache {
            store: Mutex::new(Some(store)),
            handle,
            path,
            fp_hex: fp_hex.to_string(),
        })
    }

    /// The writer of FP_HEX's cache in DIR, created (0600, WAL) when there is none. Refused while a writer in another
    /// process holds the file's lease ([`StoreError::Busy`]; one of this process is waited for), and for a file of
    /// another fingerprint.
    pub fn open_writer(
        b: &saman::Blocking,
        dir: &Path,
        fp_hex: &str,
        record_json: &str,
    ) -> Result<VectorCache, StoreError> {
        VectorCache::open_writer_in(b, dir, fp_hex, record_json, &urdr::disk::Disks::default())
    }

    /// [`VectorCache::open_writer`] on DISKS: the cache shares its disk's one pressure with the other stores on DISKS.
    pub fn open_writer_in(
        b: &saman::Blocking,
        dir: &Path,
        fp_hex: &str,
        record_json: &str,
        disks: &urdr::disk::Disks,
    ) -> Result<VectorCache, StoreError> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let path = Self::file_of(dir, fp_hex);
        if eitri::fs::present(b, &path) {
            check_fingerprint(&path, fp_hex)?;
        }
        let spec = || StoreSpec {
            path: path.clone(),
            mode: Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&CACHE_SCHEMA),
        };
        // the store takes the file's one lease (urdr's): a writer in another process refuses it, naming its PID
        let (store, handle) = Store::spawn_on(b, spec(), disks, saman::beat::Health::Shown)
            .map_err(|e| match e {
                urdr::Error::Leased { holder, .. } => StoreError::Busy {
                    holder,
                    file: path.clone(),
                },
                other => other.into(),
            })?;
        // a new file's identity is the store thread's first request (the caller needs no runtime): the file has one
        // writer from its first statement
        let (fp, record) = (fp_hex.to_string(), record_json.to_string());
        saman::apart(b, "hrafn-open-vectors", async {
            handle
                .write(move |c| {
                    c.execute(
                        "insert or ignore into meta(key, value) values ('fingerprint', ?1), ('record', ?2)",
                        params![fp, record],
                    )?;
                    Ok(())
                })
                .await
        })??;
        Ok(VectorCache {
            store: Mutex::new(Some(store)),
            handle,
            path,
            fp_hex: fp_hex.to_string(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The version of the vectors now ([`urdr::Handle::version`]): what is made from them is kept under it.
    pub fn version(&self) -> urdr::Version {
        self.handle.version()
    }

    /// What the cache's store thread says of its disk now (`urdr::pressure`): the vectors tier 2 writes land here.
    pub fn pressure(&self) -> urdr::pressure::Reading {
        self.handle.pressure()
    }

    /// The thread's readings for a producer that waits on them (read the value, then wait for a change).
    pub fn pressure_watch(&self) -> urdr::pressure::Watch {
        self.handle.pressure_watch()
    }

    /// The cache's disk and the store that holds it ([`urdr::Handle::disk_view`]).
    pub fn disk_view(&self) -> Option<urdr::disk::DiskView> {
        self.handle.disk_view()
    }

    /// The cache thread's pressure is the fact `store-pressure/vectors/<file>` on BUS from now on.
    pub fn publish_pressure(&self, bus: &straumr::Bus) {
        self.handle.publish_pressure(bus);
    }

    /// The store thread takes EVENT as a measurement of its own: a test's way to put the cache under pressure.
    #[cfg(feature = "test-hooks")]
    pub async fn observe_pressure(&self, event: urdr::pressure::Event) -> Result<(), StoreError> {
        Ok(self.handle.observe(event).await?)
    }

    /// The full fingerprint (64 hex characters) its vectors are of.
    pub fn fp_hex(&self) -> &str {
        &self.fp_hex
    }

    /// The model's name (`model_id`) from the record the file was made with: what it is called when no embedder of the
    /// hub states this fingerprint now (the engine is down, or the model was set aside). None when the record has none.
    pub async fn model_id(&self) -> Option<String> {
        let text: Option<String> = self
            .handle
            .read(|c| {
                Ok(
                    c.query_row("select value from meta where key = 'record'", [], |r| {
                        r.get(0)
                    })
                    .optional()?,
                )
            })
            .await
            .ok()
            .flatten();
        let v: serde_json::Value = serde_json::from_str(&text?).ok()?;
        v.get("model_id")?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// Whether each of KEYS has a vector of KIND.
    pub async fn has(&self, kind: KeyKind, keys: &[[u8; 32]]) -> Result<Vec<bool>, StoreError> {
        let keys = keys.to_vec();
        Ok(self
            .handle
            .read(move |c| {
                let mut st = c.prepare(&format!("select 1 from {} where key = ?1", table(kind)))?;
                let mut out = Vec::with_capacity(keys.len());
                for k in &keys {
                    out.push(st.exists([k.as_slice()])?);
                }
                Ok(out)
            })
            .await?)
    }

    /// ROWS quantized and written (a key's vector replaced). A row of other than DIMS values is an error, and nothing
    /// of the batch is written.
    pub async fn put(
        &self,
        kind: KeyKind,
        dims: u32,
        rows: &[([u8; 32], Vec<f32>)],
    ) -> Result<(), StoreError> {
        if let Some((_, v)) = rows.iter().find(|(_, v)| v.len() != dims as usize) {
            return Err(StoreError::Io(io::Error::other(format!(
                "a vector of {} dims, the fingerprint says {dims}",
                v.len()
            ))));
        }
        let rows: Vec<QuantRow> = rows.iter().map(|(key, v)| quant_row(*key, v)).collect();
        self.put_quantized(kind, &rows).await
    }

    /// Rows already in the stored form written as they are (a vector pack's), their sign bits taken again around the
    /// [centre](Self::centre) when there is one (a pack's or a server's bits are around zero). The write that brings
    /// the chunk vectors to [`CENTRE_SAMPLE`] makes the centre.
    pub async fn put_quantized(&self, kind: KeyKind, rows: &[QuantRow]) -> Result<(), StoreError> {
        let rows = rows.to_vec();
        Ok(self
            .handle
            .write(move |c| {
                let used = next_used(c)?;
                let centre = centre_in(c)?;
                let mut st = c.prepare(&format!(
                    "insert or replace into {}(key, bits, vec, scale, last_used) values (?1, ?2, ?3, ?4, ?5)",
                    table(kind)
                ))?;
                for r in &rows {
                    let mut vec = r.vec.clone();
                    if let Some(centre) = &centre {
                        recentre(&mut vec, r.scale, centre);
                    }
                    st.execute(params![r.key.as_slice(), r.bits, vec, r.scale, used])?;
                }
                if centre.is_none() && !centring_off(c)? {
                    make_centre(c, CENTRE_SAMPLE)?;
                }
                Ok(())
            })
            .await?)
    }

    /// Whether this cache takes its sign bits around a centre (the default) or around zero (the eval's `--no-centre`:
    /// the policy measured both ways). Set before the first vector is written; a centre already made stays.
    pub async fn set_centring(&self, on: bool) -> Result<(), StoreError> {
        Ok(self
            .handle
            .write(move |c| {
                if on {
                    c.execute("delete from meta where key = 'centring'", [])?;
                } else {
                    c.execute(
                        "insert or replace into meta(key, value) values ('centring', 'off')",
                        [],
                    )?;
                }
                Ok(())
            })
            .await?)
    }

    /// The point the sign bits are taken around: the mean of the first [`CENTRE_SAMPLE`] chunk vectors written, made
    /// once per fingerprint (this file is the fingerprint's) and kept in `meta`. None until the sample is in; then every
    /// stored sign bit and every new one is around it (binary codes around zero lose most of their recall).
    pub async fn centre(&self) -> Result<Option<Vec<f32>>, StoreError> {
        Ok(self.handle.read(|c| Ok(centre_in(c)?)).await?)
    }

    /// The stored rows of those of KEYS that have a vector of KIND, in KEYS' order.
    pub async fn get(&self, kind: KeyKind, keys: &[[u8; 32]]) -> Result<Vec<QuantRow>, StoreError> {
        let keys = keys.to_vec();
        Ok(self
            .handle
            .read(move |c| {
                let mut st = c.prepare(&format!(
                    "select bits, vec, scale from {} where key = ?1",
                    table(kind)
                ))?;
                let mut out = Vec::new();
                for k in &keys {
                    let mut rows = st.query([k.as_slice()])?;
                    if let Some(r) = rows.next()? {
                        out.push(QuantRow {
                            key: *k,
                            bits: r.get(0)?,
                            vec: r.get(1)?,
                            scale: r.get(2)?,
                        });
                    }
                }
                Ok(out)
            })
            .await?)
    }

    /// STORE_ID (a repo store's [`crate::CodeStore::holder_id`]) is a holder, live, if it is not one yet: every store
    /// on disk is, from the hub's start (MP-21).
    pub async fn register(&self, store_id: &str) -> Result<(), StoreError> {
        let id = store_id.to_string();
        Ok(self
            .handle
            .write(move |c| {
                c.execute(
                    "insert or ignore into holder(id, root, live, last_refresh) values (?1, '', 1, 0)",
                    [id],
                )?;
                Ok(())
            })
            .await?)
    }

    /// STORE_ID, a checkout at ROOT, now holds ADDED and no longer REMOVED of KIND: its live key set's diff since its
    /// last report, sent on every refresh. It is live again from NOW (milliseconds). The keys of both lists are marked
    /// used, so a key a holder dropped is the last of the unheld to go.
    pub async fn hold(
        &self,
        store_id: &str,
        root: &Path,
        kind: KeyKind,
        added: &[[u8; 32]],
        removed: &[[u8; 32]],
        now: i64,
    ) -> Result<(), StoreError> {
        let (id, root) = (store_id.to_string(), root.to_string_lossy().into_owned());
        let (added, removed) = (added.to_vec(), removed.to_vec());
        Ok(self
            .handle
            .write(move |c| {
                c.execute(
                    "insert into holder(id, root, live, last_refresh) values (?1, ?2, 1, ?3)
                     on conflict(id) do update set root = excluded.root, live = 1,
                                                   last_refresh = excluded.last_refresh",
                    params![id, root, now],
                )?;
                let used = next_used(c)?;
                let k = kind.as_i64();
                let mut add =
                    c.prepare("insert or ignore into held(holder, kind, key) values (?1, ?2, ?3)")?;
                for key in &added {
                    add.execute(params![id, k, key.as_slice()])?;
                }
                let mut del =
                    c.prepare("delete from held where holder = ?1 and kind = ?2 and key = ?3")?;
                for key in &removed {
                    del.execute(params![id, k, key.as_slice()])?;
                }
                let mut touch = c.prepare(&format!(
                    "update {} set last_used = ?1 where key = ?2",
                    table(kind)
                ))?;
                for key in added.iter().chain(&removed) {
                    touch.execute(params![used, key.as_slice()])?;
                }
                Ok(())
            })
            .await?)
    }

    /// The keys of KIND holder HOLDER holds (its last reports' sum): what a holder that keeps no copy diffs against.
    pub async fn held(
        &self,
        holder: &str,
        kind: KeyKind,
    ) -> Result<std::collections::HashSet<[u8; 32]>, StoreError> {
        let id = holder.to_string();
        Ok(self
            .handle
            .read(move |c| {
                let mut st = c.prepare("select key from held where holder = ?1 and kind = ?2")?;
                let rows = st.query_map(params![id, kind.as_i64()], |r| r.get::<_, Vec<u8>>(0))?;
                let mut out = std::collections::HashSet::new();
                for k in rows {
                    if let Ok(k) = <[u8; 32]>::try_from(k?.as_slice()) {
                        out.insert(k);
                    }
                }
                Ok(out)
            })
            .await?)
    }

    /// Holders whose checkout is gone (no folder at their root) and that have not refreshed for IDLE by NOW
    /// (milliseconds) stop protecting their keys. How many.
    pub async fn release_gone(&self, now: i64, idle: Duration) -> Result<u32, StoreError> {
        let idle = i64::try_from(idle.as_millis()).unwrap_or(i64::MAX);
        Ok(self
            .handle
            .background()
            .write(move |c| {
                let due: Vec<(String, String)> = c
                    .prepare(
                        "select id, root from holder
                         where live = 1 and root != '' and ?1 - last_refresh >= ?2",
                    )?
                    .query_map(params![now, idle], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                let mut n = 0u32;
                // the writer's thread is no runtime's: it takes its own token
                let gone: Vec<bool> = saman::entry(|b| {
                    due.iter()
                        .map(|(_, root)| !eitri::fs::is_dir(b, Path::new(root)))
                        .collect()
                })
                .expect("the store's writer thread takes a token");
                for ((id, _), gone) in due.into_iter().zip(gone) {
                    if gone {
                        c.execute("update holder set live = 0 where id = ?1", [id])?;
                        n += 1;
                    }
                }
                Ok(n)
            })
            .await?)
    }

    /// STORE_ID is no holder any more (its repo's index was deleted): its rows go, and with them the vectors of the keys
    /// only it held. A key another holder holds keeps its vector. How many vectors went.
    pub async fn drop_holder(&self, store_id: &str) -> Result<u32, StoreError> {
        let id = store_id.to_string();
        Ok(self
            .handle
            .write(move |c| {
                let mut n = 0u32;
                for kind in [KeyKind::Chunk, KeyKind::Path] {
                    n += c.execute(
                        &format!(
                            "delete from {} where key in
                               (select h.key from held h where h.holder = ?1 and h.kind = ?2
                                and not exists (select 1 from held o
                                                where o.kind = h.kind and o.key = h.key and o.holder != ?1))",
                            table(kind)
                        ),
                        params![id, kind.as_i64()],
                    )? as u32;
                }
                c.execute("delete from held where holder = ?1", [&id])?;
                c.execute("delete from holder where id = ?1", [&id])?;
                Ok(n)
            })
            .await?)
    }

    /// STORE_ID holds KEYS of KIND no more and nothing may keep what they were made of (the deny-list names their files):
    /// their vectors go now, not at the next collection. A key that another live holder holds keeps its vector (the same
    /// text is in a file that is allowed there). How many vectors went.
    pub async fn forget(
        &self,
        store_id: &str,
        kind: KeyKind,
        keys: &[[u8; 32]],
    ) -> Result<u32, StoreError> {
        let (id, keys) = (store_id.to_string(), keys.to_vec());
        Ok(self
            .handle
            .write(move |c| {
                let k = kind.as_i64();
                let mut unhold =
                    c.prepare("delete from held where holder = ?1 and kind = ?2 and key = ?3")?;
                let mut held = c.prepare(
                    "select 1 from held h join holder o on o.id = h.holder
                     where h.kind = ?1 and h.key = ?2 and o.live = 1",
                )?;
                let mut del = c.prepare(&format!("delete from {} where key = ?1", table(kind)))?;
                let mut n = 0u32;
                for key in &keys {
                    unhold.execute(params![id, k, key.as_slice()])?;
                    if !held.exists(params![k, key.as_slice()])? {
                        n += del.execute([key.as_slice()])? as u32;
                    }
                }
                Ok(n)
            })
            .await?)
    }

    /// Whether a live holder holds each of KEYS.
    pub async fn referenced(
        &self,
        kind: KeyKind,
        keys: &[[u8; 32]],
    ) -> Result<Vec<bool>, StoreError> {
        let keys = keys.to_vec();
        Ok(self
            .handle
            .read(move |c| {
                let mut st = c.prepare(
                    "select 1 from held h join holder o on o.id = h.holder
                     where h.kind = ?1 and h.key = ?2 and o.live = 1",
                )?;
                let mut out = Vec::with_capacity(keys.len());
                for k in &keys {
                    out.push(st.exists(params![kind.as_i64(), k.as_slice()])?);
                }
                Ok(out)
            })
            .await?)
    }

    /// The bytes (key and stored vector) of the keys live holders hold.
    pub async fn live_bytes(&self) -> Result<u64, StoreError> {
        Ok(self
            .handle
            .read(|c| {
                let mut total = 0i64;
                for kind in [KeyKind::Chunk, KeyKind::Path] {
                    total += c.query_row(
                        &format!(
                            "select coalesce(sum(32 + length(v.vec)), 0) from {} v where {}",
                            table(kind),
                            held_sql(kind)
                        ),
                        [],
                        |r| r.get::<_, i64>(0),
                    )?;
                }
                Ok(u64::try_from(total).unwrap_or(0))
            })
            .await?)
    }

    /// Every key a live holder holds is kept; of the rest, the most recently used up to CAP_BYTES. How many went.
    pub async fn collect(&self, cap_bytes: u64) -> Result<u32, StoreError> {
        let cap = i64::try_from(cap_bytes).unwrap_or(i64::MAX);
        Ok(self
            .handle
            .background()
            .write(move |c| {
                let unheld = |kind: KeyKind| {
                    format!(
                        "select {}, v.key, 32 + length(v.vec), v.last_used from {} v where not {}",
                        kind.as_i64(),
                        table(kind),
                        held_sql(kind)
                    )
                };
                let sql = format!(
                    "{} union all {} order by 4 desc",
                    unheld(KeyKind::Chunk),
                    unheld(KeyKind::Path)
                );
                let rows: Vec<(i64, Vec<u8>, i64)> = c
                    .prepare(&sql)?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                let mut kept = 0i64;
                let mut n = 0u32;
                for (kind, key, bytes) in rows {
                    if kept.saturating_add(bytes) <= cap {
                        kept += bytes;
                        continue;
                    }
                    let t = if kind == 0 { "chunk_vec" } else { "path_vec" };
                    n += c.execute(&format!("delete from {t} where key = ?1"), [key])? as u32;
                }
                Ok(n)
            })
            .await?)
    }

    /// Stop the cache's thread and close it (and its writer lock). Blocking: not for an async worker (it is safe in
    /// one, the thread is joined from another).
    pub fn shutdown(self, b2: &saman::Blocking) {
        let taken = saman::lock(&self.store).take();
        if let Some(store) = taken {
            match saman::spawn_thread("hrafn-cache-shutdown", move |_b| store.shutdown()) {
                Ok(thread) => {
                    if saman::join(b2, thread).is_err() {
                        tracing::warn!("the cache's shutdown thread panicked");
                    }
                }
                Err(e) => tracing::warn!("the cache could not be shut down: {e}"),
            }
        }
    }

    /// The cache's thread ends whoever else holds the cache: what is queued to it is written first, then the connection
    /// closes, and this returns once the thread is gone (the hub's stop). After it every call on the cache is `Closed`.
    /// A second call finds nothing to do. The writer's lock goes with the thread, whoever still holds a clone of the
    /// cache: the next hub's writer finds the cache free.
    pub async fn close(&self) {
        let taken = saman::lock(&self.store).take();
        if let Some(store) = taken
            && let Err(e) =
                saman::spawn_blocking("a vector cache ends", move |_b| store.shutdown()).await
        {
            tracing::warn!("a vector cache's end: {e}");
        }
    }

    /// Whether [`VectorCache::close`] ended the cache's thread.
    pub fn is_closed(&self) -> bool {
        saman::lock(&self.store).is_none()
    }

    /// Ends when no writer holds FILE's lease any more (urdr's `<file>.writer`): the holder's exit, or its close of the
    /// cache, is the event, so a refused writer ([`StoreError::Busy`]) waits for it and tries again, with no clock.
    /// Blocking: run it on a thread of its own, never on a worker. The lease is not kept: the caller opens the writer
    /// itself.
    pub fn writer_released(b: &saman::Blocking, file: &Path) -> Result<(), StoreError> {
        Ok(urdr::wait_lease_free(b, file)?)
    }
}

/// PATH's `meta.fingerprint`, read without a write, must be FP_HEX (a file not stamped yet passes).
fn check_fingerprint(path: &Path, fp_hex: &str) -> Result<(), StoreError> {
    let c = urdr::open_probe(path)?;
    match urdr::meta(&c, "fingerprint")? {
        Some(f) if f != fp_hex => Err(StoreError::Mismatch(format!(
            "{} holds the vectors of fingerprint {f}, not {fp_hex}",
            path.display()
        ))),
        _ => Ok(()),
    }
}
