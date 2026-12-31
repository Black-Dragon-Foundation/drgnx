//! `HubGit`, the hub's [`super::RunGit`] (Task 17): worktree and snapshot modes, the merge gate (changed set from
//! `git diff --raw` in the trusted repository, `.github/`, `Makefile*`, `build.rs`, job scripts ask; the lock's
//! protected paths are refused), trial merges in a scratch worktree; git for run folders only inside a sandbox
//! (SB-FR17-1), with the touched-folder ledger (`op` rows in `runtime.db`).
//!
//! The gate never runs git in a task folder (SB-T21-1, SB-T13-1): in snapshot mode the task's bundle is imported
//! into the trusted repository (verified, fsck'd, ref written compare-and-swap) and everything is read there.
//! Every git call has a deadline and none runs on the runner's tick.

use super::clash::FileDiff;
use super::{GitError, GitFuture, RunGit, TaskTree, TreeMode, TrialResult};
use crate::matrix_gate::Gate;
use crate::proc::Command;
use las::PROTECTED_RO;
use runstav::methods::matrix::Facts;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// What the gate asks of the runner: the user's acceptance marks and the `code.ci-config` question.
pub trait GatePolicy: Send + Sync {
    /// The paths of TREE's task the user accepted, each with the diff hash it was accepted against
    /// (see [`HubGit::diff_hashes`]).
    fn accepted<'a>(&'a self, tree: &'a TaskTree) -> GitFuture<'a, BTreeMap<String, String>>;
    /// The matrix's answer for a change to CI or build files (Ask under Balanced: one card from FACTS).
    fn ci_config<'a>(&'a self, tree: &'a TaskTree, facts: Facts) -> GitFuture<'a, Gate>;
}

/// One changed path and the hash of its diff (mode, blob ids and status of the raw record).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub hash: String,
}

/// What the gate looked at: the branch tip in the trusted repository and what changed since the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    pub tip: String,
    pub changed: Vec<Change>,
    /// SHA-256 over every path and its hash.
    pub diff_hash: String,
}

/// The result of merging a checked tip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    Conflict(Vec<PathBuf>),
}

#[derive(Clone)]
struct Checked {
    tip: String,
    cleared: bool,
}

/// One git process with its deadline and environment: the login shell's variables, then `env`, then EXTRA.
async fn run_git(
    deadline: Duration,
    shell: &crate::shell_env::ShellEnv,
    env: &[(String, String)],
    dir: Option<&Path>,
    args: &[&str],
    extra: &[(&str, &str)],
) -> Result<String, GitError> {
    let what = format!("git {}", args.join(" "));
    let mut c = Command::new("git");
    c.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .deadline(deadline);
    for (k, v) in shell.overlay() {
        c.env(k, v);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    for (k, v) in extra {
        c.env(k, v);
    }
    if let Some(d) = dir {
        c.current_dir(d);
    }
    let out = crate::clock::timeout(deadline, c.output_async())
        .await
        .map_err(|_| err(what.clone(), "past its deadline"))?
        .map_err(|e| err(what.clone(), e.to_string()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(err(
            what,
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ))
    }
}

/// [`HubGit`]'s way to run git, owned ([`HubGit::ctx`]).
struct GitCtx {
    deadline: Duration,
    env: Vec<(String, String)>,
    shell: crate::shell_env::ShellEnv,
}

impl GitCtx {
    async fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String, GitError> {
        run_git(self.deadline, &self.shell, &self.env, Some(dir), args, &[]).await
    }

    async fn run(&self, dir: Option<&Path>, args: &[&str]) -> Result<String, GitError> {
        run_git(self.deadline, &self.shell, &self.env, dir, args, &[]).await
    }
}

/// RUN's store under ROOT, cloned from REPO or fetched from it so its branches are REPO's now (a job of `stores`).
async fn fresh_store(
    ctx: &GitCtx,
    root: &Path,
    repo: &Path,
    run: &str,
) -> Result<PathBuf, GitError> {
    let store = root.join(format!("{run}.git"));
    let r = repo.to_string_lossy().into_owned();
    if eitri::fs::present_async(&store).await {
        ctx.git_in(
            &store,
            &["fetch", "-q", "--no-tags", &r, "+refs/heads/*:refs/heads/*"],
        )
        .await?;
    } else {
        let s = store.to_string_lossy().into_owned();
        ctx.run(None, &["clone", "-q", "--bare", "--no-hardlinks", &r, &s])
            .await?;
    }
    Ok(store)
}

/// The seed of the snapshot trees of RUN that start at BASE, under ROOT: a bare repository that holds what BASE
/// reaches in REPO and nothing else of it (no other branch, tag, stash or loose object), because a task's tree is a copy
/// of it and the task's agent reads all of that.  The seed and the commit BASE names (a job of `stores`).
async fn seed_store(
    ctx: &GitCtx,
    root: &Path,
    repo: &Path,
    run: &str,
    base: &str,
) -> Result<(PathBuf, String), GitError> {
    let commit = format!("{base}^{{commit}}");
    let sha = ctx
        .git_in(repo, &["rev-parse", "--verify", &commit])
        .await?
        .trim()
        .to_owned();
    let format = ctx
        .git_in(repo, &["rev-parse", "--show-object-format"])
        .await?;
    let format = format!("--object-format={}", format.trim());
    let short = sha.get(..12).unwrap_or(&sha);
    let seed = root.join(format!("{run}.seed-{short}.git"));
    let s = seed.to_string_lossy().into_owned();
    // both may run again on a seed that is there, or half made
    ctx.run(None, &["init", "-q", "--bare", &format, &s])
        .await?;
    let r = repo.to_string_lossy().into_owned();
    ctx.git_in(
        &seed,
        &[
            // version 2 gives any commit asked for by its name; the fetch leaves no file that names REPO
            "-c",
            "protocol.version=2",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "fetch",
            "-q",
            "--no-tags",
            "--no-write-fetch-head",
            "--update-shallow",
            &r,
            &sha,
        ],
    )
    .await?;
    Ok((seed, sha))
}

/// The hub's git for plan runs.
pub struct HubGit {
    root: PathBuf,
    mode: TreeMode,
    policy: Box<dyn GatePolicy>,
    db: Option<urdr::Handle>,
    deadline: Duration,
    env: Vec<(String, String)>,
    /// The login shell's variables the editor sent (`env/set`), under `env`.
    shell: crate::shell_env::ShellEnv,
    checked: Mutex<HashMap<String, Checked>>,
    /// Runs a run store's clone, fetch and copy as one turn each: a run's tasks start at once, and two clones (or a fetch
    /// into a half-made clone) of one store fail. Started by [`HubGit::start`].
    stores: saman::ordered::Ordered,
    /// Runs a branch's tree's making as one turn (`add`, and `prune` when git still lists a tree whose folder is gone): two
    /// makers at once had the losing `worktree add` remove the winner's folder on its way out. Started by
    /// [`HubGit::start`].
    making: saman::ordered::Ordered,
    /// Where each new tree branched from (`work::bases`): the folder of the base snapshots and who is told.
    bases: Option<(eykt::snapshot::Checkpoints, BaseSink)>,
    /// The stop tree the owners started in: kept, so it outlives them whoever drops first. The drop asks the owners.
    owners: std::sync::OnceLock<saman::tree::Tree>,
}

impl Drop for HubGit {
    /// Only asks: the owners end by themselves, and nothing waits for them here.
    fn drop(&mut self) {
        self.stores.stop();
        self.making.stop();
    }
}

/// Told, once per tree the hub makes, where it branched from.
pub type BaseSink = Arc<dyn Fn(norn::write::work::WorktreeBase) + Send + Sync>;

fn err(what: impl Into<String>, stderr: impl Into<String>) -> GitError {
    GitError {
        what: what.into(),
        stderr: stderr.into(),
    }
}

fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['-', '.'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '+'))
}

