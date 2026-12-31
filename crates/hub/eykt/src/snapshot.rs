//! Step snapshots (Task 19, Calls made 15): a shadow repository per worktree under `<state>/hub/checkpoints/<hash>.git`
//! and, in it, a tree of the worktree written with a persistent per-session index (a temporary one loses the stat
//! cache and rehashes the whole tree every step), kept as `refs/drgnx/s/<sid>/<seq>`.  A tree has no copy of a secret
//! file: one with the name of one is not listed, one with a secret inside (`stig::secret::content`) has an entry that
//! names no object, as a file of the deny list has.  A checkpoint is restored into a tree ([`restore_into`]) by mode, through `eitri` (no link followed), never
//! over a protected path, a `.git` or a secret file (`history::tree::restorable`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod sizes;
pub use sizes::{Sizes, size};

/// What [`prune`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pruned {
    /// Under the cap already.
    Fits,
    /// Finished sessions' refs were removed (their names) and the repositories collected; now under the cap.
    Freed(Vec<String>),
    /// Over the cap with nothing finished left to remove: snapshots stop (a running task's refs are never removed).
    Stop,
}

/// A name safe in a ref and a file name.
pub fn safe(sid: &str) -> String {
    sid.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The shadow repository of WORKTREE under ROOT (`<hash>.git`; FNV-1a of the path, stable across builds).
pub fn repo_of(root: &Path, worktree: &Path) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in worktree.to_string_lossy().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    root.join(format!("{h:016x}.git"))
}

fn git(
    b: &saman::Blocking,
    repo: &Path,
    worktree: Option<&Path>,
    index: Option<&Path>,
    args: &[&str],
) -> villa::Result<String> {
    let out = git_bytes(b, repo, worktree, index, args)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// GIT ARGS in the repository REPO (a shadow repository, or a project's git directory read through a temporary INDEX
/// with WORKTREE as its work tree), with the same environment as the snapshots' own: its output, trimmed.  For the
/// debug bisect's trees (`debug::bisect`).
pub fn run_git(
    b: &saman::Blocking,
    repo: &Path,
    worktree: Option<&Path>,
    index: Option<&Path>,
    args: &[&str],
) -> villa::Result<String> {
    git(b, repo, worktree, index, args)
}

/// [`git`]'s output as it is: not trimmed, not decoded.
fn git_bytes(
    b: &saman::Blocking,
    repo: &Path,
    worktree: Option<&Path>,
    index: Option<&Path>,
    args: &[&str],
) -> villa::Result<Vec<u8>> {
    let out = git_command(repo, worktree, index)
        .args(args)
        .output(b)
        .map_err(|e| villa::Error::invalid(format!("git: {e}")))?;
    if !out.status.success() {
        return Err(villa::Error::invalid(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// GIT for the repository REPO, with the snapshots' environment.
fn git_command(repo: &Path, worktree: Option<&Path>, index: Option<&Path>) -> crate::proc::Command {
    let mut c = crate::proc::Command::new("git");
    c.env("GIT_DIR", repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    if let Some(w) = worktree {
        c.env("GIT_WORK_TREE", w).current_dir(w);
    } else {
        c.current_dir(repo);
    }
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    c
}

/// PATH's bytes in TREE of WORKTREE's shadow repository (the worktree is not looked at).
pub fn blob(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    tree: &str,
    path: &str,
) -> villa::Result<Vec<u8>> {
    let repo = repo_of(root, worktree);
    git_bytes(
        b,
        &repo,
        None,
        None,
        &["cat-file", "blob", &format!("{tree}:{path}")],
    )
}

/// A blob as a read of many gives it: its id and its bytes.
pub type Blob = (String, Vec<u8>);

/// Each of WANTED (a tree and a path in it) of WORKTREE's shadow repository, read by one `cat-file --batch`: the blob's
/// id and bytes.  None for one that the repository does not hold, and for a path with a line break, which the answer
/// could not be read back from.
pub fn blobs(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    wanted: &[(&str, &str)],
) -> villa::Result<Vec<Option<Blob>>> {
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ask: Vec<bool> = wanted.iter().map(|(_, p)| !p.contains('\n')).collect();
    let mut lines = String::new();
    for ((tree, path), _) in wanted.iter().zip(&ask).filter(|(_, ask)| **ask) {
        lines.push_str(&format!("{tree}:{path}\n"));
    }
    if lines.is_empty() {
        return Ok(vec![None; wanted.len()]);
    }
    let repo = repo_of(root, worktree);
    let n = ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let asked = repo.join(format!("drgnx-batch-{}-{n}", std::process::id()));
    let failed = |e: std::io::Error| villa::Error::io(format!("git cat-file: {e}"));
    eitri::fs::write(b, &asked, lines.as_bytes()).map_err(failed)?;
    let input = eitri::fs::open(b, &asked);
    // the open descriptor keeps the bytes; the name is not needed
    let removed = eitri::fs::remove_file(b, &asked);
    let input = input.map_err(failed)?;
    removed.map_err(failed)?;
    let mut command = git_command(&repo, None, None);
    command.args(["cat-file", "--batch"]);
    let mut child = command
        .spawn(
            b,
            crate::proc::Io::file(input),
            crate::proc::Io::Pipe,
            crate::proc::Io::Null,
        )
        .map_err(failed)?;
    let mut out = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        std::io::Read::read_to_end(&mut stdout, &mut out).map_err(failed)?;
    }
    if !child.wait().map_err(failed)?.success() {
        return Err(villa::Error::invalid("git cat-file --batch failed"));
    }
    let mut rest = out.as_slice();
    let mut answer = |ask: bool| -> Option<Blob> {
        if !ask {
            return None;
        }
        let end = rest.iter().position(|&c| c == b'\n')?;
        let head = String::from_utf8_lossy(rest.get(..end)?).into_owned();
        rest = rest.get(end + 1..)?;
        // `<id> <type> <size>`, else `<what was asked> missing`
        let mut words = head.rsplitn(3, ' ');
        let size: usize = words.next()?.parse().ok()?;
        let kind = words.next()?;
        let id = words.next()?;
        let bytes = rest.get(..size)?.to_vec();
        rest = rest.get(size + 1..)?;
        (kind == "blob").then(|| (id.to_owned(), bytes))
    };
    Ok(ask.iter().map(|&ask| answer(ask)).collect())
}

/// PATH's blob id in TREE of WORKTREE's shadow repository; none when TREE has no such file.
pub fn blob_id(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    tree: &str,
    path: &str,
) -> Option<String> {
    let repo = repo_of(root, worktree);
    git(
        b,
        &repo,
        None,
        None,
        &["rev-parse", "--verify", "-q", &format!("{tree}:{path}")],
    )
    .ok()
    .filter(|s| !s.is_empty())
}

/// What a tree says of a path of its worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// The tree has it.
    Yes,
    /// The worktree had no such file when the tree was made.
    No,
    /// The tree cannot say: git ignores the path, its name is a secret's, it is in a repository of its own, or git does
    /// not answer.
    NotTold,
}

/// What TREE of WORKTREE says of PATH.
pub fn held(b: &saman::Blocking, root: &Path, worktree: &Path, tree: &str, path: &str) -> Held {
    let repo = repo_of(root, worktree);
    match git(b, &repo, None, None, &["ls-tree", tree, "--", path]) {
        Ok(listed) if !listed.is_empty() => return Held::Yes,
        Ok(_) => {}
        Err(_) => return Held::NotTold,
    }
    let nested = Path::new(path)
        .ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .any(|a| eitri::fs::present(b, worktree.join(a).join(".git")));
    if stig::secret::named(path) || nested {
        return Held::NotTold;
    }
    // exit 1: no rule ignores the path
    let ignored = git_command(&repo, Some(worktree), None)
        .args(["check-ignore", "-q", "--no-index", "--", path])
        .output(b);
    match ignored {
        Ok(out) if out.status.code() == Some(1) => Held::No,
        _ => Held::NotTold,
    }
}

/// The unified diff of PATH between FROM_TREE and TO_TREE of WORKTREE's shadow repository.
pub fn patch(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    from_tree: &str,
    to_tree: &str,
    path: &str,
) -> villa::Result<String> {
    let repo = repo_of(root, worktree);
    let out = git_bytes(
        b,
        &repo,
        None,
        None,
        &[
            "diff-tree",
            "-p",
            "--no-renames",
            from_tree,
            to_tree,
            "--",
            path,
        ],
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The pathspecs that leave the secret files out: the names of secrets ([`stig::secret::globs`]) in the tree, and EXTRA
/// (the secrets table's paths, relative to the worktree).
pub fn excludes(extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = stig::secret::globs()
        .into_iter()
        .map(|g| format!(":(exclude,icase,glob){g}"))
        .collect();
    out.extend(extra.iter().map(|p| {
        format!(
            ":(exclude,glob){}",
            p.trim_start_matches("./").trim_start_matches('/')
        )
    }));
    out
}

/// What the trees of a hub's checkouts must not hold ([`Checkpoints`]). The rule is the one of `files/private`, so
/// there is one list.
pub trait KeepOut: Send + Sync {
    /// Whether a file under WORKTREE can be kept out. When none can, the files of a tree are not listed.
    fn reaches(&self, b: &saman::Blocking, worktree: &Path) -> villa::Result<bool>;
    /// For each of PATHS, relative to WORKTREE, whether it is kept out. An error: nobody knows now.
    fn kept_out(
        &self,
        b: &saman::Blocking,
        worktree: &Path,
        paths: &[PathBuf],
    ) -> villa::Result<Vec<bool>>;
}

/// The checkpoints folder of a hub, with the rule of what its trees must not hold. A tree is written only through it,
/// so no caller can leave the rule out.
#[derive(Clone)]
pub struct Checkpoints {
    dir: PathBuf,
    keep_out: Option<Arc<dyn KeepOut>>,
    /// One for a hub's folders, so that a file is read once.
    judged: Arc<Judged>,
    /// How long a take waits for a collection of its repository.
    wait: Duration,
    /// Run by a take between its tree and its ref (a test's place for a collection).
    #[cfg(test)]
    before_ref: Option<BeforeRef>,
}

#[cfg(test)]
type BeforeRef = Arc<dyn Fn(&saman::Blocking) + Send + Sync>;

impl Checkpoints {
    /// The same rule, for trees kept in another folder (a scratch folder, or the one a stored record names).
    pub fn at(&self, dir: PathBuf) -> Checkpoints {
        Checkpoints {
            dir,
            keep_out: self.keep_out.clone(),
            judged: self.judged.clone(),
            wait: self.wait,
            #[cfg(test)]
            before_ref: self.before_ref.clone(),
        }
    }

    /// The same folder, with takes that wait WAIT for a collection.
    #[cfg(any(test, feature = "test-support"))]
    pub fn waiting(mut self, wait: Duration) -> Checkpoints {
        self.wait = wait;
        self
    }

    pub fn new(dir: PathBuf, keep_out: Arc<dyn KeepOut>) -> Checkpoints {
        Checkpoints {
            dir,
            keep_out: Some(keep_out),
            judged: Default::default(),
            wait: TAKE_WITHIN,
            #[cfg(test)]
            before_ref: None,
        }
    }

    /// One of a test, which keeps nothing out. No product build has it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unguarded(dir: PathBuf) -> Checkpoints {
        Checkpoints {
            dir,
            keep_out: None,
            judged: Default::default(),
            wait: TAKE_WITHIN,
            #[cfg(test)]
            before_ref: None,
        }
    }
}

impl std::ops::Deref for Checkpoints {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.dir
    }
}

impl AsRef<Path> for Checkpoints {
    fn as_ref(&self) -> &Path {
        &self.dir
    }
}

impl std::fmt::Debug for Checkpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Checkpoints").field(&self.dir).finish()
    }
}

/// The same folder.
impl PartialEq for Checkpoints {
    fn eq(&self, other: &Checkpoints) -> bool {
        self.dir == other.dir
    }
}
impl Eq for Checkpoints {}
/// A tree of WORKTREE, kept as `refs/drgnx/s/<SID>/<SEQ>` in its shadow repository under ROOT; answers the tree id.
/// EXTRA are more paths to leave out (relative to the worktree).  Blocking: callers run it off the async threads.
pub fn take(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    sid: &str,
    seq: u64,
    extra: &[String],
) -> villa::Result<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, sid, extra)?;
    let name = format!("refs/drgnx/s/{}/{seq}", safe(sid));
    hold_ref(b, root, &repo, &name, &tree, held)?;
    Ok(tree)
}

