//! The save path (speed design §2.6): a watcher's `File` event for a path becomes one small transaction, with no
//! listing of the tree and no pass. The saver reads the file, takes its blob id and its grams on the CPU (never in the
//! store thread), and the store writes the row, its one-row segment and the owed parse in one commit. A path the fast
//! path cannot vouch for goes to the pass, and the exact scan names it `moved` until the pass has it.

use crate::door::TreeGit;
use crate::exact::blob_id;
use crate::files::{Config, Git, MAX_FILE_BYTES, judge};
use crate::published::trusted;
use crate::rules::Allow;
use crate::snapshot::{Change, Outcome, Stat};
use crate::state::Cause;
use crate::store::{CodeStore, StoreError};
use crate::tree::{TreeId, View};
use crate::unread::{Unread, read_or_why};
use std::collections::{HashMap, HashSet};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// What a save reads: the checkout, git's door and answers, the configuration and the hub's deny-list. The doors and
/// `allow` are owned: git's answers run on the `GIT` blocking class, which takes them with a copy of the configuration.
pub struct SaveCtx<'a> {
    pub root: &'a Path,
    pub git: Arc<dyn Git + Send + Sync>,
    pub door: Arc<dyn TreeGit + Send + Sync>,
    pub config: &'a Config,
    pub allow: Arc<Allow<'static>>,
    /// Now, in milliseconds, on the owner's clock.
    pub now_ms: i64,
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

/// Whether a change of PATH, a file of a checkout, moves what the rules or git say of every path. Git's own files are not
/// the checkout's: the watcher names them apart ([`crate::WatchEvent::Rules`]).
pub fn moves_every_answer(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, ".gitattributes" | ".gitignore") || path == crate::files::REPO_FILE
}

/// What the saver made of one save.
enum Read {
    /// The file is there: its bytes, and its status before and after the read.
    File(Vec<u8>, eitri::Meta),
    /// The file is not there (or no longer a regular file).
    Gone,
    /// The file is there and cannot be read.
    Unread(Unread),
    /// Not a fast save.
    Pass,
}

fn read_save(b: &saman::Blocking, root_fd: &eitri::Pinned, path: &str) -> Read {
    let read = || eitri::read_regular_meta(b, root_fd.fd.as_fd(), Path::new(path), MAX_FAST_BYTES);
    match read_or_why(b, root_fd, path, read) {
        Ok((bytes, before, after)) if before == after => Read::File(bytes, before),
        Ok(_) | Err((eitri::FsError::TooLarge { .. }, _)) => Read::Pass,
        Err((_, why)) => why.map_or(Read::Gone, Read::Unread),
    }
}

/// What the judgement of a save's read files takes, owned: git's doors, the root, the rules, the deny-list check and
/// each file's path, bytes and whether a row names it.
struct Fates {
    git: Arc<dyn Git + Send + Sync>,
    door: Arc<dyn TreeGit + Send + Sync>,
    root: PathBuf,
    config: Config,
    allow: Arc<Allow<'static>>,
    files: Vec<(String, Vec<u8>, bool)>,
}

/// What became of one read file.
enum Fate {
    /// No row names it and git does not list it: not a file of the tree.
    Unlisted,
    /// Git converts it: the pass has it.
    Converts,
    /// The listing's row for it (none: the pass has it).
    Judged(Option<crate::files::Listed>),
}

