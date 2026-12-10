//! Conflict prediction (`docs/develop/coordination.md`, "Predicted conflicts"): when an edit step closes on a file in
//! one agent's worktree and another live worktree of the same repository has that file changed too, the hub merges the
//! two texts from their merge base the way git will (`spor::coarse::line_conflicts`: the line merge, counted as `git
//! merge-file` counts) and the clash rules card a pair that will conflict, once per pair.
//!
//! The texts are the files on disk, so uncommitted work counts.  The merge base is read in the main checkout of the
//! repository (the hub's trusted one), never in an agent's tree; a worktree's file is read beneath its folder without
//! following links.  At most one check per (editing session, other session, path) per [`EVERY`] of the hub's clock.
//!
//! [`check`], [`Gate`] and [`Predictions`] are pure; [`Live`] is the hub's shell: it runs the checks as hub jobs and
//! hands the predictions to the pure `clash::scan` (a plan run's through its own clash pass, sessions outside a run
//! through a small [`RunState`] of the two).

use crate::host::Host;
use crate::runner::clash::{self, DiffIndex, RunSession, RunState};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

/// A predicted conflict is looked for at most once per (A, B, path) per this many seconds of the hub's clock.
pub const EVERY: f64 = 30.0;

/// The most (A, B, path) keys and predictions remembered (each table is emptied when full).
const KEPT_MAX: usize = 4096;

/// The largest file a check reads.
const FILE_MAX: u64 = 8 << 20;

/// How many conflicting hunks merging A_TEXT and B_TEXT from MERGE_BASE_TEXT has (0: a clean merge).
pub fn check(merge_base_text: &str, a_text: &str, b_text: &str) -> villa::Result<usize> {
    Ok(spor::coarse::line_conflicts(
        merge_base_text,
        a_text,
        b_text,
    ))
}

/// What a check found: session A's change to PATH (relative to the worktrees) against session B's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prediction {
    pub a: String,
    pub b: String,
    pub path: String,
    /// Conflicting hunks; 0: the two merge cleanly.
    pub conflicts: usize,
}

impl Prediction {
    /// The two sessions, in order.
    pub fn pair(&self) -> (&str, &str) {
        if self.a <= self.b {
            (&self.a, &self.b)
        } else {
            (&self.b, &self.a)
        }
    }
}

/// At most one check per (A, B, path) per [`EVERY`].
#[derive(Debug, Default)]
pub struct Gate {
    last: BTreeMap<(String, String, String), f64>,
}

impl Gate {
    /// Whether A's change to PATH is checked against B's now (hub time NOW, seconds); when it is, the time is kept.
    pub fn due(&mut self, a: &str, b: &str, path: &str, now: f64) -> bool {
        let key = (a.to_owned(), b.to_owned(), path.to_owned());
        if self.last.get(&key).is_some_and(|t| now - t < EVERY) {
            return false;
        }
        if self.last.len() >= KEPT_MAX {
            self.last.retain(|_, t| now - *t < EVERY);
        }
        self.last.insert(key, now);
        true
    }
}

/// The latest prediction of each (pair, path).
#[derive(Debug, Default)]
pub struct Predictions {
    by: BTreeMap<(String, String, String), Prediction>,
}

impl Predictions {
    pub fn put(&mut self, p: Prediction) {
        if self.by.len() >= KEPT_MAX {
            self.by.clear();
        }
        let (lo, hi) = p.pair();
        self.by
            .insert((lo.to_owned(), hi.to_owned(), p.path.clone()), p);
    }

    /// The predictions SESSION is in.
    pub fn involving(&self, session: &str) -> Vec<Prediction> {
        self.by
            .values()
            .filter(|p| p.a == session || p.b == session)
            .cloned()
            .collect()
    }

    /// The predictions between two of SESSIONS.
    pub fn among(&self, sessions: &BTreeSet<&str>) -> Vec<Prediction> {
        self.by
            .values()
            .filter(|p| sessions.contains(p.a.as_str()) && sessions.contains(p.b.as_str()))
            .cloned()
            .collect()
    }
}

/// What the clash rules see of two sessions outside a run: both live, running, PREDICTIONS between them, the keys
/// already carded.
pub fn outside_run(
    a: (&str, Option<&str>),
    b: (&str, Option<&str>),
    predictions: Vec<Prediction>,
    carded: &BTreeSet<String>,
) -> RunState {
    let s = |(id, task): (&str, Option<&str>)| RunSession {
        id: id.to_owned(),
        task: task.map(str::to_owned),
        exited: false,
        held: 0,
        held_by_user: false,
    };
    RunState {
        status: "running".into(),
        sessions: vec![s(a), s(b)],
        carded: carded.clone(),
        predictions,
        ..Default::default()
    }
}