/// TREE kept as the ref NAME of REPO while HELD, the claim its take was made under, still lasts: a collection between
/// the tree and its ref would remove the tree.
fn hold_ref(
    b: &saman::Blocking,
    root: &Checkpoints,
    repo: &Path,
    name: &str,
    tree: &str,
    held: eitri::claim::Claim,
) -> villa::Result<()> {
    #[cfg(test)]
    if let Some(f) = &root.before_ref {
        f(b);
    }
    #[cfg(not(test))]
    let (_root_is_read_by_tests, _) = (root, b);
    let done = git(b, repo, None, None, &["update-ref", name, tree]).map(drop);
    drop(held);
    done
}

/// TREE kept as SID's step SEQ (`refs/drgnx/s/<SID>/<SEQ>`) in WORKTREE's shadow repository under ROOT.
fn put(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    sid: &str,
    seq: u64,
    tree: &str,
) -> villa::Result<()> {
    let name = format!("refs/drgnx/s/{}/{seq}", safe(sid));
    git(
        b,
        &repo_of(root, worktree),
        None,
        None,
        &["update-ref", &name, tree],
    )
    .map(drop)
}

/// The ref that holds SID's turn tree ([`turn_tree`]) until its first step is written.
fn turn_ref(sid: &str) -> String {
    format!("refs/drgnx/turn/{}", safe(sid))
}

/// A tree of WORKTREE as it is before SID's turn reaches its agent, through an index of its own (the step writer's is
/// never shared) and held by a ref until [`put_turn_tree`] keeps it as the turn's first step, so a collection in
/// between does not remove it.
pub fn turn_tree(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    sid: &str,
) -> villa::Result<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, &format!("turn-{sid}"), &[])?;
    hold_ref(b, root, &repo, &turn_ref(sid), &tree, held)?;
    Ok(tree)
}

/// TREE (a [`turn_tree`]) kept as SID's step SEQ, and its holding ref gone.
pub fn put_turn_tree(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    sid: &str,
    seq: u64,
    tree: &str,
) -> villa::Result<()> {
    put_held(b, root, worktree, sid, seq, tree, &turn_ref(sid))
}

/// The refs that hold SID's trees taken before a write ([`write_tree_before`]), each until its step is written.
fn write_refs(sid: &str) -> String {
    format!("refs/drgnx/write/{}/", safe(sid))
}

/// A tree of WORKTREE as it is before the hub serves one of SID's agent's writes: the checkpoint of the edit steps that
/// closed before it and whose rows are not written yet.  Through an index of its own, and held by a ref until
/// [`put_write_tree`] keeps it as a step's.
pub fn write_tree_before(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    sid: &str,
) -> villa::Result<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, &format!("write-{sid}"), &[])?;
    let name = format!("{}{tree}", write_refs(sid));
    hold_ref(b, root, &repo, &name, &tree, held)?;
    Ok(tree)
}

/// TREE (a [`write_tree_before`]) kept as SID's step SEQ, and its holding ref gone.
pub fn put_write_tree(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    sid: &str,
    seq: u64,
    tree: &str,
) -> villa::Result<()> {
    put_held(
        b,
        root,
        worktree,
        sid,
        seq,
        tree,
        &format!("{}{tree}", write_refs(sid)),
    )
}

/// TREE kept as SID's step SEQ, and the ref HELD that held it until then gone.
fn put_held(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    sid: &str,
    seq: u64,
    tree: &str,
    held: &str,
) -> villa::Result<()> {
    put(b, root, worktree, sid, seq, tree)?;
    git(
        b,
        &repo_of(root, worktree),
        None,
        None,
        &["update-ref", "-d", held],
    )
    .map(drop)
}

/// A tree of WORKTREE when the user took SID's wheel, kept as `refs/drgnx/s/<SID>/wheel` (so it goes with the
/// session's other refs); answers the tree id.  Blocking.
pub fn take_held(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    sid: &str,
) -> villa::Result<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, &format!("wheel-{sid}"), &[])?;
    let name = format!("refs/drgnx/s/{}/wheel", safe(sid));
    hold_ref(b, root, &repo, &name, &tree, held)?;
    Ok(tree)
}

/// The unified diff of every file of WORKTREE from FROM_TREE to what it holds now (a tree written through an index of its
/// own, never the step writer's, kept nowhere).  Blocking.
pub fn diff_now(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    sid: &str,
    from_tree: &str,
) -> villa::Result<String> {
    let (repo, tree, _held) = write_tree(b, root, worktree, &format!("diff-{sid}"), &[])?;
    let out = git_bytes(
        b,
        &repo,
        None,
        None,
        // a path with other than ASCII letters is written as it is: who reads the headers must know the file
        &[
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-p",
            "-r",
            "--no-renames",
            from_tree,
            &tree,
        ],
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The tree of WORKTREE with the persistent index of KEY, written into its shadow repository; the repository, the tree
/// id and the claim that keeps a collection away until the caller has its ref.
fn write_tree(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    key: &str,
    extra: &[String],
) -> villa::Result<(PathBuf, String, eitri::claim::Claim)> {
    let repo = repo_of(root, worktree);
    let (tree, held) = write_tree_in(b, &repo, root, worktree, key, extra)?;
    Ok((repo, tree, held))
}

/// The claim on the indexes of a shadow repository: the takes share it, and a [`prune`] holds it alone while it collects
/// that one repository, because it removes objects that an index of a take, or a tree with no ref yet, can name. A file
/// of the repository, so it holds between processes too.
const INDEXES: &str = "indexes.lock";

/// The claim of the one prune of a checkpoints folder that runs.
const PRUNING: &str = "prune.lock";

/// How long a take waits for a collection before it gives up: the state then has no copy.
const TAKE_WITHIN: Duration = Duration::from_secs(10);

/// How long a collection waits for the takes of one repository before it leaves that one for later.
const COLLECT_WITHIN: Duration = Duration::from_secs(30);

/// The shared claim of a take on the indexes of REPO, a running collection waited for at most WITHIN
/// ([`villa::Kind::Timeout`] after that).
fn take_indexes(
    b: &saman::Blocking,
    repo: &Path,
    within: Duration,
) -> villa::Result<eitri::claim::Claim> {
    use eitri::claim::ClaimError;
    let path = repo.join(INDEXES);
    let taken = match eitri::claim::take(b, &path) {
        // a collection runs: wait until it ends
        Err(ClaimError::Busy) => eitri::claim::hold_within(b, &path, within),
        taken => taken,
    };
    taken.map_err(|e| {
        let text = format!("{}: {e}", path.display());
        match e {
            ClaimError::Busy => villa::Error::timeout(text),
            _ => villa::Error::io(text),
        }
    })
}

/// The tree of WORKTREE with the persistent index of KEY, written into the shadow repository REPO; the tree id and the
/// claim on the indexes.
fn write_tree_in(
    b: &saman::Blocking,
    repo: &Path,
    root: &Checkpoints,
    worktree: &Path,
    key: &str,
    extra: &[String],
) -> villa::Result<(String, eitri::claim::Claim)> {
    made(b, repo)?;
    let held = take_indexes(b, repo, root.wait)?;
    let index = repo.join(format!("index-{}", safe(key)));
    let new = quarantine(b, repo)?;
    let done = add_judged(b, repo, root, worktree, key, extra, (&index, &new));
    annall::done(
        eitri::fs::remove_dir_all(b, &new),
        "std::fs::remove_dir_all",
    );
    Ok((done?, held))
}

/// A new folder of REPO for what one tree adds: its objects until they are judged, and its index. Those that a stopped
/// hub left go here.
fn quarantine(b: &saman::Blocking, repo: &Path) -> villa::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mine = format!("new-{}-", std::process::id());
    let left = eitri::fs::read_dir(b, repo).into_iter().flatten().flatten();
    for e in left {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("new-") && !name.starts_with(&mine) {
            annall::done(
                eitri::fs::remove_dir_all(b, e.path()),
                "std::fs::remove_dir_all",
            );
        }
    }
    let dir = repo.join(format!("{mine}{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    annall::done(
        eitri::fs::remove_dir_all(b, &dir),
        "std::fs::remove_dir_all",
    );
    eitri::fs::create_dir_all(b, dir.join("objects"))
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    Ok(dir)
}

/// COMMAND made to write its objects into NEW's folder and to read those of REPO too.
fn quarantined<'a>(
    command: &'a mut crate::proc::Command,
    repo: &Path,
    new: &Path,
) -> &'a mut crate::proc::Command {
    command
        .env("GIT_OBJECT_DIRECTORY", new.join("objects"))
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", repo.join("objects"))
}

/// The files of WORKTREE added to a copy of INDEX, with the new objects in NEW. Only then, with each file judged, the
/// clean objects go into REPO and the copy takes the place of INDEX: so neither ever holds what was not judged.
fn add_judged(
    b: &saman::Blocking,
    repo: &Path,
    root: &Checkpoints,
    worktree: &Path,
    key: &str,
    extra: &[String],
    (index, new): (&Path, &Path),
) -> villa::Result<String> {
    // under the index's own name: a filter of the repository sees which index git reads
    let copy = new.join(index.file_name().unwrap_or(std::ffi::OsStr::new("index")));
    // a second name, not a copy: git writes an index by a rename, and the old one keeps its time, which git reads
    if eitri::fs::present(b, index) {
        eitri::fs::hard_link(b, index, &copy)
            .map_err(|e| villa::Error::io(format!("{}: {e}", index.display())))?;
    }
    // asked before git reads a file
    let kept = kept_files(b, repo, root.keep_out.as_deref(), worktree, &copy, extra)?;
    // a large file stays one object of its own, so it can be left out
    let mut add: Vec<String> = [
        "-c",
        "core.bigFileThreshold=1024g",
        "add",
        "-A",
        "--ignore-errors",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    let mut specs = vec![".".to_owned()];
    specs.extend(excludes(extra));
    if kept.is_empty() {
        add.push("--".to_owned());
        add.append(&mut specs);
    } else {
        // a file of them, for their number has no bound
        let list = repo.join(format!("kept-{}", safe(key)));
        let mut bytes = Vec::new();
        for spec in &specs {
            bytes.extend_from_slice(spec.as_bytes());
            bytes.push(0);
        }
        for path in &kept {
            bytes.extend_from_slice(b":(exclude,literal)");
            bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
            bytes.push(0);
        }
        eitri::fs::write(b, &list, &bytes)
            .map_err(|e| villa::Error::io(format!("{}: {e}", list.display())))?;
        add.push(format!("--pathspec-from-file={}", list.display()));
        add.push("--pathspec-file-nul".to_owned());
    }
    let out = quarantined(
        &mut git_command(repo, Some(worktree), Some(&copy)),
        repo,
        new,
    )
    .args(&add)
    .output(b)
    .map_err(|e| villa::Error::invalid(format!("git: {e}")))?;
    if !out.status.success() {
        return Err(villa::Error::invalid(format!(
            "git add: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    mark_no_copy(b, repo, worktree, &copy, &kept)?;
    judge(b, repo, &root.judged, worktree, &copy, new)?;
    // of the copy: git writes the index for it, so no lock beside the index itself can hold a tree up
    let tree = git(b, repo, Some(worktree), Some(&copy), &["write-tree"])?;
    if eitri::fs::present(b, &copy) {
        eitri::fs::rename(b, &copy, index)
            .map_err(|e| villa::Error::io(format!("{}: {e}", index.display())))?;
    }
    Ok(tree)
}

/// The entry of a tree for a file that it has no copy of: a commit entry that names no commit. It has no bytes, and a
/// diff of two trees shows it on its side, so a restore leaves the file alone.
const NO_COPY: &str = "0000000000000000000000000000000000000001";

/// How such an entry starts for a file with a secret inside. The rest says which bytes it had, so a change of the file
/// shows.
const SECRET: &str = "00000002";

/// Why a tree has no copy of a file that it lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoCopy {
    /// The rule of the checkouts keeps it out ([`KeepOut`]).
    KeptOut,
    /// It has a secret inside.
    Secret,
}

/// What the id of a tree's commit entry says: none when it is a commit's.
pub fn no_copy(id: &str) -> Option<NoCopy> {
    match id {
        NO_COPY => Some(NoCopy::KeptOut),
        _ if id.starts_with(SECRET) => Some(NoCopy::Secret),
        _ => None,
    }
}

/// The id of the entry of a file with a secret inside whose bytes are BYTES.
pub fn secret_entry(bytes: &[u8]) -> String {
    let mut pieces = Vec::new();
    for piece in bytes.chunks(PIECE) {
        pieces.extend_from_slice(&eitri::safe::id(piece));
    }
    entry_of(&pieces)
}

/// [`secret_entry`] of the hashes of its pieces, one after the other.
fn entry_of(pieces: &[u8]) -> String {
    let id = eitri::safe::id(pieces);
    let id: String = id.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("{SECRET}{id}")
}

/// What the blobs that were read are, by their id (a hash of their bytes, so an entry is never old): none has no secret,
/// else the id of its entry. Empty after a restart, and then filled again as trees are written.
type Judged = std::sync::Mutex<HashMap<String, Option<String>>>;

/// Judges each file of INDEX that was not judged before: one with a secret inside gets an entry with no copy. Then the
/// new objects of the clean ones go from NEW into REPO. An error: nobody knows, and nothing goes in.
fn judge(
    b: &saman::Blocking,
    repo: &Path,
    known: &Judged,
    worktree: &Path,
    index: &Path,
    new: &Path,
) -> villa::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let listed = git_bytes(
        b,
        repo,
        Some(worktree),
        Some(index),
        &["ls-files", "-s", "-z"],
    )?;
    // `<mode> <id> <stage>\t<path>`; a commit entry has no bytes
    let files: Vec<(&str, &[u8])> = listed
        .split(|c| *c == 0)
        .filter_map(|line| {
            let tab = line.iter().position(|&c| c == b'\t')?;
            let mut words = std::str::from_utf8(line.get(..tab)?).ok()?.split(' ');
            let (mode, id) = (words.next()?, words.next()?);
            (mode != "160000").then_some((id, line.get(tab + 1..)?))
        })
        .collect();
    let ask: BTreeSet<&str> = {
        let judged = saman::lock(known);
        files
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| !judged.contains_key(*id))
            .collect()
    };
    if !ask.is_empty() {
        let found = read_and_judge(b, repo, new, &ask)?;
        saman::lock(known).extend(found);
    }
    let mut marks = Vec::new();
    let mut clean = BTreeSet::new();
    {
        let judged = saman::lock(known);
        for (id, path) in &files {
            match judged.get(*id) {
                Some(None) => {
                    clean.insert(*id);
                }
                Some(Some(entry)) => marks.push((entry.clone(), std::ffi::OsStr::from_bytes(path))),
                None => return Err(villa::Error::invalid("a file of the tree is not judged")),
            }
        }
    }
    set_entries(b, repo, worktree, index, &marks)?;
    let folders = eitri::fs::read_dir(b, new.join("objects"))
        .map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))?;
    for folder in folders.flatten() {
        let head = folder.file_name();
        for file in eitri::fs::read_dir(b, folder.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let id = format!(
                "{}{}",
                head.to_string_lossy(),
                file.file_name().to_string_lossy()
            );
            if !clean.contains(id.as_str()) {
                continue;
            }
            let to = repo.join("objects").join(&head);
            eitri::fs::create_dir_all(b, &to)
                .and_then(|()| eitri::fs::rename(b, file.path(), to.join(file.file_name())))
                .map_err(|e| villa::Error::io(format!("{}: {e}", to.display())))?;
        }
    }
    Ok(())
}

