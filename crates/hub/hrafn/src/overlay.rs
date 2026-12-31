//! The overlay core (H16 overlay design §2, §5.3): a worktree's `file` rows are exactly the paths where its admitted
//! blob differs from the base's, `overlay(T) = { p ↦ adm_T(p) : adm_T(p) ≠ adm_base(p) }`, over content shared by
//! `(path, blob)` (see [`crate::tree`]).
//!
//! - **Candidates.** A seed or re-diff looks only at the paths that can differ: the symmetric difference of T's HEAD
//!   tree and the base's rows (by blob; no file read), T's stat-dirty and untracked paths through its git door, and
//!   T's current rows (so a path that went back to clean while HEAD stayed drops its row). Any other path is clean in
//!   T at a committed blob equal to the base row's, or absent from both. The symmetric difference covers both the
//!   committed difference from the base's commit and the base's working-tree drift from it (§5.3 steps 2 and 4), and
//!   also a path that was dirty and equal to the base at the last re-diff and is clean again at a committed blob that
//!   differs.
//! - **Admission per view.** A path is admitted in T by the one admission over the base's rules
//!   ([`crate::rules::Rules::admit`]: `Config`, the deny-list, nested repositories) and by T's own bytes (a regular
//!   file). It is parsed when it is a text file of at most 1 MiB that is no dot path, secret-looking name or file
//!   `.gitattributes` marks generated; any other is a row with its blob alone (`parsed = 0`), for the exact modes. A
//!   candidate that is stat-clean at a committed blob equal to the base's is decided with no read.
//! - **Links are never admitted**, in any view and through either door: a committed link (mode 120000) is refused
//!   from its mode, a link on disk by the read (which never follows one), both before any hash. So the CLI's
//!   `hash-object`, which hashes a link's target content, and gix, which hashes the target's name, are never asked
//!   for a link, and the two doors cannot disagree on one.
//! - **A file that is there and cannot be read** keeps the content that the tree had for it, and the tree's answers name it
//!   ([`crate::unread`]).
//! - **Fail safe.** A blob the door marks uncertain (a conversion attribute in a touched tree) always gets its row.
//! - **Writes** are one batch of the one writer (`snapshot.rs`) per seed, re-diff or re-check, so the view moves from
//!   one published snapshot to the next with nothing between; content is chunked only for pairs not stored yet. A seed
//!   marks the tree `seeding` first and `seeded` in the same batch as its rows, with `head`, `seeded_from` and `branch`;
//!   a seed cut short leaves it `seeding`, and the next seed starts over, keeping the rows (every one is a candidate
//!   again). Every step is idempotent: an equal blob writes nothing.
//!
//! Reading, hashing and chunking run in the caller's task, as tier 1's do; only the batch writes are store jobs.

use crate::door::{Blob, TreeGit};
use crate::exact::blob_id;
use crate::files::{Config, Probe, listed, listed_unparsed, probe, read_admitted};
use crate::index::{Built, META_BUILT_FROM, build_fitted, known_blobs, row_of};
use crate::rules::{Admit, Allow, RuleSet, Rules, builtin_rules};
use crate::snapshot::{Applied, Change, Content, content_ids};
use crate::store::{CodeStore, FileRow, StoreError};
use crate::tree::{SeedWhy, TreeId, TreeStage, View};
use crate::unread::Unread;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;

/// Times a file read for a hash is hashed and read again while it keeps changing under the hash.
const HASH_ROUNDS: usize = 3;

/// Times a diff is made again because the base moved a path it found equal.
pub const BASE_ROUNDS: usize = 8;

/// A committed link's mode.
const LINK: u32 = 0o120000;

/// One tree's overlay work: its store and id, its root and git door, and the base's rules (`config` and the hub's
/// deny-list check `allow`). The door and `allow` are owned: the git and file work runs on the `GIT` blocking class,
/// which takes them with copies of the rules.
pub struct Cx<'a> {
    pub store: &'a CodeStore,
    pub tree: TreeId,
    pub root: &'a Path,
    pub door: Arc<dyn TreeGit + Send + Sync>,
    pub config: &'a Config,
    /// The base's `.drgnx/search.toml` ([`crate::files::read_repo`]), read for this run.
    pub repo: &'a RuleSet,
    pub allow: Arc<Allow<'static>>,
}