// ---- the texts ----

/// Git's answer in MAIN (the trusted main checkout), none when it fails.
fn git(b: &saman::Blocking, main: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = crate::proc::Command::new("git")
        .args(args)
        .current_dir(main)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output(b)
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// REL in worktree TREE, read beneath it without following links: "" when it is not there, none when it can't be
/// read (not a regular file, too large, not UTF-8).
fn tree_text(b: &saman::Blocking, tree: &Path, rel: &str) -> Option<String> {
    use rustix::fs::{Mode, OFlags};
    use std::os::fd::AsFd;
    let dir = rustix::fs::open(
        tree,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    match eitri::read_regular(b, dir.as_fd(), Path::new(rel), FILE_MAX) {
        Ok(bytes) => String::from_utf8(bytes).ok(),
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(String::new())
        }
        Err(_) => None,
    }
}

/// The three texts of REL: (merge base, A's, B's), for worktrees A and B cut from commits BASE_A and BASE_B of the
/// repository whose main checkout is MAIN.  None when B has not changed REL, A has not, or a text can't be read.
/// Blocking.
pub fn texts(
    b2: &saman::Blocking,
    main: &Path,
    (a, base_a): (&Path, &str),
    (b, base_b): (&Path, &str),
    rel: &str,
) -> Option<(String, String, String)> {
    let mb = git(b2, main, &["merge-base", base_a, base_b])?;
    let mb = String::from_utf8(mb).ok()?.trim().to_owned();
    let base = match git(b2, main, &["show", &format!("{mb}:{rel}")]) {
        Some(bytes) => String::from_utf8(bytes).ok()?,
        None => String::new(),
    };
    let (at, bt) = (tree_text(b2, a, rel)?, tree_text(b2, b, rel)?);
    (at != base && bt != base).then_some((base, at, bt))
}

// ---- the hub's shell ----

/// Each of TREES' base commits, by its path: the one the hub recorded at its session's start (`work.db`), else the
/// tree's head commit.  The row is written after the session starts, unordered with the
/// agent's first edit, so a check never waits on it.
pub async fn bases(front: &dyn Host, trees: Vec<PathBuf>) -> BTreeMap<String, String> {
    let keys: Vec<String> = trees
        .iter()
        .map(|t| t.to_string_lossy().into_owned())
        .collect();
    let mut out = front
        .writer()
        .db
        .read(move |c| {
            let mut out = BTreeMap::new();
            for t in keys {
                if let Some(b) = norn::read::work::base(c, &t)?.and_then(|b| b.base_commit) {
                    out.insert(t, b);
                }
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();
    let missing: Vec<PathBuf> = trees
        .into_iter()
        .filter(|t| !out.contains_key(t.to_string_lossy().as_ref()))
        .collect();
    let (Some(dirs), false) = (front.dirs().get(), missing.is_empty()) else {
        return out;
    };
    let found = front
        .history()
        .base_commits(dirs.hub.clone(), missing)
        .await;
    out.extend(found);
    out
}

#[derive(Default)]
struct Inner {
    gate: Gate,
    predictions: Predictions,
    /// Keys of the clashes carded for sessions outside a run (a run keeps its own in its job's data).
    carded: BTreeSet<String>,
}

/// The hub's predictor: the checks it runs and what they found.
pub struct Live {
    front: OnceLock<Weak<dyn Host>>,
    inner: Mutex<Inner>,
    /// One check job at a time, in the order the edits closed: the first clash a pair gets names the first file
    /// edited, whatever batch each edit's step was written in. [`Live::start`] starts it; before that no check runs.
    turn: saman::ordered::Ordered,
    /// The edits whose checks have not ended: what the test barrier waits for (the checks run on the owner's task, which
    /// the virtual clock does not track).
    inflight: Arc<std::sync::atomic::AtomicUsize>,
}

impl Default for Live {
    fn default() -> Live {
        Live {
            front: OnceLock::new(),
            inner: Mutex::default(),
            turn: saman::ordered::Ordered::new("predict-checks"),
            inflight: Arc::default(),
        }
    }
}

/// One edit's checks in flight: counted from the edit to the end of its job.
struct InFlight(Arc<std::sync::atomic::AtomicUsize>);

impl InFlight {
    fn begin(n: &Arc<std::sync::atomic::AtomicUsize>) -> InFlight {
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        InFlight(n.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// One check to run: the other session, its worktree, its job and task.
struct Other {
    id: String,
    tree: PathBuf,
    job: Option<String>,
    task: Option<String>,
}

impl Live {
    /// From now on the predictor runs its checks in FRONT.
    pub fn bind(&self, front: &Arc<dyn Host>) {
        annall::done(self.front.set(Arc::downgrade(front)), "predict");
    }

    /// The predictions SESSION is in (an escalation's huddle).
    pub fn involving(&self, session: &str) -> Vec<Prediction> {
        lock(&self.inner).predictions.involving(session)
    }

    /// The predictions between two of SESSIONS (a plan run's clash pass).
    pub fn among(&self, sessions: &BTreeSet<&str>) -> Vec<Prediction> {
        lock(&self.inner).predictions.among(sessions)
    }

    /// Session SID's edit steps closed on FILES (absolute, in the steps' order): check each against every other live
    /// worktree of the same repository that has the file changed, as one hub job that checks them in that order, after
    /// the jobs of earlier edits (the first clash a pair gets names the first file).
    pub fn edited(self: &Arc<Self>, sid: &str, files: Vec<PathBuf>) {
        let Some(front) = self.front.get().and_then(Weak::upgrade) else {
            return;
        };
        if files.is_empty() {
            return;
        }
        let (me, sid) = (self.clone(), sid.to_owned());
        #[cfg(feature = "test-hooks")]
        {
            let n = self.inflight.clone();
            eykt::clock::outside("predict:checks", move || {
                n.load(std::sync::atomic::Ordering::SeqCst)
            });
        }
        let counted = InFlight::begin(&self.inflight);
        crate::clock::spawn("predict:edited", async move {
            let _counted = counted;
            let job = me.clone();
            let ran = me
                .turn
                .run(async move {
                    for file in files {
                        job.run(&front, &sid, &file).await;
                    }
                })
                .await;
            if let Err(e) = ran {
                tracing::debug!("the conflict checks of an edit did not run: {e}");
            }
        });
    }

    /// The owner of the check jobs started in TREE, on the runtime the caller runs in, before the first edit.
    pub fn start(&self, tree: &saman::tree::Tree) {
        self.turn.start(tree);
    }

    async fn run(&self, front: &Arc<dyn Host>, sid: &str, file: &Path) {
        use runstav::methods::agents::SessionStatus;
        // a check that ends without comparing two trees says why in the log: a rare missing card names its cause
        let skip =
            |why: &str| tracing::debug!(sid, file = %file.display(), why, "no conflict check");
        let Some(tree) = front.agents().worktree(sid) else {
            return skip("the session has no worktree");
        };
        let snaps = front.agents().snapshots();
        let Some(mine) = snaps.iter().find(|s| s.id == sid) else {
            return skip("the session has no snapshot");
        };
        let (job, task) = (mine.job.clone(), mine.task.clone());
        let others: Vec<Other> = snaps
            .iter()
            .filter(|s| s.id != sid && s.status != Some(SessionStatus::Exited))
            .filter_map(|s| {
                Some(Other {
                    id: s.id.clone(),
                    tree: front.agents().worktree(&s.id)?,
                    job: s.job.clone(),
                    task: s.task.clone(),
                })
            })
            .filter(|o| o.tree != tree)
            .collect();
        if others.is_empty() {
            return skip("no other live session in another worktree");
        }
        let (file, tree2) = (file.to_owned(), tree.clone());
        // the checkout's top, the main checkout and the path in it, from the `.git` entries
        let Ok(Some((top, main, rel))) = crate::clock::blocking(move |b| {
            let top = crate::checkout::checkout_top(b, &file)?;
            let main = crate::checkout::main_checkout(b, &file)?;
            let real = std::fs::canonicalize(&tree2).ok()?;
            let rel = file
                .strip_prefix(&real)
                .or_else(|_| file.strip_prefix(&tree2))
                .ok()?
                .to_string_lossy()
                .into_owned();
            Some((top, main, rel))
        })
        .await
        else {
            return skip("the file is in no checkout of its worktree");
        };
        // the repository is the project norn's table says (read only: a place it does not know is none); the others
        // are those of its checkouts that are in it
        let door = norn::project::Door::new(front.writer().db.clone());
        let Ok(Some(repo)) = door.known(&top).await else {
            return skip("its checkout is in no project the hub knows");
        };
        let mut same: Vec<Other> = Vec::new();
        for o in others {
            let dot_git = o.tree.join(".git");
            let found = crate::clock::blocking(move |b| crate::checkout::checkout_top(b, &dot_git))
                .await
                .ok()
                .flatten();
            let Some(their_top) = found else {
                tracing::debug!(
                    sid,
                    other = o.id,
                    "no conflict check: the other worktree is in no checkout"
                );
                continue;
            };
            let theirs = door.known(&their_top).await;
            if theirs
                .as_ref()
                .is_ok_and(|p| p.as_ref().is_some_and(|p| p.id == repo.id))
            {
                same.push(o);
            } else {
                tracing::debug!(sid, other = o.id, top = %their_top.display(), known = ?theirs.map(|p| p.map(|p| p.id)),
                    "no conflict check: the other worktree is not of this project");
            }
        }
        let others = same;
        let now = crate::clock::wall_secs();
        let others: Vec<Other> = {
            let mut g = lock(&self.inner);
            others
                .into_iter()
                .filter(|o| g.gate.due(sid, &o.id, &rel, now))
                .collect()
        };
        if others.is_empty() {
            return skip("no other worktree of the project is due (checked within EVERY)");
        }
        // each tree's base commit, as the hub recorded it
        let trees: Vec<PathBuf> = std::iter::once(&tree)
            .chain(others.iter().map(|o| &o.tree))
            .cloned()
            .collect();
        let bases = bases(front, trees).await;
        let Some(my_base) = bases.get(tree.to_string_lossy().as_ref()).cloned() else {
            return skip("its worktree has no base commit");
        };
        for o in others {
            let Some(their_base) = bases.get(o.tree.to_string_lossy().as_ref()).cloned() else {
                tracing::debug!(
                    sid,
                    other = o.id,
                    "no conflict check: the other worktree has no base commit"
                );
                continue;
            };
            let (main, mine, theirs, rel2, my_base) = (
                main.clone(),
                tree.clone(),
                o.tree.clone(),
                rel.clone(),
                my_base.clone(),
            );
            let n = crate::clock::blocking(move |b| {
                let (base, at, bt) =
                    texts(b, &main, (&mine, &my_base), (&theirs, &their_base), &rel2)?;
                check(&base, &at, &bt).ok()
            })
            .await
            .ok()
            .flatten();
            let Some(conflicts) = n else {
                tracing::debug!(
                    sid,
                    other = o.id,
                    rel,
                    "no conflict check: a text is unchanged or cannot be read"
                );
                continue;
            };
            tracing::debug!(sid, other = o.id, rel, conflicts, "conflict check done");
            let p = Prediction {
                a: sid.to_owned(),
                b: o.id.clone(),
                path: rel.clone(),
                conflicts,
            };
            lock(&self.inner).predictions.put(p.clone());
            match (&job, &o.job) {
                // both in one plan run: the run's own clash pass cards it, keyed in the job's data
                (Some(j), Some(k)) if j == k => {
                    annall::done(
                        crate::runner::tick::clashes(front, j).await,
                        "crate::runner::tick::clashes",
                    );
                }
                _ => {
                    self.outside(front, (sid, task.as_deref()), (&o.id, o.task.as_deref()), p)
                        .await;
                }
            }
        }
    }

    /// The clash rules over two sessions outside a run (or in two runs): each new clash a card of its own, with no job.
    async fn outside(
        &self,
        front: &Arc<dyn Host>,
        a: (&str, Option<&str>),
        b: (&str, Option<&str>),
        p: Prediction,
    ) {
        let found = {
            let mut g = lock(&self.inner);
            let set: BTreeSet<&str> = [p.a.as_str(), p.b.as_str()].into();
            let run = outside_run(a, b, g.predictions.among(&set), &g.carded);
            let found = clash::scan(&run, &[], &DiffIndex::new());
            g.carded.extend(found.iter().map(|c| c.key.clone()));
            found
        };
        tracing::debug!(
            a = a.0,
            b = b.0,
            clashes = found.len(),
            "clash rules applied"
        );
        for c in &found {
            annall::done(card(front, c).await, "card");
        }
        front.huddles().clashed(front, None, &found);
    }
}

/// Clash C as a card with no job (a predicted conflict between sessions outside a run), announced as `card`.
async fn card(front: &dyn Host, c: &clash::Clash) -> Result<i64, crate::runner::Error> {
    use norn::write::cards::{NewCard, card_create};
    use serde_json::json;
    let new = NewCard {
        job: None,
        task: c.task.clone(),
        kind: Some("clash".into()),
        title: Some(c.title.clone()),
        data: Some(json!({
            "key": c.key, "rule": c.rule, "subject": c.subject, "sides": c.sides, "files": c.files,
            "lines": c.lines, "size": c.size, "blocks_review": c.blocks_review,
        })),
    };
    let id = front
        .writer()
        .write(&crate::runner::service(), "coord/card-create", move |tx| {
            card_create(tx, new, crate::clock::wall_secs())
        })
        .await
        .map_err(|e| crate::runner::invalid(e.to_string()))?;
    front.broadcast(
        "card",
        json!({"id": id, "job": null, "task": c.task, "kind": "clash", "title": c.title}),
    );
    Ok(id)
}