/// The bytes that one piece of a blob is judged by.
const PIECE: usize = 1 << 20;
/// What two pieces share, so that a secret on the edge is whole in one of them.
const SHARED: usize = 4096;

/// How many blobs were read to be judged.
#[cfg(test)]
static READ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Each of IDS with what [`judged`] keeps of it, by one `cat-file --batch`. A blob is read in pieces, so a large one
/// does not stand whole in the memory.
fn read_and_judge(
    b: &saman::Blocking,
    repo: &Path,
    new: &Path,
    ids: &BTreeSet<&str>,
) -> villa::Result<Vec<(String, Option<String>)>> {
    use std::io::{BufRead as _, Read as _};
    let failed = |e: std::io::Error| villa::Error::io(format!("git cat-file: {e}"));
    let asked = new.join("asked");
    let lines: String = ids.iter().map(|id| format!("{id}\n")).collect();
    eitri::fs::write(b, &asked, lines.as_bytes()).map_err(failed)?;
    let input = eitri::fs::open(b, &asked).map_err(failed)?;
    let mut child = quarantined(&mut git_command(repo, None, None), repo, new)
        .args(["cat-file", "--batch"])
        .spawn(
            b,
            crate::proc::Io::file(input),
            crate::proc::Io::Pipe,
            crate::proc::Io::Null,
        )
        .map_err(failed)?;
    let out = child
        .stdout
        .take()
        .ok_or_else(|| villa::Error::internal("git cat-file has no output"))?;
    let mut out = std::io::BufReader::new(out);
    #[cfg(test)]
    READ.fetch_add(ids.len(), std::sync::atomic::Ordering::Relaxed);
    let mut found = Vec::with_capacity(ids.len());
    let mut piece = Vec::new();
    let mut head = String::new();
    for id in ids {
        head.clear();
        out.read_line(&mut head).map_err(failed)?;
        // `<id> blob <size>`, else `<id> missing`
        let size: usize = head
            .trim_end()
            .rsplit_once(" blob ")
            .and_then(|(_, size)| size.parse().ok())
            .ok_or_else(|| villa::Error::invalid(format!("git cat-file: {}", head.trim_end())))?;
        let mut left = size;
        let mut secret = false;
        // the hashes of its pieces, for the id of its entry
        let mut whole = Vec::new();
        piece.clear();
        while left > 0 {
            piece.drain(..piece.len().saturating_sub(SHARED));
            let old = piece.len();
            piece.resize(old + left.min(PIECE), 0);
            out.read_exact(&mut piece[old..]).map_err(failed)?;
            left -= piece.len() - old;
            secret |= stig::secret::content(&piece);
            whole.extend_from_slice(&eitri::safe::id(&piece[old..]));
        }
        let mut end = [0u8];
        out.read_exact(&mut end).map_err(failed)?;
        let entry = secret.then(|| entry_of(&whole));
        found.push(((*id).to_owned(), entry));
    }
    if !child.wait().map_err(failed)?.success() {
        return Err(villa::Error::invalid("git cat-file --batch failed"));
    }
    Ok(found)
}

/// The files of WORKTREE that RULE keeps out of its next tree.
fn kept_files(
    b: &saman::Blocking,
    repo: &Path,
    rule: Option<&dyn KeepOut>,
    worktree: &Path,
    index: &Path,
    extra: &[String],
) -> villa::Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let Some(rule) = rule else {
        return Ok(Vec::new());
    };
    if !rule.reaches(b, worktree)? {
        return Ok(Vec::new());
    }
    let mut args: Vec<String> = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
        ".",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    args.extend(excludes(extra));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = git_bytes(b, repo, Some(worktree), Some(index), &args)?;
    let mut paths: Vec<PathBuf> = out
        .split(|c| *c == 0)
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p)))
        .collect();
    paths.sort();
    paths.dedup();
    let kept = rule.kept_out(b, worktree, &paths)?;
    Ok(paths
        .into_iter()
        .zip(kept)
        .filter_map(|(path, kept)| kept.then_some(path))
        .collect())
}

/// Each of KEPT as INDEX has it from here: [`NO_COPY`] while the file is there, nothing when it is not.
fn mark_no_copy(
    b: &saman::Blocking,
    repo: &Path,
    worktree: &Path,
    index: &Path,
    kept: &[PathBuf],
) -> villa::Result<()> {
    let (there, gone): (Vec<&PathBuf>, Vec<&PathBuf>) = kept
        .iter()
        .partition(|p| eitri::fs::symlink_metadata(b, worktree.join(p)).is_ok());
    let there: Vec<(String, &std::ffi::OsStr)> = there
        .into_iter()
        .map(|p| (NO_COPY.to_owned(), p.as_os_str()))
        .collect();
    set_entries(b, repo, worktree, index, &there)?;
    for part in gone.chunks(256) {
        let mut args: Vec<std::ffi::OsString> =
            vec!["update-index".into(), "--force-remove".into(), "--".into()];
        args.extend(part.iter().map(|p| p.as_os_str().to_owned()));
        update_index(b, repo, worktree, index, args)?;
    }
    Ok(())
}

/// Each path of ENTRIES as a commit entry of its id in INDEX.
fn set_entries(
    b: &saman::Blocking,
    repo: &Path,
    worktree: &Path,
    index: &Path,
    entries: &[(String, &std::ffi::OsStr)],
) -> villa::Result<()> {
    // in parts: a command line has a limit
    for part in entries.chunks(256) {
        let mut args: Vec<std::ffi::OsString> =
            vec!["update-index".into(), "--add".into(), "--replace".into()];
        for (id, path) in part {
            args.push("--cacheinfo".into());
            args.push(format!("160000,{id},").into());
            if let Some(entry) = args.last_mut() {
                entry.push(path);
            }
        }
        update_index(b, repo, worktree, index, args)?;
    }
    Ok(())
}