fn is_protected(p: &str) -> bool {
    PROTECTED_RO
        .iter()
        .any(|q| p == *q || p.strip_prefix(q).is_some_and(|r| r.starts_with('/')))
}

pub fn is_ci_or_build(p: &str) -> bool {
    let base = p.rsplit('/').next().unwrap_or(p);
    p.starts_with(".github/")
        || base.starts_with("Makefile")
        || base == "build.rs"
        || base.ends_with(".sh")
        // rustup reads one in any folder, and it can name the toolchain that runs a build
        || matches!(base, "rust-toolchain.toml" | "rust-toolchain")
        || is_cargo_config(p)
        || vordr::jobs::holds_commands(p)
}

/// Whether P is a configuration that cargo reads, of the tree or of any folder below it (it can name the program that
/// runs a build or a test): `.cargo/config.toml`, the older `.cargo/config`, or a `.cargo` folder or link itself.
fn is_cargo_config(p: &str) -> bool {
    let (folder, base) = p.rsplit_once('/').unwrap_or(("", p));
    let dot_cargo = |name: &str| name.rsplit('/').next() == Some(".cargo");
    base == ".cargo" || (matches!(base, "config.toml" | "config") && dot_cargo(folder))
}

impl HubGit {
    /// TREES is where task trees and run stores live (`<root>/<run>/<task>`, `<root>/<run>.git`).
    pub fn new(
        root: PathBuf,
        mode: TreeMode,
        policy: Box<dyn GatePolicy>,
        db: Option<urdr::Handle>,
    ) -> Self {
        HubGit {
            root,
            mode,
            policy,
            db,
            deadline: Duration::from_secs(120),
            env: Vec::new(),
            shell: crate::shell_env::ShellEnv::default(),
            checked: Mutex::new(HashMap::new()),
            stores: saman::ordered::Ordered::new("runner-git-stores"),
            making: saman::ordered::Ordered::new("runner-git-making"),
            bases: None,
            owners: std::sync::OnceLock::new(),
        }
    }

    /// The owners of the store and tree turns started in TREE, on the runtime the caller runs in, before the first one.
    pub fn start(&self, tree: &saman::tree::Tree) {
        if self.owners.set(tree.clone()).is_err() {
            return;
        }
        self.stores.start(tree);
        self.making.start(tree);
    }

    /// Tell SINK where each tree made from now on branched from; the base snapshots go under SNAP_ROOT.
    pub fn with_bases(mut self, snap_root: eykt::snapshot::Checkpoints, sink: BaseSink) -> Self {
        self.bases = Some((snap_root, sink));
        self
    }

    /// Extra environment for every git process (tests point HOME at a temp folder).
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    /// Start git on SHELL's environment (the hub's, with the login shell's variables applied).
    pub fn with_shell_env(mut self, shell: crate::shell_env::ShellEnv) -> Self {
        self.shell = shell;
        self
    }

    pub fn with_deadline(mut self, d: Duration) -> Self {
        self.deadline = d;
        self
    }