/// What one seed, re-diff or re-check did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seed {
    pub candidates: u32,
    /// Candidates whose bytes were read.
    pub read: u32,
    /// Rows written (new or changed), tombstones among them.
    pub rows: u32,
    pub tombstones: u32,
    /// Rows deleted: the path equals the base again.
    pub dropped: u32,
    /// Pairs chunked (the others' content was stored already).
    pub chunked: u32,
}

/// Seed T against the base: mark it `seeding` (asked again, unless it is that already), write its rows, then mark it
/// `seeded`.
pub async fn seed(cx: &Cx<'_>) -> Result<Seed, StoreError> {
    let t = cx.tree;
    let stage = cx
        .store
        .trees()
        .await?
        .into_iter()
        .find(|r| r.id == t)
        .map(|r| r.stage);
    if stage == Some(TreeStage::Seeded) {
        cx.store.tree_seeding(t, SeedWhy::Again).await?;
    }
    match diff(cx, None).await? {
        Some(done) => Ok(done),
        None => {
            // the tree stays `seeding`, now with the reason: its answers say so until the next seed ends
            cx.store.tree_seeding(t, SeedWhy::BaseMoved).await?;
            Err(gave_up())
        }
    }
}

/// Re-diff T after a git event, a lost event or a restart: the seed's candidates, and the tree stays `seeded` meanwhile. A
/// tree never seeded is seeded.
pub async fn rediff(cx: &Cx<'_>) -> Result<Seed, StoreError> {
    let t = cx.tree;
    let seeded = cx
        .store
        .work()
        .read(move |c| {
            Ok(c.query_row(
                "select head is not null and state != 'seeding' from tree where id = ?1",
                [t.0],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .await?;
    if !seeded {
        return seed(cx).await;
    }
    diff(cx, None).await?.ok_or_else(gave_up)
}

/// Re-check PATHS of T (feed and watcher hints): each is read and compared with the base. The tree's stage is left as
/// it is.
pub async fn recheck(cx: &Cx<'_>, paths: &[String]) -> Result<Seed, StoreError> {
    diff(cx, Some(paths)).await?.ok_or_else(gave_up)
}

/// T's wanted row of one candidate.
enum Want {
    /// T equals the base there.
    None,
    Tombstone,
    Row {
        blob: String,
        bytes: Vec<u8>,
    },
    /// A row listed unparsed (no content).
    Unparsed {
        blob: String,
        size: u64,
    },
}

/// The seed or re-diff (ONLY none), or the re-check of ONLY. A base that moves a path the diff found equal, between its
/// read and its write, makes the diff run again against the base as it is (a version-checked refusal by the one writer,
/// [`Change::Equal`]; the writer has no bytes to put the old content back, so the diff decides again). The bound keeps a
/// base that never rests from holding the caller: none is the answer then, and the caller says so.
async fn diff(cx: &Cx<'_>, only: Option<&[String]>) -> Result<Option<Seed>, StoreError> {
    for _ in 0..BASE_ROUNDS {
        if let Some(done) = diff_once(cx, only).await? {
            return Ok(Some(done));
        }
    }
    Ok(None)
}

/// The error of a diff that gave up after [`BASE_ROUNDS`] rounds.
fn gave_up() -> StoreError {
    StoreError::Io(std::io::Error::other(format!(
        "the base kept moving under the diff, {BASE_ROUNDS} rounds"
    )))
}

/// One round of [`diff`]; none when the base moved under it.
async fn diff_once(cx: &Cx<'_>, only: Option<&[String]>) -> Result<Option<Seed>, StoreError> {
    let t = cx.tree.0;
    let (base, rows, built_from) = cx
        .store
        .work()
        .read(move |c| {
            let rows: HashMap<String, Option<String>> = c
                .prepare("select path, blob from file where tree = ?1")?
                .query_map([t], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok((known_blobs(c)?, rows, urdr::meta(c, META_BUILT_FROM)?))
        })
        .await?;
    let root_fd = eitri::open_path_async(cx.root, eitri::Kind::Dir)
        .await
        .map_err(|e| std::io::Error::other(format!("worktree root: {e}")))?;
    // git's answers and the reads block: they run on the GIT class, with the door, the rules and the rows owned
    let s = Settle {
        door: cx.door.clone(),
        root: cx.root.to_path_buf(),
        config: cx.config.clone(),
        repo: cx.repo.clone(),
        allow: cx.allow.clone(),
        root_fd,
        base,
        rows,
        only: only.map(<[String]>::to_vec),
    };
    let settled = saman::blocking::GIT
        .run("hrafn-overlay-diff", move |b| settle(b, s))
        .await??;
    write(cx, only, built_from, settled).await
}

/// What `diff`'s blocking part takes, owned: T's door, root and pinned root, the base's rules and the hub's deny-list
/// check, the base's blobs and T's current rows, and the paths to re-check (none: the seed's candidates).
struct Settle {
    door: Arc<dyn TreeGit + Send + Sync>,
    root: std::path::PathBuf,
    config: Config,
    repo: RuleSet,
    allow: Arc<Allow<'static>>,
    root_fd: eitri::Pinned,
    base: HashMap<String, String>,
    rows: HashMap<String, Option<String>>,
    only: Option<Vec<String>>,
}

/// What `diff`'s blocking part settled: T's HEAD and the status of its index file read before anything else of the tree
/// (the view stamp), the counts so far, each path whose row changes with its want (sorted), whether each new row's chunks
/// are embedded, and the base's blobs the wants were decided against.
struct Settled {
    head: crate::door::Head,
    index_stat: Option<String>,
    out: Seed,
    want: Vec<(String, Want)>,
    /// The candidates that are there and cannot be read: their rows stay as they are.
    unread: Vec<(String, Unread)>,
    facts: HashMap<String, bool>,
    base: HashMap<String, String>,
}

/// `diff`'s blocking part, on a blocking thread: the candidates, each one's T blob (decided from its committed entry,
/// or read and hashed), and the wants that change a row.
fn settle(b: &saman::Blocking, s: Settle) -> Result<Settled, StoreError> {
    let Settle {
        door,
        root,
        config,
        repo,
        allow,
        root_fd,
        base,
        rows,
        only,
    } = s;
    let git = door.as_git();
    let rules = Rules::new(
        &builtin_rules(),
        &repo,
        &config.user,
        &git.nested(b, &root)?,
    );
    // the stamp is read before anything of the tree is: a change made while the diff runs moves it, and the next query
    // checks the tree again
    let stamp = crate::stamp::of_root(b, &root);
    let head = door.head(b, &root)?;

    // the candidates, and the committed entries of those that are stat-clean
    let mut clean: HashMap<String, (u32, String)> = HashMap::new();
    let candidates: BTreeSet<String> = match only {
        Some(paths) => paths.iter().cloned().collect(),
        None => {
            let status = door.stat_status(b, &root)?;
            let mut c: BTreeSet<String> = rows.keys().cloned().collect();
            c.extend(status.dirty.iter().cloned());
            c.extend(status.untracked.iter().cloned());
            let unclean: HashSet<&String> = status.dirty.iter().chain(&status.untracked).collect();
            let committed = match &head.id {
                Some(h) => door.ls_tree(b, &root, h)?,
                None => vec![],
            };
            let mut in_head = HashSet::new();
            for e in committed {
                in_head.insert(e.path.clone());
                if base.get(&e.path) != Some(&e.blob) {
                    c.insert(e.path.clone());
                }
                if !unclean.contains(&e.path) {
                    clean.insert(e.path, (e.mode, e.blob));
                }
            }
            c.extend(base.keys().filter(|p| !in_head.contains(*p)).cloned());
            c
        }
    };

    // each candidate's T blob: decided from its committed entry, or read and hashed
    let mut out = Seed {
        candidates: candidates.len() as u32,
        ..Seed::default()
    };
    let mut want: Vec<(String, Want)> = Vec::new();
    let mut to_hash: Vec<(String, Vec<u8>)> = Vec::new();
    // what the one admission lets in; what `.gitattributes` marks generated or vendored is listed unparsed
    let admit: HashMap<&String, Admit> = candidates
        .iter()
        .filter(|_| !config.off)
        .filter_map(|p| match rules.admit(b, p, &*allow) {
            Admit::Out => None,
            a => Some((p, a)),
        })
        .collect();
    let names: Vec<String> = admit
        .iter()
        .filter(|(_, a)| **a != Admit::Unparsed)
        .map(|(p, _)| (*p).clone())
        .collect();
    let attr: HashSet<String> = git.generated(b, &root, &names)?.into_iter().collect();
    // per admitted path: whether its chunks are embedded when it is parsed (none: listed unparsed)
    let parses: HashMap<String, Option<bool>> = admit
        .iter()
        .map(|(p, a)| {
            let parse = match a {
                Admit::Parse { embed } if !attr.contains(*p) => Some(*embed),
                _ => None,
            };
            ((*p).clone(), parse)
        })
        .collect();
    drop(admit);
    let mut embeds: HashMap<String, bool> = HashMap::new();
    // the readable files listed unparsed: hashed by the door, never read for content
    let mut unparsed: Vec<String> = Vec::new();
    let mut unread: Vec<(String, Unread)> = Vec::new();
    // a file that was there a moment ago and gave no blob: gone, or not to be read any more
    let lost = |p: String, want: &mut Vec<(String, Want)>, unread: &mut Vec<(String, Unread)>| {
        match probe(b, &root_fd, &p) {
            Probe::Unread(why) => unread.push((p, why)),
            _ => {
                let row = absent(base.get(&p));
                want.push((p, row));
            }
        }
    };
    for p in candidates {
        let in_base = base.get(&p);
        let Some(parse) = parses.get(&p).copied() else {
            want.push((p.clone(), absent(in_base)));
            continue;
        };
        if let Some((mode, blob)) = clean.get(&p) {
            if *mode == LINK {
                want.push((p.clone(), absent(in_base)));
                continue;
            }
            if in_base == Some(blob) {
                want.push((p, Want::None));
                continue;
            }
            if rows.get(&p) == Some(&Some(blob.clone())) {
                // its row names its committed blob already
                continue;
            }
        }
        out.read += 1;
        match (parse, probe(b, &root_fd, &p)) {
            (_, Probe::Gone | Probe::Secret) => want.push((p.clone(), absent(in_base))),
            // the tree keeps what it had there, and says that this may be old
            (_, Probe::Unread(why)) => unread.push((p, why)),
            (Some(embed), Probe::Text(bytes)) => {
                embeds.insert(p.clone(), embed);
                to_hash.push((p, bytes));
            }
            _ => unparsed.push(p),
        }
    }
    for (p, blob) in door_blobs(b, &*door, &root, &root_fd, unparsed)? {
        let Some(blob) = blob else {
            lost(p, &mut want, &mut unread);
            continue;
        };
        if base.get(&p) == Some(&blob.id) && !blob.uncertain {
            want.push((p, Want::None));
        } else {
            let size =
                eitri::stat_beneath(b, root_fd.fd.as_fd(), Path::new(&p)).map_or(0, |m| m.size);
            want.push((
                p,
                Want::Unparsed {
                    blob: blob.id,
                    size,
                },
            ));
        }
    }
    // a file git does not convert has the blob of the bytes read, hashed here: it names exactly the bytes chunked, and no
    // later change or removal of the file can fail it
    let texts: Vec<String> = to_hash.iter().map(|h| h.0.clone()).collect();
    let converting: HashSet<String> = if texts.is_empty() {
        HashSet::new()
    } else {
        door.filtered(b, &root, &texts)?.into_iter().collect()
    };
    let mut hashed: Vec<(String, Vec<u8>, Blob)> = Vec::new();
    let (converted, plain): (Vec<_>, Vec<_>) = to_hash
        .into_iter()
        .partition(|(p, _)| converting.contains(p));
    for (p, bytes) in plain {
        let id = blob_id(&bytes);
        hashed.push((
            p,
            bytes,
            Blob {
                id,
                uncertain: false,
            },
        ));
    }
    // a converted file is hashed by the door as it is when it runs: a hash is kept only when the file still holds the
    // bytes read, so a row never names a blob over chunks of other bytes; a file that keeps moving is left to the hint
    // its write sends
    let mut to_hash = converted;
    for _ in 0..HASH_ROUNDS {
        if to_hash.is_empty() {
            break;
        }
        let paths: Vec<String> = to_hash.iter().map(|h| h.0.clone()).collect();
        let blobs = door_blobs(b, &*door, &root, &root_fd, paths)?;
        let mut again = Vec::new();
        for ((p, bytes), (_, blob)) in to_hash.into_iter().zip(blobs) {
            let Some(blob) = blob else {
                lost(p, &mut want, &mut unread);
                continue;
            };
            match read_admitted(b, &root_fd, &p) {
                Some(now) if now == bytes => hashed.push((p, bytes, blob)),
                Some(now) => again.push((p, now)),
                None => lost(p, &mut want, &mut unread),
            }
        }
        to_hash = again;
    }
    let mut facts: HashMap<String, bool> = HashMap::new();
    for (p, bytes, blob) in hashed {
        if base.get(&p) == Some(&blob.id) && !blob.uncertain {
            want.push((p, Want::None));
        } else {
            facts.insert(p.clone(), embeds[&p]);
            want.push((
                p,
                Want::Row {
                    blob: blob.id,
                    bytes,
                },
            ));
        }
    }
    // only what changes is written
    want.retain(|(p, w)| {
        let now = rows.get(p);
        match w {
            Want::None => now.is_some(),
            Want::Tombstone => now != Some(&None),
            Want::Row { blob, .. } | Want::Unparsed { blob, .. } => {
                now != Some(&Some(blob.clone()))
            }
        }
    });
    want.sort_by(|x, y| x.0.cmp(&y.0));
    Ok(Settled {
        head,
        index_stat: stamp.index,
        out,
        want,
        unread,
        facts,
        base,
    })
}

/// `diff`'s writes: the settled WANT as one batch of the one writer, with the files that cannot be read, and (ONLY none: a
/// seed or a re-diff) the tree's seed mark (HEAD, the view stamp's INDEX_STAT and the base's BUILT_FROM), its content
/// chunked for the pairs not stored yet. A row dropped as equal to the base is dropped only while the base still holds the
/// blob of BASE; none is the answer when it moved.
async fn write(
    cx: &Cx<'_>,
    only: Option<&[String]>,
    built_from: Option<String>,
    settled: Settled,
) -> Result<Option<Seed>, StoreError> {
    let Settled {
        head,
        index_stat,
        mut out,
        want,
        unread,
        facts,
        base,
    } = settled;
    // the diff is listed and chunked by one set
    let set = cx.store.parsers().current();
    // the whole diff is one batch of the one writer, published at once with the tree's `seeded` (a seed or re-diff)
    let keys: Vec<(String, String)> = want
        .iter()
        .filter_map(|(p, w)| match w {
            Want::Row { blob, bytes } => {
                let l = listed(set.kinds(), p.clone(), blob.clone(), bytes, facts[p]);
                Some((p.clone(), row_of(&l).parse_key()?))
            }
            _ => None,
        })
        .collect();
    let stored: HashSet<String> = cx
        .store
        .work()
        .read(move |c| {
            let mut s = HashSet::new();
            for (p, k) in keys {
                if !content_ids(c, &k)?.is_empty() {
                    s.insert(p);
                }
            }
            Ok(s)
        })
        .await?;
    let view = View::Tree(cx.tree);
    let counter = cx.store.token_count();
    let mut writes: Vec<Write> = Vec::with_capacity(want.len());
    for (p, w) in want {
        writes.push(match w {
            Want::None => {
                out.dropped += 1;
                let blob = base.get(&p).cloned();
                Write::Drop(p, blob)
            }
            Want::Tombstone => {
                out.rows += 1;
                out.tombstones += 1;
                Write::Row(FileRow::tombstone(&p), None)
            }
            Want::Unparsed { blob, size } => {
                out.rows += 1;
                Write::Row(row_of(&listed_unparsed(set.kinds(), p, blob, size)), None)
            }
            Want::Row { blob, bytes } => {
                out.rows += 1;
                let l = listed(set.kinds(), p.clone(), blob, &bytes, facts[&p]);
                if stored.contains(&p) {
                    Write::Row(row_of(&l), Some(bytes))
                } else {
                    out.chunked += 1;
                    Write::Built(build_fitted(&set, &l, &bytes, counter.as_deref()).await?)
                }
            }
        });
    }
    // a tree's jobs run one after another, so no later read of these files can be written yet: no guard
    let unreads = Change::Unreads {
        view,
        scope: only.map(<[String]>::to_vec),
        found: unread,
        at: crate::index::now_secs().saturating_mul(1000),
        mark: u64::MAX,
    };
    let seeded = only.is_none().then(|| Change::TreeSeeded {
        tree: cx.tree,
        head: head.id.clone(),
        branch: head.symref.clone(),
        seeded_from: built_from,
        index_stat,
    });
    // a stored pair swept since it was looked up refuses the batch: it is chunked from the bytes kept for it, and the
    // batch is applied again (each round chunks more, so this ends)
    loop {
        let mut changes: Vec<Change> = writes
            .iter()
            .map(|w| match w {
                Write::Drop(p, blob) => Change::Equal {
                    tree: cx.tree,
                    path: p.clone(),
                    blob: blob.clone(),
                },
                Write::Built(b) => Change::Put {
                    view,
                    row: b.row.clone(),
                    content: Some(Content {
                        chunks: b.chunks.clone(),
                        symbols: b.symbols.clone(),
                        refs: b.refs.clone(),
                        grams: b.grams.clone(),
                    }),
                    force: false,
                    edit_at: None,
                },
                Write::Row(row, _) => Change::Put {
                    view,
                    row: row.clone(),
                    content: None,
                    force: false,
                    edit_at: None,
                },
            })
            .collect();
        changes.push(unreads.clone());
        changes.extend(seeded.clone());
        let missed = match cx.store.apply(changes).await? {
            Applied::Published { .. } => break,
            Applied::NeedsContent(missed) => missed,
        };
        let missed: HashSet<String> = missed.into_iter().collect();
        // the base moved a path this diff found equal: what the diff decided is old, so it is made again
        if writes
            .iter()
            .any(|w| matches!(w, Write::Drop(p, _) if missed.contains(p)))
        {
            return Ok(None);
        }
        for w in &mut writes {
            if let Write::Row(row, bytes) = w
                && missed.contains(&row.path)
            {
                out.chunked += 1;
                let bytes = bytes.take().unwrap_or_default();
                let l = listed(
                    set.kinds(),
                    row.path.clone(),
                    row.blob.clone().unwrap_or_default(),
                    &bytes,
                    !row.generated,
                );
                *w = Write::Built(build_fitted(&set, &l, &bytes, counter.as_deref()).await?);
            }
        }
    }
    Ok(Some(out))
}

/// The door's blob of each of PATHS, in order. A path that is gone when the door asks (an editor's temporary name
/// renamed after the read) has none: it is a gone path, not a failed batch. A batch the door refuses is asked again one
/// path at a time; a failure of a path that still exists is the door's.
fn door_blobs(
    b: &saman::Blocking,
    door: &dyn TreeGit,
    root: &Path,
    root_fd: &eitri::Pinned,
    paths: Vec<String>,
) -> Result<Vec<(String, Option<Blob>)>, StoreError> {
    if paths.is_empty() {
        return Ok(vec![]);
    }
    if let Ok(blobs) = door.blobs(b, root, &paths) {
        return Ok(paths.into_iter().zip(blobs.into_iter().map(Some)).collect());
    }
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        match door.blobs(b, root, std::slice::from_ref(&p)) {
            Ok(mut b) => out.push((p, b.pop())),
            Err(e) => {
                if eitri::stat_beneath(b, root_fd.fd.as_fd(), Path::new(&p)).is_ok() {
                    return Err(e.into());
                }
                out.push((p, None));
            }
        }
    }
    Ok(out)
}

/// One write of a diff.
enum Write {
    /// The row goes: the tree equals the base there, which held the blob (none: no row) when the diff read it.
    Drop(String, Option<String>),
    /// A row whose content is stored (or a tombstone, with no bytes); the bytes, in case it was swept meanwhile.
    Row(FileRow, Option<Vec<u8>>),
    Built(Built),
}

/// T's want where it has no admitted content: a tombstone over a base row, else nothing.
fn absent(in_base: Option<&String>) -> Want {
    if in_base.is_some() {
        Want::Tombstone
    } else {
        Want::None
    }
}
