//! The save path (speed design §2.6): a watcher's `File` event for a path becomes one small transaction, with no
//! listing of the tree and no pass. The saver reads the file, takes its blob id and its grams on the CPU (never in the
//! store thread), and the store writes the row, its one-row segment and the owed parse in one commit. A path the fast
//! path cannot vouch for goes to the pass, and the exact scan names it `moved` until the pass has it.

use crate::door::TreeGit;
use crate::exact::blob_id;
use crate::files::{Config, Git, MAX_FILE_BYTES, judge};
use crate::published::trusted;
use crate::snapshot::{Change, Outcome, Stat};
use crate::state::Cause;
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use std::collections::HashSet;
use std::os::fd::AsFd;
use std::path::Path;

/// At most this many saves of one drain are single-file commands; the rest go to the pass.
pub const BURST: usize = 256;
/// A file over this many bytes is not a fast save (the one-row segment stays inside the transition budget).
pub const MAX_FAST_BYTES: u64 = 256 * 1024;
/// ... nor one with more than this many grams.
pub const MAX_FAST_GRAMS: usize = 16 * 1024;
/// The saves one transaction holds.
const PER_COMMIT: usize = 32;

/// One path the watcher saw change, with the watcher's sequence of the event (it only grows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Save {
    pub path: String,
    pub seq: u64,
}

/// What a save reads: the checkout, git's door and answers, the configuration and the hub's deny-list.
pub struct SaveCtx<'a> {
    pub root: &'a Path,
    pub git: &'a (dyn Git + Sync),
    pub door: &'a (dyn TreeGit + Sync),
    pub config: &'a Config,
    pub allow: &'a (dyn Fn(&str) -> bool + Sync),
}

/// What the saves became.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Written as single-file commands (a deleted path is one too).
    pub fast: Vec<String>,
    /// Left to the pass, for a reason the path's own rows can state: a converting path, a large file, an unknown new
    /// path, a burst's overflow.
    pub to_pass: Vec<String>,
    /// A save older than the row's own: refused.
    pub refused: Vec<String>,
    /// A `.gitattributes`, `.gitignore` or the git config changed: every path may have changed its answers, so a pass
    /// over everything is due.
    pub full_pass: bool,
}

/// Whether a change of PATH moves what the rules or git say of every path.
fn moves_every_answer(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, ".gitattributes" | ".gitignore")
        || path == ".drgnx/search.toml"
        || path == ".git/config"
        || path.starts_with(".git/info/")
}

/// What the saver made of one save.
enum Read {
    /// The file is there: its bytes, and its status before and after the read.
    File(Vec<u8>, eitri::Meta),
    /// The file is not there (or no longer a regular file).
    Gone,
    /// Not a fast save.
    Pass,
}

fn read_save(root_fd: &eitri::Pinned, path: &str) -> Read {
    match eitri::read_regular_meta(root_fd.fd.as_fd(), Path::new(path), MAX_FAST_BYTES) {
        Ok((bytes, before, after)) if before == after => Read::File(bytes, before),
        Ok(_) | Err(eitri::FsError::TooLarge { .. }) => Read::Pass,
        Err(_) => Read::Gone,
    }
}