    async fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String, GitError> {
        self.run(Some(dir), args).await
    }

    async fn run(&self, dir: Option<&Path>, args: &[&str]) -> Result<String, GitError> {
        self.run_env(dir, args, &[]).await
    }

    async fn run_env(
        &self,
        dir: Option<&Path>,
        args: &[&str],
        extra: &[(&str, &str)],
    ) -> Result<String, GitError> {
        run_git(self.deadline, &self.shell, &self.env, dir, args, extra).await
    }

    /// What git needs of this, owned: for a job of an owner of turns, which holds nothing of the borrow of `self`.
    fn ctx(&self) -> GitCtx {
        GitCtx {
            deadline: self.deadline,
            env: self.env.clone(),
            shell: self.shell.clone(),
        }
    }

    // ---- the touched-folder ledger ----

    /// Record that a sandboxed agent worked in FOLDER: plain git never runs there again (sticky, across restarts).
    pub async fn touch(&self, folder: &Path) -> Result<(), GitError> {
        let Some(db) = &self.db else { return Ok(()) };
        let f = folder.to_string_lossy().into_owned();
        let at = crate::clock::wall_secs();
        db.write(move |c| {
            c.execute(
                "insert or ignore into op(folder, kind, at) values (?1, 'touched', ?2)",
                (f, at),
            )?;
            Ok(())
        })
        .await
        .map_err(|e| err("touch", e.to_string()))
    }

    pub async fn is_touched(&self, folder: &Path) -> bool {
        let Some(db) = &self.db else { return false };
        let f = folder.to_string_lossy().into_owned();
        db.read(move |c| {
            Ok(c.query_row(
                "select count(*) from op where folder = ?1 and kind = 'touched'",
                [f],
                |r| r.get::<_, i64>(0),
            )? > 0)
        })
        .await
        // a ledger that cannot be read: refuse rather than run plain git
        .unwrap_or(true)
    }

    /// Git in a run folder: plain git is refused where a sandboxed agent worked; SANDBOXED says the call itself
    /// runs inside the sandbox.
    pub async fn folder_git(
        &self,
        folder: &Path,
        args: &[&str],
        sandboxed: bool,
    ) -> Result<String, GitError> {
        if !sandboxed && self.is_touched(folder).await {
            return Err(err(
                format!("git {}", args.join(" ")),
                format!(
                    "{} was touched by a sandboxed agent: git runs there only inside the sandbox",
                    folder.display()
                ),
            ));
        }
        self.git_in(folder, args).await
    }

    // ---- snapshot bundles ----

    /// Where a snapshot task's bundle is.
    pub fn bundle_path(tree: &TaskTree) -> PathBuf {
        let name = tree
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        tree.path.with_file_name(format!("{name}.bundle"))
    }

    /// Write TREE's bundle from its folder (a folder git call: SANDBOXED as for [`Self::folder_git`]).
    pub async fn write_bundle(
        &self,
        tree: &TaskTree,
        sandboxed: bool,
    ) -> Result<PathBuf, GitError> {
        let out = Self::bundle_path(tree);
        let o = out.to_string_lossy().into_owned();
        self.folder_git(
            &tree.path,
            &[
                "bundle",
                "create",
                "-q",
                &o,
                &format!("refs/heads/{}", tree.branch),
            ],
            sandboxed,
        )
        .await?;
        Ok(out)
    }

    /// Bring TREE's bundle into REPO: prerequisites verified, objects fsck'd on the way in, the branch written
    /// compare-and-swap (it must be absent, or at EXPECTED_OLD) and a descendant of the task's base.
    pub async fn import_bundle(
        &self,
        repo: &Path,
        tree: &TaskTree,
        expected_old: Option<&str>,
    ) -> Result<String, GitError> {
        let bundle = Self::bundle_path(tree);
        let b = bundle.to_string_lossy().into_owned();
        self.git_in(repo, &["bundle", "verify", "-q", &b]).await?;
        let incoming = format!("refs/drgnx/incoming/{}", tree.branch);
        let spec = format!("+refs/heads/{}:{incoming}", tree.branch);
        self.git_in(
            repo,
            &[
                "-c",
                "fetch.fsckObjects=true",
                "-c",
                "transfer.fsckObjects=true",
                "fetch",
                "-q",
                "--no-tags",
                &b,
                &spec,
            ],
        )
        .await?;
        let tip = self
            .git_in(repo, &["rev-parse", "--verify", &incoming])
            .await?
            .trim()
            .to_owned();
        let result = async {
            self.git_in(repo, &["merge-base", "--is-ancestor", &tree.base, &tip])
                .await
                .map_err(|_| {
                    err(
                        "import",
                        "the bundle's branch does not descend from the task's base",
                    )
                })?;
            let branch_ref = format!("refs/heads/{}", tree.branch);
            self.git_in(
                repo,
                &["update-ref", &branch_ref, &tip, expected_old.unwrap_or("")],
            )
            .await
        }
        .await;
        annall::done(
            self.git_in(repo, &["update-ref", "-d", &incoming]).await,
            "git",
        );
        result.map(|_| tip)
    }

    // ---- the gate ----