/// Each file's fate, in order, with its bytes given back: a path no row names is a new file only when git lists it
/// (tracked, or untracked and not ignored); a conversion (`core.autocrlf`, a filter, `eol`, `ident`) makes the blob
/// git would store another one than the bytes'; the rest are judged as the listing would.
fn fates(b: &saman::Blocking, f: Fates) -> Result<Vec<(Vec<u8>, Fate)>, StoreError> {
    let unknown: Vec<String> = f
        .files
        .iter()
        .filter(|(_, _, known)| !known)
        .map(|(p, ..)| p.clone())
        .collect();
    let present: HashSet<String> = f.git.present(b, &f.root, &unknown)?.into_iter().collect();
    let listed = |p: &String, known: bool| known || present.contains(p);
    let paths: Vec<String> = f
        .files
        .iter()
        .filter(|(p, _, known)| listed(p, *known))
        .map(|(p, ..)| p.clone())
        .collect();
    let converts: HashSet<String> = f.door.filtered(b, &f.root, &paths)?.into_iter().collect();
    let plain: Vec<(&str, &[u8])> = f
        .files
        .iter()
        .filter(|(p, _, known)| listed(p, *known) && !converts.contains(p))
        .map(|(p, bytes, _)| (p.as_str(), bytes.as_slice()))
        .collect();
    let mut judged = judge(b, &f.root, &*f.git, &f.config, &*f.allow, &plain)?.into_iter();
    drop(plain);
    let mut out = Vec::with_capacity(f.files.len());
    for (p, bytes, known) in f.files {
        let fate = if !listed(&p, known) {
            Fate::Unlisted
        } else if converts.contains(&p) {
            Fate::Converts
        } else {
            Fate::Judged(judged.next().flatten())
        };
        out.push((bytes, fate));
    }
    Ok(out)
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
    let root_fd = eitri::open_path_async(ctx.root, eitri::Kind::Dir)
        .await
        .map_err(|e| StoreError::Io(std::io::Error::other(format!("project root: {e}"))))?;
    let mut files: Vec<(&Save, Vec<u8>, eitri::Meta)> = Vec::new();
    let mut gone: Vec<&Save> = Vec::new();
    // the reads wait on the disk: one trip to the FS class for all of them, never on this worker
    let paths: Vec<String> = todo.iter().map(|s| s.path.clone()).collect();
    let reads = saman::blocking::FS
        .run("hrafn-save-read", move |b| {
            paths
                .iter()
                .map(|p| read_save(b, &root_fd, p))
                .collect::<Vec<_>>()
        })
        .await?;
    let was_unread: HashMap<String, Unread> = store.unread(View::Base).await?.into_iter().collect();
    // each save as the change it is, with the path it names
    let mut changes: Vec<(String, Change)> = Vec::new();
    for (s, read) in todo.into_iter().zip(reads) {
        let known = snap.get(&s.path).is_some() || was_unread.contains_key(&s.path);
        match read {
            Read::File(bytes, before) => files.push((s, bytes, before)),
            Read::Gone if known => gone.push(s),
            Read::Gone => {}
            // its row keeps the last text that was read, and the answers say so
            Read::Unread(why) if known => changes.push((
                s.path.clone(),
                Change::Unreads {
                    view: View::Base,
                    scope: Some(vec![s.path.clone()]),
                    found: vec![(s.path.clone(), why)],
                    at: ctx.now_ms,
                    mark: s.seq,
                },
            )),
            // whether a new file is one of the project is the listing's to say
            Read::Unread(_) | Read::Pass => out.to_pass.push(s.path.clone()),
        }
    }
    // git's answers and the judgement block: they run on the GIT class, with the doors, the rules and the bytes owned
    let (heads, bodies): (Vec<_>, Vec<_>) = files
        .into_iter()
        .map(|(s, bytes, meta)| {
            (
                (s, meta),
                (s.path.clone(), bytes, snap.get(&s.path).is_some()),
            )
        })
        .unzip();
    let f = Fates {
        git: ctx.git.clone(),
        door: ctx.door.clone(),
        root: ctx.root.to_path_buf(),
        config: ctx.config.clone(),
        allow: ctx.allow.clone(),
        files: bodies,
    };
    let fates = saman::blocking::GIT
        .run("hrafn-save-judge", move |b| fates(b, f))
        .await??;
    let mut plain: Vec<(&Save, Vec<u8>, eitri::Meta)> = Vec::new();
    let mut judged: Vec<Option<crate::files::Listed>> = Vec::new();
    for ((s, meta), (bytes, fate)) in heads.into_iter().zip(fates) {
        match fate {
            Fate::Unlisted => {}
            Fate::Converts => out.to_pass.push(s.path.clone()),
            Fate::Judged(l) => {
                plain.push((s, bytes, meta));
                judged.push(l);
            }
        }
    }
    let at_ns = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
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
            // the same bytes the row holds: nothing to write, but that they could be read
            if was_unread.contains_key(&s.path) {
                let read = crate::unread::readable(View::Base, &s.path, ctx.now_ms, s.seq);
                changes.push((s.path.clone(), read));
            } else {
                out.fast.push(s.path.clone());
            }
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
                at: ctx.now_ms,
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
    let read = saman::spawn_blocking("hrafn-restamp", move |b| {
        let root_fd = eitri::open_path(b, &root, eitri::Kind::Dir)?;
        let (mut stamps, mut dirty, mut differ) = (Vec::new(), Vec::new(), Vec::new());
        for (path, blob) in rows {
            let Ok((bytes, before, after)) =
                eitri::read_regular_meta(b, root_fd.fd.as_fd(), Path::new(&path), u64::MAX)
            else {
                continue;
            };
            let stat = (before == after)
                .then(|| trusted(Stat::of(&before), at))
                .flatten();
            if blob_id(&bytes) == blob {
                if let Some(stat) = stat {
                    stamps.push(Change::Stat {
                        path,
                        blob,
                        stat,
                        at,
                    });
                }
            } else {
                differ.push((path, blob, stat));
            }
        }
        // bytes whose own id is not the row's may still be the row's blob as git stores it (a conversion: `core.autocrlf`,
        // a filter): git's id of the working file says. Those are stamped like the others (the scan reads such a file
        // through the same door); only a file git also sees as another blob is an edit.
        #[cfg(feature = "host")]
        let ids: Vec<String> = if differ.is_empty() {
            Vec::new()
        } else {
            let paths: Vec<String> = differ.iter().map(|d| d.0.clone()).collect();
            crate::files::Git::blobs(&crate::files::GitCli, b, &root, &paths).unwrap_or_default()
        };
        #[cfg(not(feature = "host"))]
        let ids: Vec<String> = Vec::new();
        for (i, (path, blob, stat)) in differ.into_iter().enumerate() {
            match (ids.get(i), stat) {
                (Some(id), Some(stat)) if *id == blob => stamps.push(Change::Stat {
                    path,
                    blob,
                    stat,
                    at,
                }),
                (Some(id), None) if *id == blob => {}
                _ => dirty.push(path),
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

/// The paths that the rows name under the folder DIR: the base's, and with TREE that worktree's own too. A folder that
/// went away takes them with it, and no event names them ([`crate::WatchEvent::FolderGone`]).
pub async fn below(
    store: &CodeStore,
    tree: Option<TreeId>,
    dir: &str,
) -> Result<Vec<String>, StoreError> {
    // `0` is the character after `/`: the range holds DIR's own paths and no other's, and it is a range of the index
    let (from, to) = (format!("{dir}/"), format!("{dir}0"));
    let tree = tree.map_or(0, |t| t.0);
    Ok(store
        .handle()
        .read(move |c| {
            Ok(c.prepare(
                "select distinct path from file where tree in (0, ?1) and path > ?2 and path < ?3
                 order by path",
            )?
            .query_map(rusqlite::params![tree, from, to], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
        })
        .await?)
}

/// The highest save sequence the store holds (a row's, or a deleted path's): the owner's counter starts above it, so a
/// save after a restart is newer than the ones before it (a pass's guard and a row's refusal both compare against it).
pub async fn last_seq(store: &CodeStore) -> Result<u64, StoreError> {
    Ok(store
        .handle()
        .read(|c| {
            let n: i64 = c.query_row(
                "select max(coalesce((select max(seq) from file), 0), coalesce((select max(seq) from gone), 0))",
                [],
                |r| r.get(0),
            )?;
            Ok(u64::try_from(n).unwrap_or(0))
        })
        .await?)
}

/// A file over this many bytes is not read again to be stamped (its scans hash it).
const RESTAMP_MAX: u64 = 64 * MAX_FILE_BYTES;