/// Save SAVES under the base view: see the module doc.
pub async fn saved(
    store: &CodeStore,
    ctx: &SaveCtx<'_>,
    saves: &[Save],
) -> Result<Saved, StoreError> {
    let mut out = Saved::default();
    let mut todo: Vec<&Save> = Vec::new();
    for s in saves {
        if moves_every_answer(&s.path) {
            out.full_pass = true;
        } else if todo.len() < BURST {
            todo.push(s);
        } else {
            out.to_pass.push(s.path.clone());
        }
    }
    let snap = store.snapshot(View::Base).await?;
    let root_fd = eitri::open_path(ctx.root, eitri::Kind::Dir)
        .map_err(|e| StoreError::Io(std::io::Error::other(format!("project root: {e}"))))?;
    let mut files: Vec<(&Save, Vec<u8>, eitri::Meta)> = Vec::new();
    let mut gone: Vec<&Save> = Vec::new();
    for s in todo {
        match read_save(&root_fd, &s.path) {
            Read::File(bytes, before) => files.push((s, bytes, before)),
            Read::Gone if snap.get(&s.path).is_some() => gone.push(s),
            Read::Gone => {}
            Read::Pass => out.to_pass.push(s.path.clone()),
        }
    }
    // a path no row names is a new file only when git lists it (tracked, or untracked and not ignored)
    let unknown: Vec<String> = files
        .iter()
        .filter(|(s, ..)| snap.get(&s.path).is_none())
        .map(|(s, ..)| s.path.clone())
        .collect();
    let present: HashSet<String> = ctx.git.present(ctx.root, &unknown)?.into_iter().collect();
    files.retain(|(s, ..)| snap.get(&s.path).is_some() || present.contains(&s.path));
    // a conversion (`core.autocrlf`, a filter, `eol`, `ident`) makes the blob git would store another one than the bytes'
    let paths: Vec<String> = files.iter().map(|(s, ..)| s.path.clone()).collect();
    let converts: HashSet<String> = ctx.door.filtered(ctx.root, &paths)?.into_iter().collect();
    let (converting, plain): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|(s, ..)| converts.contains(&s.path));
    out.to_pass
        .extend(converting.into_iter().map(|(s, ..)| s.path.clone()));
    let judged = judge(
        ctx.root,
        ctx.git,
        ctx.config,
        ctx.allow,
        &plain
            .iter()
            .map(|(s, b, _)| (s.path.as_str(), b.as_slice()))
            .collect::<Vec<_>>(),
    )?;
    let at_ns = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    // each save as the change it is, with the path it names
    let mut changes: Vec<(String, Change)> = Vec::new();
    for ((s, bytes, meta), listed) in plain.into_iter().zip(judged) {
        let Some(l) = listed else {
            out.to_pass.push(s.path.clone());
            continue;
        };
        let grams = crate::ngram::build_all(&bytes);
        if grams.keys.len() > MAX_FAST_GRAMS {
            out.to_pass.push(s.path.clone());
            continue;
        }
        if snap
            .get(&s.path)
            .is_some_and(|e| e.blob == l.blob && !e.owed)
        {
            // the same bytes the row holds: nothing to write
            out.fast.push(s.path.clone());
            continue;
        }
        let stat = trusted(Stat::of(&meta), at_ns).map(|st| (st, at_ns));
        changes.push((
            s.path.clone(),
            Change::Saved {
                view: View::Base,
                row: crate::index::row_of(&l),
                grams: Some(grams),
                stat,
                seq: s.seq,
            },
        ));
    }
    changes.extend(gone.into_iter().map(|s| {
        (
            s.path.clone(),
            Change::Gone {
                view: View::Base,
                path: s.path.clone(),
                seq: s.seq,
            },
        )
    }));
    for batch in changes.chunks(PER_COMMIT) {
        let outcomes = store
            .apply(batch.iter().map(|(_, c)| c.clone()).collect())
            .await?
            .outcomes()?;
        for ((path, _), o) in batch.iter().zip(outcomes) {
            if o == Outcome::Refused {
                out.refused.push(path.clone());
            } else {
                out.fast.push(path.clone());
            }
        }
    }
    out.fast.sort();
    out.to_pass.sort();
    out.refused.sort();
    Ok(out)
}

/// The racy rows (written within the racy window of their file's mtime) read again and stamped once the window has
/// passed at NOW_NS (nanoseconds since the epoch): a file whose bytes still are the row's blob gets its status written,
/// so the scan trusts it from then on; one that differs is marked dirty. How many rows were stamped.
pub async fn restamp(store: &CodeStore, root: &Path, now_ns: i128) -> Result<u32, StoreError> {
    let snap = store.snapshot(View::Base).await?;
    let rows: Vec<(String, String)> = snap
        .files()
        .filter(|(_, e)| e.stat.is_none() && e.size <= RESTAMP_MAX)
        .map(|(p, e)| (p.to_string(), e.blob.clone()))
        .collect();
    if rows.is_empty() {
        return Ok(0);
    }
    let at = i64::try_from(now_ns).unwrap_or(i64::MAX);
    let root = root.to_path_buf();
    let read = saman::spawn_blocking("hrafn-restamp", move || {
        let root_fd = eitri::open_path(&root, eitri::Kind::Dir)?;
        let (mut stamps, mut dirty) = (Vec::new(), Vec::new());
        for (path, blob) in rows {
            let Ok((bytes, before, after)) =
                eitri::read_regular_meta(root_fd.fd.as_fd(), Path::new(&path), u64::MAX)
            else {
                continue;
            };
            if blob_id(&bytes) != blob {
                dirty.push(path);
            } else if before == after
                && let Some(stat) = trusted(Stat::of(&before), at)
            {
                stamps.push(Change::Stat {
                    path,
                    blob,
                    stat,
                    at,
                });
            }
        }
        Ok::<_, eitri::FsError>((stamps, dirty))
    })
    .await
    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?
    .map_err(|e| StoreError::Io(e.into()))?;
    let (stamps, dirty) = read;
    let stamped = u32::try_from(stamps.len()).unwrap_or(u32::MAX);
    for batch in stamps.chunks(256) {
        store.apply(batch.to_vec()).await?.outcomes()?;
    }
    if !dirty.is_empty() {
        let ms = i64::try_from(now_ns / 1_000_000).unwrap_or(i64::MAX);
        crate::state::mark_dirty(store, &dirty, Cause::Edit, ms).await?;
    }
    Ok(stamped)
}

/// A file over this many bytes is not read again to be stamped (its scans hash it).
const RESTAMP_MAX: u64 = 64 * MAX_FILE_BYTES;