    /// The changed set of TREE's branch since its base, read in the trusted REPO (a snapshot's bundle is imported
    /// first), with the hash of each path's diff.
    pub async fn inspect(&self, repo: &Path, tree: &TaskTree) -> Result<Inspection, GitError> {
        if tree.mode == TreeMode::Snapshot {
            let branch_ref = format!("refs/heads/{}", tree.branch);
            let old = self
                .git_in(repo, &["rev-parse", "--verify", "-q", &branch_ref])
                .await
                .ok()
                .map(|s| s.trim().to_owned());
            self.import_bundle(repo, tree, old.as_deref()).await?;
        }
        let branch_ref = format!("refs/heads/{}", tree.branch);
        let tip = self
            .git_in(repo, &["rev-parse", "--verify", &branch_ref])
            .await?
            .trim()
            .to_owned();
        let raw = self
            .git_in(
                repo,
                &[
                    "diff",
                    "--raw",
                    "-z",
                    "--no-renames",
                    "--no-abbrev",
                    &tree.base,
                    &tip,
                ],
            )
            .await?;
        let mut changed = Vec::new();
        let mut it = raw.split('\0');
        while let (Some(meta), Some(path)) = (it.next(), it.next()) {
            if meta.is_empty() {
                break;
            }
            changed.push(Change {
                path: path.to_owned(),
                hash: sha(&format!("{meta}\t{path}")),
            });
        }
        changed.sort_by(|a, b| a.path.cmp(&b.path));
        let all: String = changed
            .iter()
            .map(|c| format!("{}\0{}\n", c.path, c.hash))
            .collect();
        Ok(Inspection {
            tip,
            changed,
            diff_hash: sha(&all),
        })
    }

    /// Path → diff hash now: what an acceptance mark must carry to count.
    pub async fn diff_hashes(
        &self,
        repo: &Path,
        tree: &TaskTree,
    ) -> Result<BTreeMap<String, String>, GitError> {
        Ok(self
            .inspect(repo, tree)
            .await?
            .changed
            .into_iter()
            .map(|c| (c.path, c.hash))
            .collect())
    }

    /// The changed paths with the hash of each diff and the lines it touches (against the task's base): what the
    /// clash rules read.
    pub async fn diff_files(
        &self,
        repo: &Path,
        tree: &TaskTree,
    ) -> Result<BTreeMap<String, FileDiff>, GitError> {
        let ins = self.inspect(repo, tree).await?;
        let text = self
            .git_in(
                repo,
                &[
                    "diff",
                    "-U0",
                    "--no-renames",
                    "--no-color",
                    "--no-ext-diff",
                    &tree.base,
                    &ins.tip,
                ],
            )
            .await?;
        let mut ranges = parse_ranges(&text);
        Ok(ins
            .changed
            .into_iter()
            .map(|c| {
                let r = ranges.remove(&c.path).unwrap_or_default();
                (
                    c.path,
                    FileDiff {
                        hash: c.hash,
                        ranges: r,
                    },
                )
            })
            .collect())
    }

    /// The gate's answer.  Protected paths are refused; a path not accepted against its current diff hash waits
    /// (Never, with the count); CI and build files ask; otherwise Allow, and the tip checked is remembered.
    async fn gate(&self, repo: &Path, tree: &TaskTree) -> Result<Gate, GitError> {
        let ins = self.inspect(repo, tree).await?;
        if ins.changed.is_empty() {
            return Ok(Gate::Never("the task changed nothing".into()));
        }
        let protected: Vec<&str> = ins
            .changed
            .iter()
            .map(|c| c.path.as_str())
            .filter(|p| is_protected(p))
            .collect();
        if !protected.is_empty() {
            return Ok(Gate::Never(format!(
                "protected configuration changed: {} (these files never merge: the agent's configuration and the files the \
                 user's tools run; remove them from the branch)",
                protected.join(", ")
            )));
        }
        let marks = self.policy.accepted(tree).await?;
        let accepted = ins
            .changed
            .iter()
            .filter(|c| marks.get(&c.path) == Some(&c.hash))
            .count();
        if accepted < ins.changed.len() {
            return Ok(Gate::Never(format!(
                "{accepted} of {} files accepted against the current diff",
                ins.changed.len()
            )));
        }
        saman::lock(&self.checked).insert(
            tree.branch.clone(),
            Checked {
                tip: ins.tip.clone(),
                cleared: false,
            },
        );
        let ci: Vec<String> = ins
            .changed
            .iter()
            // the gates' policy files too: a tip never changes the rules it is judged by on its own (orch::policy)
            .filter(|c| {
                is_ci_or_build(&c.path) || vordr::pack::POLICY_PATHS.contains(&c.path.as_str())
            })
            .map(|c| format!("{}/{}", repo.display(), c.path))
            .take(64)
            .collect();
        let verdict = if ci.is_empty() {
            Gate::Allow
        } else {
            let facts: Facts = serde_json::from_value(serde_json::json!({
                "paths": ci, "diff_hash": ins.diff_hash,
            }))
            .map_err(|e| err("facts", e.to_string()))?;
            self.policy.ci_config(tree, facts).await?
        };
        if verdict == Gate::Allow {
            self.clear(&tree.branch);
        }
        Ok(verdict)
    }

    /// The card for BRANCH's CI/build change was answered yes: its checked tip may merge.
    pub fn clear(&self, branch: &str) {
        if let Some(c) = saman::lock(&self.checked).get_mut(branch) {
            c.cleared = true;
        }
    }

    /// Merge exactly the tip the gate checked into the tree at JOB_TREE (`merge --no-ff`).  A branch that moved
    /// since the check, or one the gate did not clear, is refused; a conflict is aborted and listed.
    pub async fn merge(&self, job_tree: &Path, tree: &TaskTree) -> Result<MergeOutcome, GitError> {
        self.merge_with(job_tree, tree, None, None).await
    }