fn update_index(
    b: &saman::Blocking,
    repo: &Path,
    worktree: &Path,
    index: &Path,
    args: Vec<std::ffi::OsString>,
) -> villa::Result<()> {
    let out = git_command(repo, Some(worktree), Some(index))
        .args(&args)
        .output(b)
        .map_err(|e| villa::Error::invalid(format!("git: {e}")))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(villa::Error::invalid(format!(
            "git update-index: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// WORKTREE's shadow repository under ROOT, made when it is missing: its path (a sent debug run's files go in).
pub fn ensure_repo(b: &saman::Blocking, root: &Path, worktree: &Path) -> villa::Result<PathBuf> {
    let repo = repo_of(root, worktree);
    made(b, &repo)?;
    Ok(repo)
}

/// The shadow repository REPO, made when it is missing: `git init` in a folder of its own beside it, then renamed into
/// place, so snapshots taken at once (a turn's and a base's, a session's first two) never init the same folder, where
/// one's template copy fails on the other's files.  A rename that loses to another's leaves that one.
fn made(b: &saman::Blocking, repo: &Path) -> villa::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if eitri::fs::present(b, repo.join("HEAD")) {
        return Ok(());
    }
    let parent = repo
        .parent()
        .ok_or_else(|| villa::Error::invalid("a shadow repository needs a folder"))?;
    eitri::fs::create_dir_all(b, parent)
        .map_err(|e| villa::Error::io(format!("{}: {e}", parent.display())))?;
    let mut name = repo.file_name().unwrap_or_default().to_owned();
    name.push(format!(
        ".init-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = parent.join(name);
    annall::done(
        eitri::fs::remove_dir_all(b, &tmp),
        "std::fs::remove_dir_all",
    );
    let done = eitri::fs::create_dir(b, &tmp)
        .map_err(|e| villa::Error::io(format!("{}: {e}", tmp.display())))
        .and_then(|()| git(b, &tmp, None, None, &["init", "--bare", "-q", "."]))
        .and_then(|_| match eitri::fs::rename(b, &tmp, repo) {
            Ok(()) => Ok(()),
            Err(_) if eitri::fs::present(b, repo.join("HEAD")) => Ok(()),
            Err(e) => Err(villa::Error::io(format!("{}: {e}", repo.display()))),
        });
    annall::done(
        eitri::fs::remove_dir_all(b, &tmp),
        "std::fs::remove_dir_all",
    );
    done
}

/// The tree of WORKTREE as it is when it is made, kept as `refs/drgnx/base/<hash>` in its shadow repository: the base
/// the interim diffs measure from (an agent's own tree never runs git for it). KEY names the index it is written
/// through (its branch or session). None when it cannot be taken.
pub fn take_base(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    key: &str,
) -> Option<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, &format!("base-{key}"), &[])
        .map_err(|e| tracing::warn!("base snapshot not taken: {e}"))
        .ok()?;
    let stem = repo.file_stem()?.to_string_lossy().into_owned();
    let name = format!("refs/drgnx/base/{stem}");
    hold_ref(b, root, &repo, &name, &tree, held).ok()?;
    Some(tree)
}

/// What one file changed against the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCount {
    pub path: String,
    pub plus: u32,
    pub minus: u32,
    /// The file is not in the base at all (a new file).
    pub untracked: bool,
}

/// The commit WORKTREE's `HEAD` names, from its ref files: `HEAD`, then the loose ref, then `packed-refs`, each read
/// through `eitri` (a link in any component and a FIFO are refused at once).  A `.git` file (a linked worktree) is
/// followed through its `gitdir:` and that folder's `commondir`.  Runs no git.  An agent writes these files, so a ref
/// name must stay under `refs/` and only a full hex object id is ever answered: a hint, checked before use.
pub fn head_of(b2: &saman::Blocking, worktree: &Path) -> Option<String> {
    resolve(b2, worktree, None)
}

/// [`head_of`] for the branch BRANCH of the repository that WORKTREE is a checkout of.
pub fn tip_of(b2: &saman::Blocking, worktree: &Path, branch: &str) -> Option<String> {
    resolve(b2, worktree, Some(&format!("refs/heads/{branch}")))
}

/// The commit that REF (none: what `HEAD` says) names in WORKTREE's ref files.
fn resolve(b2: &saman::Blocking, worktree: &Path, name: Option<&str>) -> Option<String> {
    use eitri::{Kind, open_beneath, open_path, read_regular};
    use std::os::fd::{AsFd, BorrowedFd};
    const MAX: u64 = 1 << 20;
    let text = |dir: BorrowedFd<'_>, rel: &str| -> Option<String> {
        String::from_utf8(read_regular(b2, dir, Path::new(rel), MAX).ok()?).ok()
    };
    let is_id = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let wt = rustix::fs::open(
        worktree,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    let dot = open_beneath(b2, wt.as_fd(), Path::new(".git"), Kind::Any).ok()?;
    // the folder HEAD is in, and the one the refs are in (the same unless a linked worktree)
    let (gitdir, common) = if dot.is_dir {
        (dot.fd, None)
    } else {
        let line = text(wt.as_fd(), ".git")?;
        // a relative gitdir is read from the worktree's own place: `open_path` refuses a link in any component, and
        // the folder the hub was told (`/tmp`, `/var` on macOS) may lie behind one
        let base = eitri::fs::canonicalize(b2, worktree).unwrap_or_else(|_| worktree.to_owned());
        let to = base.join(line.trim_end().strip_prefix("gitdir: ")?);
        let gitdir = open_path(b2, &to, Kind::Dir).ok()?.fd;
        let common = text(gitdir.as_fd(), "commondir")
            .and_then(|c| open_path(b2, &to.join(c.trim_end()), Kind::Dir).ok());
        (gitdir, common.map(|p| p.fd))
    };
    let refs = common.as_ref().unwrap_or(&gitdir).as_fd();
    let head = match name {
        Some(name) => format!("ref: {name}"),
        None => text(gitdir.as_fd(), "HEAD")?,
    };
    let head = head.trim_end();
    let id = match head.strip_prefix("ref: ") {
        None => head.to_string(),
        Some(name) => {
            let parts: Vec<&str> = name.split('/').collect();
            if parts.len() < 2
                || parts[0] != "refs"
                || parts
                    .iter()
                    .any(|p| p.is_empty() || *p == "." || *p == "..")
            {
                return None;
            }
            match text(refs, name) {
                Some(t) => t.trim_end().to_string(),
                None => text(refs, "packed-refs")?.lines().find_map(|l| {
                    let (sha, n) = l.split_once(' ')?;
                    (n == name).then(|| sha.to_string())
                })?,
            }
        }
    };
    is_id(&id).then_some(id)
}

/// The tree of SID's nearest snapshot at or below step SEQ in WORKTREE's shadow repository (`refs/drgnx/s/<sid>/<n>`
/// with the largest N not above SEQ); none when it has none.
pub fn tree_at(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    sid: &str,
    seq: i64,
) -> Option<String> {
    let repo = repo_of(root, worktree);
    if !eitri::fs::present(b, repo.join("HEAD")) {
        return None;
    }
    let prefix = format!("refs/drgnx/s/{}/", safe(sid));
    let out = git(
        b,
        &repo,
        None,
        None,
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    )
    .ok()?;
    out.lines()
        .filter_map(|l| {
            let (name, id) = l.split_once(' ')?;
            let n: i64 = name.strip_prefix(&prefix)?.parse().ok()?;
            (n <= seq).then(|| (n, id.to_string()))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, id)| id)
}

/// One path that differs between two trees: each side's git mode (0: not there) and the TO side's blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeChange {
    pub path: PathBuf,
    pub from_mode: u32,
    pub to_mode: u32,
    pub to_blob: Option<String>,
    /// One side holds no copy of the file ([`NoCopy`]): a restore never touches it.
    pub no_copy: bool,
    /// One side holds no copy because it has a secret inside.
    pub secret: bool,
}

impl TreeChange {
    /// Why a restore leaves a file that it has no copy of, or that it may never touch.
    pub fn why_left(&self) -> String {
        match self.secret {
            true => "a password or key inside: no copy of its text is kept".into(),
            false => "protected".into(),
        }
    }
}

/// The paths that differ between FROM and TO of WORKTREE's shadow repository, with both sides' modes
/// (`diff-tree -r -z --raw --no-renames`, in the shadow repository only: the worktree is never looked at).
/// The paths that differ between FROM and TO of WORKTREE's shadow repository, with both sides' modes
/// (`diff-tree -r -z --raw --no-renames`, in the shadow repository only: the worktree is never looked at).
pub fn changed(
    b2: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    from: &str,
    to: &str,
) -> villa::Result<Vec<TreeChange>> {
    use std::os::unix::ffi::OsStrExt;
    let repo = repo_of(root, worktree);
    let out = git_bytes(
        b2,
        &repo,
        None,
        None,
        &["diff-tree", "-r", "-z", "--raw", "--no-renames", from, to],
    )?;
    // ":<from mode> <to mode> <from blob> <to blob> <status>\0<path>\0" per path
    let mut it = out.split(|b| *b == 0);
    let mut v = Vec::new();
    while let Some(meta) = it.next() {
        if meta.is_empty() {
            continue;
        }
        let Some(path) = it.next() else {
            break;
        };
        let meta = String::from_utf8_lossy(meta);
        let f: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [from_mode, to_mode, from_blob, to_blob, _] = f[..] else {
            return Err(villa::Error::invalid(format!(
                "diff-tree: an unknown line {meta:?}"
            )));
        };
        let mode = |m: &str| u32::from_str_radix(m, 8).unwrap_or(0);
        let to_mode = mode(to_mode);
        v.push(TreeChange {
            path: PathBuf::from(std::ffi::OsStr::from_bytes(path)),
            from_mode: mode(from_mode),
            to_mode,
            to_blob: (to_mode != 0).then(|| to_blob.to_string()),
            no_copy: no_copy(from_blob).is_some() || no_copy(to_blob).is_some(),
            secret: [from_blob, to_blob]
                .iter()
                .any(|id| no_copy(id) == Some(NoCopy::Secret)),
        });
    }
    Ok(v)
}

/// What a restore did: the paths written or removed, and those left with the reason (`protected`, `gitlink`, or
/// what the write said).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub written: Vec<PathBuf>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// REL's missing folders made beneath DIR, one component at a time through `eitri` (a link in any is refused).
pub fn make_parents(
    b: &saman::Blocking,
    dir: std::os::fd::BorrowedFd<'_>,
    rel: &Path,
) -> Result<(), eitri::FsError> {
    use eitri::{FsError, Kind, open_beneath};
    use std::os::fd::AsFd;
    let Some(parent) = rel.parent() else {
        return Ok(());
    };
    let mut at = PathBuf::new();
    for c in parent.components() {
        let next = at.join(c);
        match open_beneath(b, dir, &next, Kind::Dir) {
            Ok(_) => {}
            Err(FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                let here = if at.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    at.as_path()
                };
                let base = open_beneath(b, dir, here, Kind::Dir)?;
                rustix::fs::mkdirat(
                    base.fd.as_fd(),
                    c.as_os_str(),
                    rustix::fs::Mode::from_raw_mode(0o755),
                )
                .map_err(FsError::from)?;
            }
            Err(e) => return Err(e),
        }
        at = next;
    }
    Ok(())
}

/// What TARGET holds now, written as a tree into SOURCE's shadow repository under ROOT (an index of TARGET's own; git
/// runs in the shadow repository only, with TARGET as its work tree), less the secret files and EXTRA. The newest one of
/// a TARGET is held by `refs/drgnx/now/<target>`, so a collection does not remove it while its caller reads it.
pub fn tree_now(
    b: &saman::Blocking,
    root: &Checkpoints,
    source: &Path,
    target: &Path,
    extra: &[String],
) -> villa::Result<String> {
    let key = repo_of(Path::new(""), target)
        .to_string_lossy()
        .trim_end_matches(".git")
        .to_string();
    let repo = repo_of(root, source);
    let (tree, held) = write_tree_in(b, &repo, root, target, &format!("restore-{key}"), extra)?;
    let name = format!("refs/drgnx/now/{key}");
    hold_ref(b, root, &repo, &name, &tree, held)?;
    Ok(tree)
}

/// TREE kept as the ref NAME (`refs/drgnx/…`) of WORKTREE's shadow repository under ROOT, so it is never pruned.
pub fn keep(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    name: &str,
    tree: &str,
) -> villa::Result<()> {
    git(
        b,
        &repo_of(root, worktree),
        None,
        None,
        &["update-ref", name, tree],
    )
    .map(drop)
}

/// A tree of WORKTREE written through the persistent index of KEY and kept as the ref NAME (`refs/drgnx/…`) of its
/// shadow repository under ROOT, so it is never pruned (a debug run's launch snapshot); answers the tree id. Blocking.
pub fn take_kept(
    b: &saman::Blocking,
    root: &Checkpoints,
    worktree: &Path,
    key: &str,
    name: &str,
) -> villa::Result<String> {
    let (repo, tree, held) = write_tree(b, root, worktree, key, &[])?;
    hold_ref(b, root, &repo, name, &tree, held)?;
    Ok(tree)
}

/// The ref NAME of WORKTREE's shadow repository under ROOT gone (its tree is collected with the next prune). Blocking.
pub fn drop_kept(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    name: &str,
) -> villa::Result<()> {
    git(
        b,
        &repo_of(root, worktree),
        None,
        None,
        &["update-ref", "-d", name],
    )
    .map(drop)
}

/// What [`restore_into`] restores: the tree TO, ONLY those paths (none: all), EXTRA (the secret paths the snapshots
/// left out) and RESTORABLE, the rule for the paths a restore may touch (the hub passes `history::tree::restorable`).
pub struct Restore<'a> {
    pub to: &'a str,
    pub only: Option<&'a [PathBuf]>,
    pub extra: &'a [String],
    pub restorable: &'a dyn Fn(&Path) -> bool,
}

/// TARGET made equal to WHAT's tree of SOURCE's shadow repository under ROOT (only WHAT's paths, when it names
/// some), by mode: a regular file through `eitri::write_regular` with its mode, a link (`120000`) through
/// `eitri::symlink_beneath` with its target as bytes, a path the tree lacks through `eitri::remove_beneath`; a gitlink
/// (`160000`) is skipped and listed, and so is every path WHAT's `restorable` refuses.  What TARGET holds now is first
/// written as a tree into the same shadow repository (git runs there only, with TARGET as its work tree, as a snapshot
/// does).  Nothing is chmodded through a path; a write that fails is listed, not fatal.
pub fn restore_into(
    b2: &saman::Blocking,
    root: &Checkpoints,
    source: &Path,
    target: &Path,
    what: &Restore<'_>,
) -> villa::Result<Restored> {
    use std::os::fd::AsFd;
    let Restore {
        to,
        only,
        extra,
        restorable,
    } = *what;
    let repo = repo_of(root, source);
    let now = tree_now(b2, root, source, target, extra)?;
    let changes = changed(b2, root, source, &now, to)?;
    let dir = rustix::fs::open(
        target,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| villa::Error::io(format!("{}: {e}", target.display())))?;
    let dir = dir.as_fd();
    let mut r = Restored::default();
    for c in changes {
        if only.is_some_and(|o| !o.contains(&c.path)) {
            continue;
        }
        if c.no_copy || !restorable(&c.path) {
            r.skipped.push((c.path.clone(), c.why_left()));
            continue;
        }
        let bytes = || -> Result<Vec<u8>, eitri::FsError> {
            let blob = c.to_blob.as_deref().unwrap_or_default();
            git_bytes(b2, &repo, None, None, &["cat-file", "blob", blob])
                .map_err(|e| eitri::FsError::Io(std::io::Error::other(e)))
        };
        let done = match c.to_mode {
            0 => eitri::remove_beneath(b2, dir, &c.path),
            0o100644 | 0o100755 => bytes().and_then(|body| {
                make_parents(b2, dir, &c.path)?;
                eitri::write_regular(b2, dir, &c.path, &body, c.to_mode & 0o777)
            }),
            0o120000 => bytes().and_then(|body| {
                make_parents(b2, dir, &c.path)?;
                eitri::symlink_beneath(b2, dir, &c.path, &body)
            }),
            0o160000 => {
                r.skipped.push((c.path, "gitlink".into()));
                continue;
            }
            m => {
                r.skipped.push((c.path, format!("mode {m:o}")));
                continue;
            }
        };
        match done {
            Ok(()) => r.written.push(c.path),
            Err(e) => r.skipped.push((c.path, e.to_string())),
        }
    }
    Ok(r)
}