    /// The tip the gate checked and cleared for BRANCH, if any: the commit the hub's gates judge.
    pub fn checked_tip(&self, branch: &str) -> Option<String> {
        let c = saman::lock(&self.checked);
        c.get(branch).filter(|c| c.cleared).map(|c| c.tip.clone())
    }

    /// [`Self::merge`] with MESSAGE as the merge commit's message (a `before-commit` hook's change); with JUDGED (the
    /// commit the hub's gates judged), refused unless the checked tip is that commit.
    pub async fn merge_with(
        &self,
        job_tree: &Path,
        tree: &TaskTree,
        message: Option<&str>,
        judged: Option<&str>,
    ) -> Result<MergeOutcome, GitError> {
        let branch_ref = format!("refs/heads/{}", tree.branch);
        let now = self
            .git_in(job_tree, &["rev-parse", "--verify", &branch_ref])
            .await?
            .trim()
            .to_owned();
        let checked = saman::lock(&self.checked).get(&tree.branch).cloned();
        if let (Some(j), Some(c)) = (judged, &checked)
            && j != c.tip
        {
            return Err(err(
                "merge",
                "the checked tip is not the one the gates judged",
            ));
        }
        match checked {
            Some(c) if c.cleared && c.tip == now => {}
            Some(c) if c.tip != now => {
                return Err(err("merge", "the branch's tip moved after the check"));
            }
            _ => return Err(err("merge", "the gate has not cleared this task")),
        }
        let msg = message.map_or_else(|| format!("Merge {}", tree.branch), str::to_owned);
        let r = self
            .git_in(
                job_tree,
                &[
                    "-c",
                    "user.name=drgnx",
                    "-c",
                    "user.email=drgnx@localhost",
                    "merge",
                    "--no-ff",
                    "-q",
                    "-m",
                    &msg,
                    &now,
                ],
            )
            .await;
        match r {
            Ok(_) => {
                saman::lock(&self.checked).remove(&tree.branch);
                Ok(MergeOutcome::Merged)
            }
            Err(e) => {
                let files = self
                    .git_in(job_tree, &["diff", "--name-only", "--diff-filter=U"])
                    .await
                    .unwrap_or_default();
                let files: Vec<PathBuf> = files.lines().map(PathBuf::from).collect();
                if self.git_in(job_tree, &["merge", "--abort"]).await.is_err() {
                    annall::done(self.git_in(job_tree, &["reset", "--merge"]).await, "git");
                }
                if files.is_empty() {
                    Err(e)
                } else {
                    Ok(MergeOutcome::Conflict(files))
                }
            }
        }
    }

    // ---- trees ----

    async fn make_tree(
        &self,
        repo: &Path,
        run: &str,
        task: &str,
        base: &str,
    ) -> Result<TaskTree, GitError> {
        if !name_ok(run) || !name_ok(task) {
            return Err(err(
                "task_worktree",
                "a run or task name is not a plain name",
            ));
        }
        let branch = format!("job/{run}-{task}");
        let path = self.root.join(run).join(task);
        let tree = TaskTree {
            path: path.clone(),
            branch: branch.clone(),
            base: base.to_owned(),
            mode: self.mode,
        };
        // a worktree's branch is in the trusted repository; a snapshot's is in the tree's own `.git`, which the
        // agent writes: its ref files are looked at, no git runs there
        let have = match self.mode {
            TreeMode::Worktree => self
                .git_in(
                    repo,
                    &[
                        "rev-parse",
                        "--verify",
                        "-q",
                        &format!("refs/heads/{branch}"),
                    ],
                )
                .await
                .is_ok(),
            TreeMode::Snapshot => {
                let (at, name) = (path.clone(), branch.clone());
                crate::clock::blocking(move |b| {
                    agent_text(b, &at, &format!(".git/refs/heads/{name}")).is_some()
                        || agent_text(b, &at, ".git/packed-refs").is_some_and(|t| {
                            t.lines()
                                .any(|l| l.ends_with(&format!(" refs/heads/{name}")))
                        })
                })
                .await
                .map_err(|e| err("task_worktree", e.to_string()))?
            }
        };
        if have && eitri::fs::present_async(&path).await {
            return Ok(tree);
        }
        make_dir(path.parent().unwrap_or(&self.root))
            .await
            .map_err(|e| err("task_worktree", e.to_string()))?;
        let p = path.to_string_lossy().into_owned();
        match self.mode {
            TreeMode::Worktree => {
                self.git_in(repo, &["worktree", "add", "-q", "-b", &branch, &p, base])
                    .await?;
            }
            TreeMode::Snapshot => {
                let dot_git = path.join(".git").to_string_lossy().into_owned();
                // the base's seed is made, and copied to the tree, as one turn of `stores`
                let (ctx, root, from, name, want, at, copy_to) = (
                    self.ctx(),
                    self.root.clone(),
                    repo.to_path_buf(),
                    run.to_owned(),
                    base.to_owned(),
                    path.clone(),
                    dot_git.clone(),
                );
                let sha = self
                    .stores
                    .run(async move {
                        let (seed, sha) = seed_store(&ctx, &root, &from, &name, &want).await?;
                        make_dir(&at)
                            .await
                            .map_err(|e| err("task_worktree", e.to_string()))?;
                        reflink_copy(&seed.to_string_lossy(), &copy_to).await?;
                        Ok::<_, GitError>(sha)
                    })
                    .await
                    .map_err(|e| err("task_worktree", e.to_string()))??;
                // a base given by a ref's name keeps that one name in the tree
                let named = self
                    .git_in(repo, &["rev-parse", "--symbolic-full-name", base])
                    .await?;
                let g = format!("--git-dir={dot_git}");
                self.run(None, &[&g, "config", "core.bare", "false"])
                    .await?;
                if named.trim().starts_with("refs/") {
                    self.run(None, &[&g, "update-ref", named.trim(), &sha])
                        .await?;
                }
                self.run(
                    None,
                    &[&g, "update-ref", &format!("refs/heads/{branch}"), &sha],
                )
                .await?;
                self.run(
                    None,
                    &[&g, "symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
                )
                .await?;
                self.git_in(&path, &["reset", "-q", "--hard"]).await?;
            }
        }
        self.note_base(repo, &tree).await;
        Ok(tree)
    }

    /// A tree was just made: where it branched from, and a snapshot of it, go to the sink (`work::bases`).
    async fn note_base(&self, repo: &Path, tree: &TaskTree) {
        let Some((root, sink)) = &self.bases else {
            return;
        };
        let (root, repo, path) = (root.clone(), repo.to_path_buf(), tree.path.clone());
        let (base, branch) = (tree.base.clone(), tree.branch.clone());
        let row = crate::clock::blocking(move |b| {
            crate::bases::row_for(b, &root, &repo, &path, &base, &branch)
        })
        .await;
        if let Ok(row) = row {
            sink(row);
        }
    }

    async fn trial(&self, repo: &Path, branches: &[String]) -> Result<TrialResult, GitError> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        make_dir(&self.root)
            .await
            .map_err(|e| err("trial_merge", e.to_string()))?;
        let scratch = self.root.join(format!(".trial-{}-{n}", std::process::id()));
        let s = scratch.to_string_lossy().into_owned();
        self.git_in(repo, &["worktree", "add", "-q", "--detach", &s, "HEAD"])
            .await?;
        let result = async {
            let mut conflicts: Vec<PathBuf> = Vec::new();
            for b in branches {
                let r = self
                    .git_in(
                        &scratch,
                        &[
                            "-c",
                            "core.hooksPath=/dev/null",
                            "-c",
                            "user.name=drgnx",
                            "-c",
                            "user.email=drgnx@localhost",
                            "merge",
                            "--no-ff",
                            "-q",
                            "-m",
                            "trial",
                            b,
                        ],
                    )
                    .await;
                if let Err(e) = r {
                    let files = self
                        .git_in(&scratch, &["diff", "--name-only", "--diff-filter=U"])
                        .await
                        .unwrap_or_default();
                    let files: Vec<PathBuf> = files.lines().map(PathBuf::from).collect();
                    if files.is_empty() {
                        // not a conflict: the branch is unknown or git failed
                        return Err(e);
                    }
                    conflicts.extend(files);
                    annall::done(self.git_in(&scratch, &["merge", "--abort"]).await, "git");
                }
            }
            conflicts.sort();
            conflicts.dedup();
            Ok(TrialResult {
                clean: conflicts.is_empty(),
                conflicts,
            })
        }
        .await;
        annall::done(
            self.git_in(repo, &["worktree", "remove", "--force", &s])
                .await,
            "git",
        );
        remove_tree(&scratch).await;
        result
    }
}

/// DIR and its parents made, on the blocking pool.
async fn make_dir(dir: &Path) -> std::io::Result<()> {
    let dir = dir.to_path_buf();
    crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, &dir))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
}

/// The folder at PATH removed, on the blocking pool; a failure is logged, never the caller's.
async fn remove_tree(path: &Path) {
    let path = path.to_path_buf();
    annall::done(
        crate::clock::blocking(move |b| eitri::fs::remove_dir_all(b, &path)).await,
        "std::fs::remove_dir_all",
    );
}

/// The most of a ref file [`agent_text`] reads.
const REF_FILE_MAX: u64 = 64 << 20;

/// The file REL beneath the task folder TREE as text, read as a file the agent wrote is: no link followed below TREE,
/// a FIFO or a device refused at once without blocking (`eitri::read_regular`), at most [`REF_FILE_MAX`] bytes.  None
/// when it is missing, is not a regular file, is larger or is not UTF-8.  TREE itself is the hub's (its runs root).
fn agent_text(b: &saman::Blocking, tree: &Path, rel: &str) -> Option<String> {
    use rustix::fs::{Mode, OFlags};
    use std::os::fd::AsFd;
    let dir = rustix::fs::open(
        tree,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let bytes = eitri::read_regular(b, dir.as_fd(), Path::new(rel), REF_FILE_MAX).ok()?;
    String::from_utf8(bytes).ok()
}

/// BRANCH's tip in the snapshot tree at PATH, from its ref files (the agent writes that `.git`: no git runs there, and
/// each file is read as [`agent_text`] reads).
fn snapshot_tip(b2: &saman::Blocking, path: &Path, branch: &str) -> Option<String> {
    let is_sha = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let loose =
        agent_text(b2, path, &format!(".git/refs/heads/{branch}")).map(|t| t.trim().to_owned());
    let packed = || {
        let t = agent_text(b2, path, ".git/packed-refs")?;
        let name = format!("refs/heads/{branch}");
        t.lines().find_map(|l| match l.split_once(' ') {
            Some((sha, n)) if n == name => Some(sha.to_owned()),
            _ => None,
        })
    };
    loose.or_else(packed).filter(|s| is_sha(s))
}

/// Copy a bare store to a task's `.git`, sharing blocks where the filesystem can (APFS, btrfs, XFS).
async fn reflink_copy(from: &str, to: &str) -> Result<(), GitError> {
    for flags in [["-a", "--reflink=auto"], ["-a", "-c"], ["-a", "-a"]] {
        remove_tree(Path::new(to)).await;
        let ok = crate::proc::Command::new("cp")
            .args(flags)
            .arg(from)
            .arg(to)
            .stderr(std::process::Stdio::null())
            .status_async()
            .await
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(());
        }
    }
    Err(err(
        "cp",
        "cannot copy the run's store into the task folder",
    ))
}