/// Every index of REPO goes: after a collection one can name objects that are gone, and then `git add` does not read
/// an unchanged file again and no tree of that index is written any more. An index only saves work; the next take
/// makes it.
fn drop_indexes(b: &saman::Blocking, repo: &Path) {
    let entries = eitri::fs::read_dir(b, repo).into_iter().flatten().flatten();
    for entry in entries {
        if entry.file_name().to_string_lossy().starts_with("index-") {
            annall::done(
                eitri::fs::remove_file(b, entry.path()),
                "std::fs::remove_file",
            );
        }
    }
}

/// Bring REPOS (the shadow repositories of one checkpoints folder) under CAP bytes: the refs of FINISHED sessions
/// (oldest first) go one session at a time, then the repositories are collected (`git gc --prune=now`), one at a time.  A
/// running session's refs are never removed: over the cap with no finished session left answers [`Pruned::Stop`].  While
/// another prune of the folder runs, and while a repository stays busy, nothing is decided ([`Pruned::Fits`]): the next
/// edit asks again.
pub fn prune(
    b: &saman::Blocking,
    sizes: &mut Sizes,
    repos: &[PathBuf],
    cap: u64,
    finished: &[String],
) -> Pruned {
    prune_sized(
        b,
        sizes,
        repos,
        (cap, finished),
        COLLECT_WITHIN,
        &mut |at| {
            if let PruneAt::Collecting(repo) = at {
                tracing::debug!("collecting checkpoints {}", repo.display());
            }
        },
    )
}