impl RunGit for HubGit {
    fn task_worktree<'a>(
        &'a self,
        repo: &'a Path,
        run: &'a str,
        task: &'a str,
        base: &'a str,
    ) -> GitFuture<'a, TaskTree> {
        Box::pin(self.make_tree(repo, run, task, base))
    }

    fn merge_gate<'a>(&'a self, repo: &'a Path, tree: &'a TaskTree) -> GitFuture<'a, Gate> {
        Box::pin(self.gate(repo, tree))
    }

    fn trial_merge<'a>(
        &'a self,
        repo: &'a Path,
        branches: &'a [String],
    ) -> GitFuture<'a, TrialResult> {
        Box::pin(self.trial(repo, branches))
    }

    fn diffs<'a>(
        &'a self,
        repo: &'a Path,
        tree: &'a TaskTree,
    ) -> GitFuture<'a, BTreeMap<String, FileDiff>> {
        Box::pin(self.diff_files(repo, tree))
    }

    fn tip<'a>(
        &'a self,
        repo: &'a Path,
        tree: &'a TaskTree,
    ) -> std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        let (repo, branch) = (repo.to_path_buf(), tree.branch.clone());
        // a snapshot's diff first imports its bundle, so the bundle file is a part of what the diff was read from
        let bundle = (tree.mode == TreeMode::Snapshot).then(|| Self::bundle_path(tree));
        Box::pin(async move {
            crate::clock::blocking(move |b| {
                let tip = eykt::snapshot::tip_of(b, &repo, &branch);
                let Some(bundle) = bundle else {
                    return tip;
                };
                let meta = eitri::fs::metadata(b, &bundle).ok();
                let at = meta.as_ref().and_then(|m| m.modified().ok());
                let len = meta.map(|m| m.len());
                Some(format!("{tip:?} {len:?} {at:?}"))
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn touched<'a>(&'a self, folder: &'a Path) -> GitFuture<'a, ()> {
        Box::pin(self.touch(folder))
    }

    fn is_touched<'a>(&'a self, folder: &'a Path) -> GitFuture<'a, bool> {
        Box::pin(async move { Ok(HubGit::is_touched(self, folder).await) })
    }

    fn ready_tree<'a>(&'a self, tree: &'a TaskTree) -> GitFuture<'a, ()> {
        Box::pin(async move {
            if tree.mode == TreeMode::Snapshot {
                self.write_bundle(tree, true).await?;
            }
            Ok(())
        })
    }

    fn branch_tree<'a>(
        &'a self,
        repo: &'a Path,
        branch: &'a str,
        path: &'a Path,
    ) -> GitFuture<'a, ()> {
        Box::pin(async move {
            if eitri::fs::present_async(&path).await {
                return Ok(());
            }
            let (repo, branch, path) = (repo.to_path_buf(), branch.to_owned(), path.to_path_buf());
            self.making
                .run(async move { super::review::make_branch_tree(&repo, &branch, &path).await })
                .await
                .map_err(|e| err("branch_tree", e.to_string()))?
        })
    }

    fn clear_gate(&self, branch: &str) {
        self.clear(branch);
    }

    fn mode(&self) -> TreeMode {
        self.mode
    }

    fn rebuilt_base<'a>(
        &'a self,
        repo: &'a Path,
        path: &'a Path,
        branch: &'a str,
        upstream: &'a str,
    ) -> GitFuture<'a, String> {
        Box::pin(async move {
            if self.mode == TreeMode::Worktree {
                let b = self.git_in(path, &["merge-base", branch, upstream]).await?;
                return Ok(b.trim().to_owned());
            }
            // the tree's own `.git` has the upstream branch as the store had it when the tree was made: the
            // merge-base is read in the store, fetched from REPO now, with the tree's objects lent to it
            let run = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .filter(|n| name_ok(n))
                .ok_or_else(|| err("rebuilt_base", "not a task folder of a run"))?;
            let (at, name) = (path.to_path_buf(), branch.to_owned());
            let tip = crate::clock::blocking(move |b| snapshot_tip(b, &at, &name))
                .await
                .map_err(|e| err("rebuilt_base", e.to_string()))?
                .ok_or_else(|| err("rebuilt_base", format!("no branch {branch} in the tree")))?;
            let (ctx, root, from, name) = (
                self.ctx(),
                self.root.clone(),
                repo.to_path_buf(),
                run.to_owned(),
            );
            let store = self
                .stores
                .run(async move { fresh_store(&ctx, &root, &from, &name).await })
                .await
                .map_err(|e| err("rebuilt_base", e.to_string()))??;
            let objects = path.join(".git/objects").to_string_lossy().into_owned();
            let b = self
                .run_env(
                    Some(&store),
                    &["merge-base", &tip, &format!("refs/heads/{upstream}")],
                    &[("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects)],
                )
                .await?;
            Ok(b.trim().to_owned())
        })
    }

    fn import<'a>(&'a self, repo: &'a Path, tree: &'a TaskTree) -> GitFuture<'a, ()> {
        Box::pin(async move {
            if tree.mode == TreeMode::Snapshot {
                self.write_bundle(tree, true).await?;
                self.inspect(repo, tree).await?;
            }
            Ok(())
        })
    }

    fn merge_into<'a>(
        &'a self,
        job_tree: &'a Path,
        tree: &'a TaskTree,
        message: Option<&'a str>,
        judged: Option<&'a str>,
    ) -> GitFuture<'a, MergeOutcome> {
        Box::pin(HubGit::merge_with(self, job_tree, tree, message, judged))
    }

    fn checked_tip(&self, branch: &str) -> Option<String> {
        HubGit::checked_tip(self, branch)
    }
}

/// The changed line ranges of each path of a `git diff -U0` text: the new side of a hunk, or, when it only deletes,
/// the old side (inclusive start, exclusive end).
fn parse_ranges(text: &str) -> BTreeMap<String, Vec<(u32, u32)>> {
    fn hunk(l: &str) -> Option<(u32, u32)> {
        let mut it = l.split_whitespace();
        it.next()?;
        let old = it.next()?.strip_prefix('-')?;
        let new = it.next()?.strip_prefix('+')?;
        let pair = |s: &str| {
            let (a, b) = s.split_once(',').unwrap_or((s, "1"));
            Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))
        };
        let ((oa, ob), (na, nb)) = (pair(old)?, pair(new)?);
        Some(if nb > 0 {
            (na, na + nb)
        } else {
            (oa, oa + ob.max(1))
        })
    }
    let mut out: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    let (mut file, mut old, mut header) = (None::<String>, None::<String>, false);
    for l in text.lines() {
        if l.starts_with("diff --git ") {
            header = true;
        } else if header && let Some(p) = l.strip_prefix("--- ") {
            old = p.strip_prefix("a/").map(str::to_owned);
        } else if header && let Some(p) = l.strip_prefix("+++ ") {
            file = p.strip_prefix("b/").map(str::to_owned).or(old.take());
        } else if l.starts_with("@@ ") {
            header = false;
            if let (Some(f), Some(r)) = (&file, hunk(l)) {
                out.entry(f.clone()).or_default().push(r);
            }
        }
    }
    out
}

/// The hub's [`GatePolicy`]: the acceptance marks of the task's worker session (`review_mark`, found by the worktree
/// the session registered) and `code.ci-config` through the matrix.  Holds the front weakly: the front owns the git.
pub struct HubPolicy(pub std::sync::Weak<dyn crate::host::Host>);

impl HubPolicy {
    fn front(&self) -> Result<std::sync::Arc<dyn crate::host::Host>, GitError> {
        self.0
            .upgrade()
            .ok_or_else(|| err("policy", "the hub is stopping"))
    }

    async fn session_of(
        front: &dyn crate::host::Host,
        tree: &TaskTree,
    ) -> Result<Option<String>, GitError> {
        let path = tree.path.to_string_lossy().into_owned();
        front
            .writer()
            .db
            .read(move |c| {
                Ok(c.query_row(
                    "select id from agent where worktree = ?1 order by started desc limit 1",
                    [path],
                    |r| r.get::<_, String>(0),
                )
                .ok())
            })
            .await
            .map_err(|e| err("agent lookup", format!("{e:?}")))
    }
}

impl GatePolicy for HubPolicy {
    fn accepted<'a>(&'a self, tree: &'a TaskTree) -> GitFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let front = self.front()?;
            let Some(sid) = Self::session_of(&front, tree).await? else {
                return Ok(BTreeMap::new());
            };
            let marks = front
                .writer()
                .db
                .read(move |c| norn::read::review::review_marks(c, &sid))
                .await
                .map_err(|e| err("review marks", format!("{e:?}")))?;
            Ok(marks
                .into_iter()
                .filter(|m| m.state == "accepted")
                .filter_map(|m| m.hash.map(|h| (m.path, h)))
                .collect())
        })
    }

    fn ci_config<'a>(&'a self, tree: &'a TaskTree, facts: Facts) -> GitFuture<'a, Gate> {
        Box::pin(async move {
            let front = self.front()?;
            let session = Self::session_of(&front, tree).await?;
            let (plan, project) = session
                .as_deref()
                .and_then(|s| front.runs().scope_of(s))
                .map_or((None, None), |(p, j)| (Some(p), j));
            // the session's own columns (role, agent, provider); the worker column for a tree no session holds
            let who = session
                .as_deref()
                .and_then(|s| front.agents().who(s))
                .unwrap_or(norn::matrix::Who {
                    role: Some(norn::matrix::Role::Worker),
                    ..Default::default()
                });
            let ctx = crate::matrix_gate::ActionCtx {
                project,
                plan,
                session,
                amount: None,
                facts,
                own_record: false,
                change: None,
                hidden: false,
                place: None,
                question: None,
            };
            Ok(front
                .matrix()
                .decide(
                    front.settings(),
                    front.writer(),
                    who,
                    norn::matrix::Action::CodeCiConfig,
                    ctx,
                )
                .await)
        })
    }
}