/// [`prune_sized`] with nothing measured before.
#[cfg(test)]
fn prune_in(
    b: &saman::Blocking,
    repos: &[PathBuf],
    limits: (u64, &[String]),
    within: Duration,
    at: &mut dyn FnMut(PruneAt<'_>),
) -> Pruned {
    prune_sized(b, &mut Sizes::default(), repos, limits, within, at)
}

/// Where a prune is, for a test that forces an order.
enum PruneAt<'a> {
    /// Over the cap, before the claim of the prune.
    Measured,
    /// Collecting REPO, with its claim held.
    Collecting(&'a Path),
}

/// The collection of REPOS, each under its own claim, waited for at most WITHIN; false when one was left out.
fn collect(
    b: &saman::Blocking,
    repos: &[PathBuf],
    within: Duration,
    at: &mut dyn FnMut(PruneAt<'_>),
) -> bool {
    let mut all = true;
    // a repository that is not there has no index and no objects
    for repo in repos.iter().filter(|r| eitri::fs::present(b, r)) {
        match eitri::claim::hold_within(b, &repo.join(INDEXES), within) {
            Ok(_alone) => {
                at(PruneAt::Collecting(repo));
                annall::done(
                    git(b, repo, None, None, &["gc", "-q", "--prune=now"]),
                    "git",
                );
                drop_indexes(b, repo);
            }
            Err(e) => {
                tracing::warn!("checkpoints {} not collected: {e}", repo.display());
                all = false;
            }
        }
    }
    all
}

fn prune_sized(
    b: &saman::Blocking,
    sizes: &mut Sizes,
    repos: &[PathBuf],
    (cap, finished): (u64, &[String]),
    within: Duration,
    at: &mut dyn FnMut(PruneAt<'_>),
) -> Pruned {
    if sizes.of(b, repos) <= cap {
        return Pruned::Fits;
    }
    at(PruneAt::Measured);
    let Some(folder) = repos.first().and_then(|r| r.parent()) else {
        return Pruned::Fits;
    };
    let Ok(_only) = eitri::claim::take_alone(b, &folder.join(PRUNING)) else {
        return Pruned::Fits;
    };
    // the size is read again with the claim: an earlier prune may have made room since
    if sizes.of(b, repos) <= cap {
        return Pruned::Fits;
    }
    let mut gone = Vec::new();
    for sid in finished {
        let prefix = format!("refs/drgnx/s/{}/", safe(sid));
        let mut any = false;
        for repo in repos {
            let Ok(refs) = git(
                b,
                repo,
                None,
                None,
                &["for-each-ref", "--format=%(refname)", &prefix],
            ) else {
                continue;
            };
            for r in refs.lines().filter(|l| !l.is_empty()) {
                any |= git(b, repo, None, None, &["update-ref", "-d", r]).is_ok();
            }
            annall::done(
                git(b, repo, None, None, &["update-ref", "-d", &turn_ref(sid)]),
                "git",
            );
            if let Ok(held) = git(
                b,
                repo,
                None,
                None,
                &["for-each-ref", "--format=%(refname)", &write_refs(sid)],
            ) {
                for r in held.lines().filter(|l| !l.is_empty()) {
                    annall::done(git(b, repo, None, None, &["update-ref", "-d", r]), "git");
                }
            }
            annall::done(
                eitri::fs::remove_file(b, repo.join(format!("index-{}", safe(sid)))),
                "std::fs::remove_file",
            );
            for key in [
                format!("turn-{sid}"),
                format!("write-{sid}"),
                format!("wheel-{sid}"),
                format!("diff-{sid}"),
            ] {
                annall::done(
                    eitri::fs::remove_file(b, repo.join(format!("index-{}", safe(&key)))),
                    "std::fs::remove_file",
                );
            }
        }
        if !any {
            continue;
        }
        gone.push(sid.clone());
        // one that is left out keeps its space: no more sessions go for it now
        let all = collect(b, repos, within, at);
        if !all || sizes.of(b, repos) <= cap {
            return Pruned::Freed(gone);
        }
    }
    if !gone.is_empty() {
        return Pruned::Stop;
    }
    // what an earlier prune removed and could not collect
    if !collect(b, repos, within, at) || sizes.of(b, repos) <= cap {
        Pruned::Fits
    } else {
        Pruned::Stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes git cannot compress much.
    fn noise(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn listing(b: &saman::Blocking, repo: &Path, tree: &str) -> Vec<String> {
        git(b, repo, None, None, &["ls-tree", "-r", "--name-only", tree])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn timeline_snapshot_after_an_edit() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "one").unwrap();
            let t1 = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "two").unwrap();
            let t2 = take(b, &root, &wt, "s1", 2, &[]).unwrap();
            assert_ne!(t1, t2);
            let repo = repo_of(&root, &wt);
            assert_eq!(
                git(b, &repo, None, None, &["rev-parse", "refs/drgnx/s/s1/1"]).unwrap(),
                t1
            );
            assert_eq!(
                git(b, &repo, None, None, &["rev-parse", "refs/drgnx/s/s1/2"]).unwrap(),
                t2
            );
            assert_eq!(listing(b, &repo, &t2), ["a.txt"]);
            // the same content again is the same tree
            assert_eq!(take(b, &root, &wt, "s1", 3, &[]).unwrap(), t2);
        })
        .unwrap();
    }

    /// Snapshots taken at once into a shadow repository that does not exist yet (a turn's and a base's, the session's
    /// first two) all make it: one `git init` each in the same folder failed on the other's template files.
    #[test]
    fn snapshots_taken_at_once_all_make_the_shadow_repository() {
        saman::entry(|b| {
            for round in 0..6 {
                let d = tempfile::tempdir().unwrap();
                let (root, wt) = (
                    Checkpoints::unguarded(d.path().join("cp")),
                    d.path().join("wt"),
                );
                eitri::fs::create_dir_all(b, &wt).unwrap();
                eitri::fs::write(b, wt.join("a.txt"), "one").unwrap();
                let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
                let takers: Vec<_> = (0..8)
                    .map(|i| {
                        let (root, wt, barrier) = (root.clone(), wt.clone(), barrier.clone());
                        saman::spawn_thread("ratatoskr:snapshot", move |b| {
                            barrier.wait();
                            write_tree(b, &root, &wt, &format!("k{i}"), &[]).map(|(_, t, _)| t)
                        })
                        .unwrap()
                    })
                    .collect();
                let trees: Vec<String> = takers
                    .into_iter()
                    .map(|t| {
                        saman::join(b, t)
                            .unwrap()
                            .unwrap_or_else(|e| panic!("round {round}: {e}"))
                    })
                    .collect();
                assert!(trees.windows(2).all(|w| w[0] == w[1]), "{trees:?}");
            }
        })
        .unwrap();
    }

    /// Pattern D: the base is kept as a ref of its own.
    #[test]
    fn the_base_is_a_ref_of_its_own() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "one\n").unwrap();
            let base = take_base(b, &root, &wt, "job/1-1").unwrap();
            // the base is kept as a ref of its own, which a prune leaves alone
            let repo = repo_of(&root, &wt);
            let stem = repo.file_stem().unwrap().to_string_lossy().into_owned();
            assert_eq!(
                git(
                    b,
                    &repo,
                    None,
                    None,
                    &["rev-parse", &format!("refs/drgnx/base/{stem}")]
                )
                .unwrap(),
                base
            );
        })
        .unwrap();
    }

    #[test]
    fn timeline_snapshot_skips_secret_files() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, wt.join("sub")).unwrap();
            for f in [
                "a.txt",
                ".env",
                "sub/.env",
                "sub/.npmrc",
                "secrets.env",
                "x.pem",
                "keep/own-secret.txt",
            ] {
                let p = wt.join(f);
                eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                eitri::fs::write(b, p, "x").unwrap();
            }
            let t = take(b, &root, &wt, "s1", 1, &["keep/own-secret.txt".into()]).unwrap();
            assert_eq!(listing(b, &repo_of(&root, &wt), &t), ["a.txt"]);
        })
        .unwrap();
    }

    /// The snapshot leaves out by git's globs just what the one list names, also at the edges of its two exceptions.
    #[test]
    fn the_snapshot_and_the_one_list_of_secret_names_agree() {
        let mut names: Vec<String> = [
            "a.txt",
            "A.PEM",
            "x.Env",
            ".env.x",
            "envx",
            "credentials",
            "auth.json",
            "credentials.json",
            // a project's own data of such a name, and the settings of a tool
            "locales/en/auth.json",
            "app/credentials.json",
            ".config/composer/auth.json",
            "a/.tool/b/credentials.json",
            ".env.example",
            "app/.env.sample",
            ".env.template",
            ".env.dist",
            ".env.dis",
            ".env.distx",
            ".env.examples",
            ".env.local.example",
            // a folder of such a name, and the source and the example beside it
            "src/credentials/mod.rs",
            "web/auth.json/a.ts",
            "lib/credentials.json/one",
            "src/credentials.rs",
            "auth.json.example",
            "dist/a.tar.gz.asc",
            "n/etc/npmrc",
            "myetc/npmrc",
            ".ssh/known",
            "ssh/known",
            "id_rsa",
            "id_rsa.pub",
            "id_rsa_b",
            "id_rsa.pu",
            "id_rsa.puc",
            "id_rsa.xub",
            "id_dsa-cert.pub",
            "id_ecdsa.old",
        ]
        .map(str::to_string)
        .to_vec();
        for stem in ["netrc", "a.authinfo", "_netrc", "xnetrc", "netrc_netrc"] {
            for end in [
                "", "~", "~1", ".", ".e", ".el", ".elc", ".elx", ".elcx", ".py", ".pyc", ".p",
                ".js", ".ts", ".rb", ".rs", ".r", ".go", ".g", ".c", ".h", ".md", ".mdx", ".m",
                ".org", ".or", ".bak", ".py.bak", "x", "-1",
            ] {
                names.push(format!("d/{stem}{end}"));
            }
        }
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            for f in &names {
                let p = wt.join(f);
                eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                eitri::fs::write(b, p, "x").unwrap();
            }
            let t = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            let mut kept: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|n| !stig::secret::named(n))
                .collect();
            kept.sort_unstable();
            let mut listed = listing(b, &repo_of(&root, &wt), &t);
            listed.sort_unstable();
            assert_eq!(listed, kept);
        })
        .unwrap();
    }

    #[test]
    fn a_prune_leaves_no_index_of_objects_that_are_gone() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a"), "one").unwrap();
            // older than any index, so git takes the index's word for the file
            eitri::fs::open(b, wt.join("a"))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
                .unwrap();
            take(b, &root, &wt, "old", 1, &[]).unwrap();
            // a tree that no ref holds: only the index names it
            write_tree(b, &root, &wt, "ops", &[]).unwrap();
            let repos = vec![repo_of(&root, &wt)];
            prune(b, &repos, 0, &["old".into()]);
            eitri::fs::write(b, wt.join("c"), "two").unwrap();
            let (repo, tree, _held) = write_tree(b, &root, &wt, "ops", &[]).unwrap();
            assert_eq!(listing(b, &repo, &tree), ["a", "c"]);
        })
        .unwrap();
    }

    /// [`super::prune`] with nothing measured before.
    fn prune(b: &saman::Blocking, repos: &[PathBuf], cap: u64, finished: &[String]) -> Pruned {
        super::prune(b, &mut Sizes::default(), repos, cap, finished)
    }

    /// A checkpoints folder under D with one step of each of SIDS, each with 60 000 bytes of its own, in a worktree per
    /// sid; the repositories in the order of SIDS.
    fn folder_of(b: &saman::Blocking, d: &Path, sids: &[&str]) -> (Checkpoints, Vec<PathBuf>) {
        let root = Checkpoints::unguarded(d.join("cp"));
        let repos = sids
            .iter()
            .enumerate()
            .map(|(i, sid)| {
                let wt = d.join(sid);
                eitri::fs::create_dir_all(b, &wt).unwrap();
                eitri::fs::write(b, wt.join("big"), noise(11 + i as u64, 60_000)).unwrap();
                take(b, &root, &wt, sid, 1, &[]).unwrap();
                repo_of(&root, &wt)
            })
            .collect();
        (root, repos)
    }

    /// Pattern D: a prune that measured before another one made room measures again, and does not stop the snapshots.
    #[test]
    fn a_prune_that_another_one_overtook_measures_again() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (_root, repos) = folder_of(b, d.path(), &["old"]);
            let (cap, finished) = (size(b, &repos) - 30_000, vec!["old".to_string()]);
            let mut first = None;
            let second = prune_in(b, &repos, (cap, &finished), Duration::ZERO, &mut |at| {
                if matches!(at, PruneAt::Measured) {
                    first = Some(prune(b, &repos, cap, &finished));
                }
            });
            assert_eq!(first, Some(Pruned::Freed(vec!["old".into()])));
            assert_eq!(second, Pruned::Fits);
        })
        .unwrap();
    }

    /// Pattern D: a prune that meets a running one decides nothing.
    #[test]
    fn a_second_prune_decides_nothing_while_one_runs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, repos) = folder_of(b, d.path(), &["live"]);
            let _running = eitri::claim::take_alone(b, &root.join(PRUNING)).unwrap();
            assert_eq!(prune(b, &repos, 1_000, &[]), Pruned::Fits);
        })
        .unwrap();
    }

    /// A measure after a change looks at the files of the changed folder only, not at every object again.
    #[test]
    fn a_second_measure_looks_only_at_what_changed() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let folders: Vec<PathBuf> = (0..20).map(|i| d.path().join(format!("{i:02}"))).collect();
            for f in &folders {
                eitri::fs::create_dir_all(b, f).unwrap();
                for n in 0..50 {
                    eitri::fs::write(b, f.join(format!("o{n}")), b"1234").unwrap();
                }
            }
            let repos = [d.path().to_path_buf()];
            let mut sizes = Sizes::default();
            assert_eq!(sizes.of(b, &repos), 4_000);
            assert_eq!(sizes.looked(), 1_000);
            assert_eq!(sizes.of(b, &repos), 4_000);
            assert_eq!(sizes.looked(), 1_000, "nothing changed");
            eitri::fs::write(b, folders[3].join("new"), b"12345678").unwrap();
            assert_eq!(sizes.of(b, &repos), 4_008);
            assert_eq!(sizes.looked(), 1_051, "one folder was listed again");
            eitri::fs::remove_file(b, folders[3].join("new")).unwrap();
            assert_eq!(sizes.of(b, &repos), 4_000);
        })
        .unwrap();
    }

    /// Pattern D: a collection holds the claim of its own repository only, so a take of another one goes on.
    #[test]
    fn a_collection_holds_one_repository_at_a_time() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (_root, repos) = folder_of(b, d.path(), &["one", "two"]);
            let mut seen = 0;
            prune_in(b, &repos, (0, &[]), Duration::ZERO, &mut |at| {
                if let PruneAt::Collecting(repo) = at {
                    seen += 1;
                    for other in repos.iter().filter(|r| *r != repo) {
                        take_indexes(b, other, COLLECT_WITHIN).unwrap();
                    }
                    let busy = take_indexes(b, repo, Duration::ZERO).unwrap_err();
                    assert_eq!(busy.kind(), villa::Kind::Timeout);
                }
            });
            assert_eq!(seen, 2);
        })
        .unwrap();
    }

    /// Pattern D: a repository that a take holds past the wait is left for later: the snapshots do not stop for it.
    #[test]
    fn a_busy_repository_stops_no_snapshots() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (_root, repos) = folder_of(b, d.path(), &["old"]);
            let taking = take_indexes(b, &repos[0], Duration::ZERO).unwrap();
            let finished = vec!["old".to_string()];
            let left = prune_in(b, &repos, (0, &finished), Duration::ZERO, &mut |_| ());
            assert_eq!(left, Pruned::Freed(vec!["old".into()]));
            // its refs are gone, its objects are not: the next prune still finds it busy and decides nothing
            let again = prune_in(b, &repos, (1_000, &finished), Duration::ZERO, &mut |_| ());
            assert_eq!(again, Pruned::Fits);
            drop(taking);
            // (the waiters of the two waits above let the claim go as soon as they get it)
            let after = prune_in(b, &repos, (30_000, &finished), COLLECT_WITHIN, &mut |_| ());
            assert_eq!(after, Pruned::Fits);
            assert!(size(b, &repos) <= 30_000);
        })
        .unwrap();
    }

    /// Pattern D: a collection that runs between a take's tree and its ref cannot remove the tree.
    #[test]
    fn a_collection_before_the_ref_removes_nothing() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let wt = d.path().join("wt");
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a"), "one").unwrap();
            let mut root = Checkpoints::unguarded(d.path().join("cp"));
            let repo = repo_of(&root, &wt);
            let at = repo.clone();
            root.before_ref = Some(Arc::new(move |b: &saman::Blocking| {
                collect(b, std::slice::from_ref(&at), Duration::ZERO, &mut |_| ());
            }));
            let turn = turn_tree(b, &root, &wt, "s1").unwrap();
            eitri::fs::write(b, wt.join("a"), "two").unwrap();
            let step = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::write(b, wt.join("a"), "three").unwrap();
            let write = write_tree_before(b, &root, &wt, "s1").unwrap();
            eitri::fs::write(b, wt.join("a"), "four").unwrap();
            let held = take_held(b, &root, &wt, "s1").unwrap();
            for tree in [turn, step, write, held] {
                assert_eq!(listing(b, &repo, &tree), ["a"]);
            }
        })
        .unwrap();
    }

    /// Pattern D: a take that a collection keeps out past its wait answers a timeout.
    #[test]
    fn a_take_that_waits_too_long_says_so() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, repos) = folder_of(b, d.path(), &["s1"]);
            let _collecting = eitri::claim::take_alone(b, &repos[0].join(INDEXES)).unwrap();
            let root = root.waiting(Duration::ZERO);
            let e = take(b, &root, &d.path().join("s1"), "s1", 2, &[]).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Timeout);
        })
        .unwrap();
    }

    #[test]
    fn timeline_cap_prunes_finished_first() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("big"), noise(1, 60_000)).unwrap();
            take(b, &root, &wt, "old", 1, &[]).unwrap();
            eitri::fs::write(b, wt.join("big"), noise(2, 60_000)).unwrap();
            take(b, &root, &wt, "live", 1, &[]).unwrap();
            let repos = vec![repo_of(&root, &wt)];
            let before = size(b, &repos);
            assert_eq!(prune(b, &repos, before, &["old".into()]), Pruned::Fits);
            assert_eq!(
                prune(b, &repos, before - 30_000, &["old".into()]),
                Pruned::Freed(vec!["old".into()])
            );
            assert!(size(b, &repos) < before - 30_000);
            let refs = git(
                b,
                &repos[0],
                None,
                None,
                &["for-each-ref", "--format=%(refname)"],
            )
            .unwrap();
            assert_eq!(refs, "refs/drgnx/s/live/1");
        })
        .unwrap();
    }

    /// Plain git in DIR, for the fixtures only (never the code under test), with no outside config.
    fn fixture_git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .output(b)
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository at DIR with one commit on `main`; the commit's id.
    fn repo_with_a_commit(b: &saman::Blocking, dir: &Path) -> String {
        eitri::fs::create_dir_all(b, dir).unwrap();
        fixture_git(b, dir, &["init", "-q", "."]);
        eitri::fs::write(b, dir.join("a.txt"), "one\n").unwrap();
        fixture_git(b, dir, &["add", "a.txt"]);
        fixture_git(b, dir, &["commit", "-q", "-m", "one"]);
        fixture_git(b, dir, &["rev-parse", "HEAD"])
    }

    fn mkfifo(p: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    /// Pattern D: the branch's loose ref, then (after `pack-refs`) `packed-refs`, a newer loose ref over a packed one,
    /// then a detached `HEAD`; no repository answers None.
    #[test]
    fn head_of_reads_loose_and_packed_refs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let wt = d.path().join("wt");
            let one = repo_with_a_commit(b, &wt);
            assert!(eitri::fs::is_file(b, wt.join(".git/refs/heads/main")));
            assert_eq!(head_of(b, &wt).as_deref(), Some(one.as_str()));
            fixture_git(b, &wt, &["pack-refs", "--all"]);
            assert!(
                !eitri::fs::present(b, wt.join(".git/refs/heads/main")),
                "the ref is packed"
            );
            assert_eq!(head_of(b, &wt).as_deref(), Some(one.as_str()));
            eitri::fs::write(b, wt.join("a.txt"), "two\n").unwrap();
            fixture_git(b, &wt, &["commit", "-q", "-am", "two"]);
            let two = fixture_git(b, &wt, &["rev-parse", "HEAD"]);
            assert_eq!(head_of(b, &wt).as_deref(), Some(two.as_str()));
            fixture_git(b, &wt, &["checkout", "-q", "--detach", &one]);
            assert_eq!(head_of(b, &wt).as_deref(), Some(one.as_str()));
            assert_eq!(head_of(b, &d.path().join("none")), None);
        })
        .unwrap();
    }

    /// The variable that makes [`head_of_in_a_child_without_path`] read a worktree.
    const CHILD: &str = "DRGNX_TEST_HEAD_OF_IN";

    /// Pattern D: the read runs in a child of this test binary whose PATH is empty, so no git could be found, and still
    /// answers the commit.
    #[test]
    fn head_of_never_runs_git() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let wt = d.path().join("wt");
            let one = repo_with_a_commit(b, &wt);
            let out = crate::proc::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "snapshot::tests::head_of_in_a_child_without_path",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("PATH", "")
                .env(CHILD, &wt)
                .output(b)
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "{stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(stdout.contains(&format!("head={one}\n")), "{stdout}");
        })
        .unwrap();
    }

    /// Pattern D: [`head_of_never_runs_git`]'s child; on its own it has nothing to read.
    #[test]
    fn head_of_in_a_child_without_path() {
        saman::entry(|b| {
            if let Some(wt) = stig::var_os(CHILD) {
                assert_eq!(stig::var_os("PATH").unwrap_or_default(), "");
                annall::out_line(&format!(
                    "head={}",
                    head_of(b, Path::new(&wt)).unwrap_or_default()
                ));
            }
        })
        .unwrap();
    }

    /// Pattern D with a hang guard (a pass never waits): `.git` as a link to a good repository's, `HEAD` as a link to a
    /// good `HEAD`, the branch's loose ref as a link, and `HEAD` as a FIFO all answer None, the FIFO at once.
    #[test]
    fn head_of_refuses_a_link_and_a_fifo() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let good = d.path().join("good");
            let one = repo_with_a_commit(b, &good);
            assert_eq!(
                head_of(b, &good).as_deref(),
                Some(one.as_str()),
                "the control"
            );
            let linked = d.path().join("linked");
            eitri::fs::create_dir_all(b, &linked).unwrap();
            eitri::fs::symlink(b, good.join(".git"), linked.join(".git")).unwrap();
            assert_eq!(head_of(b, &linked), None, ".git a link");
            let wt = d.path().join("wt");
            repo_with_a_commit(b, &wt);
            eitri::fs::remove_file(b, wt.join(".git/HEAD")).unwrap();
            eitri::fs::symlink(b, good.join(".git/HEAD"), wt.join(".git/HEAD")).unwrap();
            assert_eq!(head_of(b, &wt), None, "HEAD a link");
            eitri::fs::remove_file(b, wt.join(".git/HEAD")).unwrap();
            eitri::fs::write(b, wt.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
            eitri::fs::remove_file(b, wt.join(".git/refs/heads/main")).unwrap();
            eitri::fs::symlink(
                b,
                good.join(".git/refs/heads/main"),
                wt.join(".git/refs/heads/main"),
            )
            .unwrap();
            assert_eq!(head_of(b, &wt), None, "the loose ref a link");
            eitri::fs::remove_file(b, wt.join(".git/HEAD")).unwrap();
            mkfifo(&wt.join(".git/HEAD"));
            let (tx, rx) = std::sync::mpsc::channel();
            let p = wt.clone();
            saman::spawn_thread("ratatoskr:snapshot", move |b| {
                tx.send(head_of(b, &p)).unwrap()
            })
            .unwrap();
            let got = saman::recv_timeout(b, &rx, std::time::Duration::from_secs(60))
                .expect("a FIFO at HEAD blocked the read");
            assert_eq!(got, None);
        })
        .unwrap();
    }

    /// Pattern D: a linked worktree's `.git` file is followed to its folder in the main repository: `HEAD` is read
    /// there and the branch's ref in the common folder, loose and then packed.
    #[test]
    fn head_of_reads_a_linked_worktree() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            // git records the real path (`/private/var` on macOS), so the fixture lives there too
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            let (main, wt) = (root.join("main"), root.join("wt"));
            let one = repo_with_a_commit(b, &main);
            fixture_git(
                b,
                &main,
                &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
            );
            assert!(eitri::fs::is_file(b, wt.join(".git")));
            eitri::fs::write(b, wt.join("b.txt"), "b\n").unwrap();
            fixture_git(b, &wt, &["add", "b.txt"]);
            fixture_git(b, &wt, &["commit", "-q", "-m", "b"]);
            let feat = fixture_git(b, &wt, &["rev-parse", "HEAD"]);
            assert_ne!(feat, one);
            assert_eq!(head_of(b, &wt).as_deref(), Some(feat.as_str()));
            assert_eq!(head_of(b, &main).as_deref(), Some(one.as_str()));
            fixture_git(b, &main, &["pack-refs", "--all"]);
            assert_eq!(head_of(b, &wt).as_deref(), Some(feat.as_str()));
        })
        .unwrap();
    }

    /// Pattern D: a worktree reached through a link (`/tmp` is `/private/tmp` on macOS) with a relative `gitdir` is
    /// still read: the link is in the path the hub was given, not in the `.git` file.
    #[test]
    fn head_of_reads_a_linked_worktree_given_through_a_link() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (main, wt) = (d.path().join("main"), d.path().join("real/wt"));
            eitri::fs::create_dir_all(b, wt.parent().unwrap()).unwrap();
            let one = repo_with_a_commit(b, &main);
            fixture_git(
                b,
                &main,
                &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
            );
            let rel = eitri::fs::canonicalize(b, &main)
                .unwrap()
                .join(".git/worktrees/wt");
            let up = pathdiff(&rel, &eitri::fs::canonicalize(b, &wt).unwrap());
            eitri::fs::write(b, wt.join(".git"), format!("gitdir: {up}\n")).unwrap();
            let link = d.path().join("link");
            eitri::fs::symlink(b, d.path().join("real"), &link).unwrap();
            assert_eq!(head_of(b, &link.join("wt")).as_deref(), Some(one.as_str()));
        })
        .unwrap();
    }

    /// `to` as a path relative to the folder `from`, both canonical.
    fn pathdiff(to: &Path, from: &Path) -> String {
        let (t, f): (Vec<_>, Vec<_>) = (
            to.components().collect::<Vec<_>>(),
            from.components().collect::<Vec<_>>(),
        );
        let n = t.iter().zip(&f).take_while(|(a, b)| a == b).count();
        let mut out: Vec<String> = f[n..].iter().map(|_| "..".to_owned()).collect();
        out.extend(
            t[n..]
                .iter()
                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
        );
        out.join("/")
    }

    /// Pattern D: what an agent points these files at never reaches the record: `.git` naming a text file or a folder
    /// whose `HEAD` is text, `HEAD` naming a file outside `refs/` or through `..`, and a ref file holding text.
    #[test]
    fn head_of_keeps_only_an_object_id() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let notes = d.path().join("notes.txt");
            eitri::fs::write(b, &notes, "a private note\n").unwrap();
            let wt = d.path().join("wt");
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join(".git"), format!("gitdir: {}\n", notes.display())).unwrap();
            assert_eq!(head_of(b, &wt), None, "gitdir a text file");
            let fake = d.path().join("fake");
            eitri::fs::create_dir_all(b, &fake).unwrap();
            eitri::fs::copy(b, &notes, fake.join("HEAD")).unwrap();
            eitri::fs::write(b, wt.join(".git"), format!("gitdir: {}\n", fake.display())).unwrap();
            assert_eq!(head_of(b, &wt), None, "HEAD text");
            let r = d.path().join("r");
            let one = repo_with_a_commit(b, &r);
            // an object id where no ref may be, so only the name checks keep it out
            eitri::fs::write(b, r.join(".git/sneaky"), format!("{one}\n")).unwrap();
            eitri::fs::write(b, r.join(".git/refs/heads/text"), "a private note\n").unwrap();
            for head in [
                "ref: sneaky",
                "ref: refs/../sneaky",
                "ref: refs/heads/../../sneaky",
                "ref: /etc/passwd",
                "ref: refs/heads/text",
                "0123abc",
            ] {
                eitri::fs::write(b, r.join(".git/HEAD"), format!("{head}\n")).unwrap();
                assert_eq!(head_of(b, &r), None, "{head}");
            }
            eitri::fs::write(b, r.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
            assert_eq!(head_of(b, &r).as_deref(), Some(one.as_str()), "the control");
        })
        .unwrap();
    }

    #[test]
    fn timeline_cap_with_nothing_finished_stops_with_a_notice() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("big"), noise(3, 60_000)).unwrap();
            take(b, &root, &wt, "live", 1, &[]).unwrap();
            let repos = vec![repo_of(&root, &wt)];
            assert_eq!(prune(b, &repos, 1_000, &[]), Pruned::Stop);
            let refs = git(
                b,
                &repos[0],
                None,
                None,
                &["for-each-ref", "--format=%(refname)"],
            )
            .unwrap();
            assert_eq!(refs, "refs/drgnx/s/live/1");
        })
        .unwrap();
    }

    /// Pattern D: the tree taken before a write is held by a ref of its own until a step keeps it, then only the step's
    /// ref holds it; a finished session's held trees go with its refs at the cap.
    #[test]
    fn a_lock_that_a_stopped_hub_left_does_not_end_the_trees() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "one").unwrap();
            write_tree_before(b, &root, &wt, "s1").unwrap();
            let lock = repo_of(&root, &wt).join("index-write-s1.lock");
            eitri::fs::write(b, &lock, "").unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "two").unwrap();
            // git writes a copy of the index, so no lock beside the index itself can hold a tree up
            write_tree_before(b, &root, &wt, "s1").unwrap();
        })
        .unwrap();
    }

    #[test]
    fn write_tree_before_is_held_until_its_step_keeps_it() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b, &wt).unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "agent").unwrap();
            let t = write_tree_before(b, &root, &wt, "s1").unwrap();
            let repo = repo_of(&root, &wt);
            let refs = || {
                git(
                    b,
                    &repo,
                    None,
                    None,
                    &["for-each-ref", "--format=%(refname)"],
                )
                .unwrap()
            };
            assert_eq!(refs(), format!("refs/drgnx/write/s1/{t}"));
            eitri::fs::write(b, wt.join("b.txt"), "next").unwrap();
            put_write_tree(b, &root, &wt, "s1", 3, &t).unwrap();
            assert_eq!(refs(), "refs/drgnx/s/s1/3");
            assert_eq!(listing(b, &repo, &t), ["a.txt"], "taken before b.txt");
            let held = write_tree_before(b, &root, &wt, "s1").unwrap();
            assert_ne!(held, t);
            // a cap of 0 bytes: every finished session's refs go (and the snapshots then stop)
            prune(b, std::slice::from_ref(&repo), 0, &["s1".into()]);
            assert_eq!(refs(), "");
        })
        .unwrap();
    }

    /// The cost of the tree taken before a write, per write, with one file changed each time and the index warm.
    #[test]
    #[ignore = "timing: prints what the tree before a write costs"]
    fn write_tree_before_cost() {
        saman::entry(|b| {
            for n in [100usize, 1_000, 10_000] {
                let d = tempfile::tempdir().unwrap();
                let (root, wt) = (
                    Checkpoints::unguarded(d.path().join("cp")),
                    d.path().join("wt"),
                );
                for i in 0..n {
                    let p = wt.join(format!("d{}/f{i}.txt", i / 100));
                    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                    eitri::fs::write(b, p, format!("line {i}\n")).unwrap();
                }
                write_tree_before(b, &root, &wt, "s1").unwrap();
                let runs = 20;
                let t = crate::clock::real_now();
                for i in 0..runs {
                    eitri::fs::write(b, wt.join("d0/f0.txt"), format!("write {i}\n")).unwrap();
                    write_tree_before(b, &root, &wt, "s1").unwrap();
                }
                let ms = t.elapsed().as_secs_f64() * 1000.0 / f64::from(runs);
                annall::out_line(&format!(
                    "COST tree before a write, {n} files: {ms:.2} ms per write"
                ));
            }
        })
        .unwrap();
    }

    /// Pattern D: an added, a modified, a deleted file and a mode change, each with both sides' git modes, read in
    /// the shadow repository only; and the nearest snapshot at or below a step.
    #[test]
    fn changed_reports_add_modify_delete_and_modes() {
        saman::entry(|b2| {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let (root, wt) = (
                Checkpoints::unguarded(d.path().join("cp")),
                d.path().join("wt"),
            );
            eitri::fs::create_dir_all(b2, &wt).unwrap();
            eitri::fs::write(b2, wt.join("edit.txt"), "one").unwrap();
            eitri::fs::write(b2, wt.join("gone.txt"), "x").unwrap();
            eitri::fs::write(b2, wt.join("run.sh"), "echo").unwrap();
            let t1 = take(b2, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::write(b2, wt.join("edit.txt"), "two").unwrap();
            eitri::fs::remove_file(b2, wt.join("gone.txt")).unwrap();
            eitri::fs::write(b2, wt.join("new.txt"), "n").unwrap();
            eitri::fs::set_permissions(
                b2,
                wt.join("run.sh"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            eitri::fs::symlink(b2, "edit.txt", wt.join("link")).unwrap();
            let t3 = take(b2, &root, &wt, "s1", 3, &[]).unwrap();
            let mut got = changed(b2, &root, &wt, &t1, &t3).unwrap();
            got.sort_by(|a, b| a.path.cmp(&b.path));
            let modes: Vec<(&str, u32, u32, bool)> = got
                .iter()
                .map(|c| {
                    (
                        c.path.to_str().unwrap(),
                        c.from_mode,
                        c.to_mode,
                        c.to_blob.is_some(),
                    )
                })
                .collect();
            assert_eq!(
                modes,
                [
                    ("edit.txt", 0o100644, 0o100644, true),
                    ("gone.txt", 0o100644, 0, false),
                    ("link", 0, 0o120000, true),
                    ("new.txt", 0, 0o100644, true),
                    ("run.sh", 0o100644, 0o100755, true),
                ]
            );
            let edit = got
                .iter()
                .find(|c| c.path == Path::new("edit.txt"))
                .unwrap();
            assert_eq!(
                blob(b2, &root, &wt, &t3, "edit.txt").unwrap(),
                git_bytes(
                    b2,
                    &repo_of(&root, &wt),
                    None,
                    None,
                    &["cat-file", "blob", edit.to_blob.as_deref().unwrap()]
                )
                .unwrap()
            );
            // the nearest snapshot at or below a step: 2 has none of its own
            assert_eq!(
                tree_at(b2, &root, &wt, "s1", 2).as_deref(),
                Some(t1.as_str())
            );
            assert_eq!(
                tree_at(b2, &root, &wt, "s1", 3).as_deref(),
                Some(t3.as_str())
            );
            assert_eq!(tree_at(b2, &root, &wt, "s1", 0), None);
            assert_eq!(tree_at(b2, &root, &wt, "s2", 3), None);
        })
        .unwrap();
    }

    /// A rule that keeps out the files with these names.
    struct Named(std::sync::Mutex<Vec<&'static str>>);

    impl KeepOut for Named {
        fn reaches(&self, _: &saman::Blocking, _: &Path) -> villa::Result<bool> {
            Ok(!saman::lock(&self.0).is_empty())
        }

        fn kept_out(
            &self,
            _: &saman::Blocking,
            _: &Path,
            paths: &[PathBuf],
        ) -> villa::Result<Vec<bool>> {
            let names = saman::lock(&self.0);
            if names.contains(&"?") {
                return Err(villa::Error::unavailable("the deny list is not known"));
            }
            Ok(paths
                .iter()
                .map(|p| names.iter().any(|n| p.ends_with(n)))
                .collect())
        }
    }

    /// A checkout with `a.txt` and `made-up.txt`, and its checkpoints folder with the rule.
    fn kept_fixture(b: &saman::Blocking, d: &Path) -> (Checkpoints, PathBuf, Arc<Named>) {
        let (root, wt) = (d.join("checkpoints"), d.join("wt"));
        eitri::fs::create_dir_all(b, &wt).unwrap();
        eitri::fs::write(b, wt.join("a.txt"), "one\n").unwrap();
        eitri::fs::write(b, wt.join("made-up.txt"), "made-up value 1\n").unwrap();
        let rule = Arc::new(Named(std::sync::Mutex::new(vec![])));
        (Checkpoints::new(root, rule.clone()), wt, rule)
    }

    /// Whether WT's shadow repository under ROOT has the bytes TEXT as an object.
    fn has_blob(b: &saman::Blocking, root: &Path, wt: &Path, at: &Path, text: &str) -> bool {
        eitri::fs::write(b, at, text).unwrap();
        let id = fixture_git(
            b,
            at.parent().unwrap(),
            &["hash-object", &at.to_string_lossy()],
        );
        let repo = repo_of(root, wt);
        git(b, &repo, None, None, &["cat-file", "-e", id.trim()]).is_ok()
    }

    #[test]
    fn a_tree_holds_no_copy_of_what_the_rule_keeps_out() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, rule) = kept_fixture(b, d.path());
            let scratch = d.path().join("scratch");
            saman::lock(&rule.0).push("made-up.txt");
            let t1 = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            assert!(!has_blob(b, &root, &wt, &scratch, "made-up value 1\n"));
            assert!(blob(b, &root, &wt, &t1, "made-up.txt").is_err());
            assert_eq!(blob(b, &root, &wt, &t1, "a.txt").unwrap(), b"one\n");
            // allowed again: the next tree of the same index holds it, and the two differ with no copy on one side
            saman::lock(&rule.0).clear();
            let t2 = take(b, &root, &wt, "s1", 2, &[]).unwrap();
            assert_eq!(
                blob(b, &root, &wt, &t2, "made-up.txt").unwrap(),
                b"made-up value 1\n"
            );
            let changes = changed(b, &root, &wt, &t1, &t2).unwrap();
            assert!(
                matches!(&changes[..], [c] if c.no_copy && c.path.ends_with("made-up.txt")),
                "{changes:?}"
            );
            // kept out again, after it was held: the next tree holds no copy of its new text
            saman::lock(&rule.0).push("made-up.txt");
            eitri::fs::write(b, wt.join("made-up.txt"), "made-up value 2\n").unwrap();
            let t3 = take(b, &root, &wt, "s1", 3, &[]).unwrap();
            assert!(!has_blob(b, &root, &wt, &scratch, "made-up value 2\n"));
            assert!(blob(b, &root, &wt, &t3, "made-up.txt").is_err());
            let changes = changed(b, &root, &wt, &t2, &t3).unwrap();
            assert!(matches!(&changes[..], [c] if c.no_copy), "{changes:?}");
        })
        .unwrap();
    }

    #[test]
    fn a_restore_never_touches_a_file_with_no_copy() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, rule) = kept_fixture(b, d.path());
            saman::lock(&rule.0).push("made-up.txt");
            let cp = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            saman::lock(&rule.0).clear();
            eitri::fs::write(b, wt.join("made-up.txt"), "made-up value 2\n").unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "two\n").unwrap();
            let what = Restore {
                to: &cp,
                only: None,
                extra: &[],
                restorable: &|_| true,
            };
            let r = restore_into(b, &root, &wt, &wt, &what).unwrap();
            assert_eq!(r.written, [PathBuf::from("a.txt")]);
            assert_eq!(
                r.skipped,
                [(PathBuf::from("made-up.txt"), "protected".to_owned())]
            );
            assert_eq!(
                eitri::fs::read_to_string(b, wt.join("made-up.txt")).unwrap(),
                "made-up value 2\n"
            );
        })
        .unwrap();
    }

    /// A text that has a secret, made here so that no file of the project has one.
    fn with_a_secret(n: u32) -> String {
        format!("key = xox{}-012345678{n}-made-up\n", "b")
    }

    #[test]
    fn a_tree_holds_no_copy_of_a_file_with_a_secret_inside() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, _) = kept_fixture(b, d.path());
            let scratch = d.path().join("scratch");
            eitri::fs::write(b, wt.join("made-up.txt"), with_a_secret(1)).unwrap();
            let t1 = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            assert!(!has_blob(b, &root, &wt, &scratch, &with_a_secret(1)));
            assert!(blob(b, &root, &wt, &t1, "made-up.txt").is_err());
            assert_eq!(blob(b, &root, &wt, &t1, "a.txt").unwrap(), b"one\n");
            // another index of the same files
            let held = write_tree_before(b, &root, &wt, "s1").unwrap();
            assert!(blob(b, &root, &wt, &held, "made-up.txt").is_err());
            // a change of it shows, with no copy of either side
            eitri::fs::write(b, wt.join("made-up.txt"), with_a_secret(2)).unwrap();
            let t2 = take(b, &root, &wt, "s1", 2, &[]).unwrap();
            assert!(!has_blob(b, &root, &wt, &scratch, &with_a_secret(2)));
            let changes = changed(b, &root, &wt, &t1, &t2).unwrap();
            assert!(
                matches!(&changes[..], [c] if c.no_copy && c.secret),
                "{changes:?}"
            );
            // the secret gone: the next tree holds the text
            eitri::fs::write(b, wt.join("made-up.txt"), "clean\n").unwrap();
            let t3 = take(b, &root, &wt, "s1", 3, &[]).unwrap();
            assert_eq!(blob(b, &root, &wt, &t3, "made-up.txt").unwrap(), b"clean\n");
        })
        .unwrap();
    }

    /// An index from before the rule holds the blob: the tree of a file that did not change does not name it.
    #[test]
    fn a_file_that_an_index_already_holds_is_judged_too() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, _) = kept_fixture(b, d.path());
            eitri::fs::write(b, wt.join("made-up.txt"), with_a_secret(3)).unwrap();
            let repo = ensure_repo(b, &root, &wt).unwrap();
            let index = repo.join("index-s1");
            git(b, &repo, Some(&wt), Some(&index), &["add", "-A"]).unwrap();
            let t = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            assert!(blob(b, &root, &wt, &t, "made-up.txt").is_err());
        })
        .unwrap();
    }

    /// A secret on the edge of two pieces of a large file is found, and no new folder of objects stays.
    #[test]
    fn a_secret_on_the_edge_of_two_pieces_is_found() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, _) = kept_fixture(b, d.path());
            let mut large = vec![b'.'; PIECE - 10];
            large.push(b' ');
            large.extend_from_slice(with_a_secret(4).as_bytes());
            eitri::fs::write(b, wt.join("large"), &large).unwrap();
            let t = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            assert!(blob(b, &root, &wt, &t, "large").is_err());
            let listed = git(
                b,
                &repo_of(&root, &wt),
                None,
                None,
                &["ls-tree", &t, "large"],
            )
            .unwrap();
            assert!(listed.contains(&secret_entry(&large)), "{listed}");
            let left: Vec<String> = eitri::fs::read_dir(b, repo_of(&root, &wt))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("new-"))
                .collect();
            assert!(left.is_empty(), "{left:?}");
        })
        .unwrap();
    }

    #[test]
    fn a_restore_leaves_a_file_with_a_secret_and_says_why() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, _) = kept_fixture(b, d.path());
            let cp = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::write(b, wt.join("made-up.txt"), with_a_secret(5)).unwrap();
            let what = Restore {
                to: &cp,
                only: None,
                extra: &[],
                restorable: &|_| true,
            };
            let r = restore_into(b, &root, &wt, &wt, &what).unwrap();
            assert!(
                matches!(&r.skipped[..], [(p, why)] if p.ends_with("made-up.txt") && why.contains("password or key")),
                "{r:?}"
            );
            assert_eq!(
                eitri::fs::read_to_string(b, wt.join("made-up.txt")).unwrap(),
                with_a_secret(5)
            );
        })
        .unwrap();
    }

    /// A file that did not change is not read again.
    #[test]
    fn a_file_that_did_not_change_is_not_judged_again() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, _) = kept_fixture(b, d.path());
            take(b, &root, &wt, "s1", 1, &[]).unwrap();
            let once = READ.load(std::sync::atomic::Ordering::Relaxed);
            assert!(once >= 2, "{once}");
            take(b, &root, &wt, "s1", 2, &[]).unwrap();
            write_tree_before(b, &root, &wt, "s1").unwrap();
            assert_eq!(READ.load(std::sync::atomic::Ordering::Relaxed), once);
        })
        .unwrap();
    }

    /// What the scan adds to a tree with many changed files.
    #[test]
    #[ignore = "timing: prints what the scan of a tree costs"]
    fn judge_cost() {
        saman::entry(|b| {
            for n in [100usize, 1_000, 10_000] {
                let d = tempfile::tempdir().unwrap();
                let (root, wt) = (
                    Checkpoints::unguarded(d.path().join("cp")),
                    d.path().join("wt"),
                );
                let write = |b: &saman::Blocking, round: u64| {
                    for i in 0..n {
                        let p = wt.join(format!("d{}/f{i}.txt", i / 100));
                        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                        let line = format!("line {round} of file {i}, with some words in it\n");
                        eitri::fs::write(b, p, line.repeat(150)).unwrap();
                    }
                };
                for round in 0..2 {
                    write(b, round);
                    let t = crate::clock::real_now();
                    take(b, &root, &wt, "s1", round, &[]).unwrap();
                    let changed = t.elapsed().as_secs_f64() * 1000.0;
                    let t = crate::clock::real_now();
                    take(b, &root, &wt, "s1", round, &[]).unwrap();
                    let same = t.elapsed().as_secs_f64() * 1000.0;
                    annall::out_line(&format!(
                        "COST {n} files of 7 KiB, round {round}: all changed {changed:.0} ms, none changed {same:.0} ms"
                    ));
                }
            }
        })
        .unwrap();
    }

    #[test]
    fn no_tree_is_taken_while_the_rule_cannot_answer() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, wt, rule) = kept_fixture(b, d.path());
            saman::lock(&rule.0).push("?");
            assert!(take(b, &root, &wt, "s1", 1, &[]).is_err());
            assert!(!has_blob(
                b,
                &root,
                &wt,
                &d.path().join("scratch"),
                "made-up value 1\n"
            ));
        })
        .unwrap();
    }
}
