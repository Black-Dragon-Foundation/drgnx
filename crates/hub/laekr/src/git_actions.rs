//! The git actions of the source-control methods (`git/stage`, `git/commit`, `git/remote`, …): each runs the user's
//! git on a blocking thread. A read has a deadline ([`run::LOCAL`]) and so has a commit with its hooks
//! ([`run::COMMIT`]); another command that writes has none. Names of files are taken with their letters as they are.
//! A remote command ([`remote`]) answers at once and sends `scm-remote` when it starts and ends.  No view reads the repository again: a client asks for the
//! status it wants.

pub(crate) mod blames;
pub mod blob;
pub use stofn::git as run;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_safe;
pub mod views;

use crate::host::Host;
use run::{As, GitError, LOCAL};
use runstav::methods::scm::{
    self, Blob, BlobParams, BlobSide, Branch, Branches, BranchesParams, Checkout, Commit,
    Committed, DeleteBranch, Log, LogParams, LogRow, Paths, Remote, RemoteEvent, RemoteId,
    RemoteOp, Root, Stash, StashOp,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use stofn::caller::Caller;
use stofn::shell_env::ShellEnv;
use stofn::user_env::UserEnv;

/// The remote commands running, by id, and the front they report to.
#[derive(Default)]
pub struct Remotes {
    running: Mutex<BTreeMap<u64, Arc<run::Stop>>>,
    next: AtomicU64,
    front: OnceLock<Weak<dyn Host>>,
    pub(crate) blames: blames::Blames,
}

impl Remotes {
    /// Keep the front, for the threads that report a remote command's end.
    pub fn bind(&self, front: Weak<dyn Host>) {
        annall::done(self.front.set(front), "git remotes");
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

fn invalid(path: &str, message: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
}

fn failed(message: String) -> Error {
    Error::new(ErrorCode::Internal, message)
}

/// ROOT as a folder that is a repository's top.
async fn repo_root(root: &str) -> Result<PathBuf, Error> {
    let p = PathBuf::from(root);
    let q = p.clone();
    let is_top = crate::clock::blocking(move |b| eitri::fs::present(b, q.join(".git")))
        .await
        .map_err(|e| failed(e.to_string()))?;
    if !is_top {
        return Err(invalid("root", "the top folder of a git repository"));
    }
    Ok(p)
}

/// Run git ARGS in ROOT as WHO on a blocking thread (STDIN, DEADLINE).
async fn git_quiet(
    root: &Path,
    who: As,
    args: Vec<String>,
    stdin: Option<Vec<u8>>,
    deadline: Option<Duration>,
) -> Result<Vec<u8>, Error> {
    let r = root.to_path_buf();
    crate::clock::blocking(move |b| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run::git(b, &r, who, &args, stdin.as_deref(), deadline, None)
    })
    .await
    .map_err(|e| failed(e.to_string()))?
    .map_err(|e| failed(e.message().to_owned()))
}

/// How long what the login shell said serves the next commands: a slow startup file is not paid at each click.
const READ_SERVES: Duration = Duration::from_secs(10);

/// The last read of the login shell: in which folder, from which variables, when.
type LastRead = (PathBuf, Vec<(OsString, OsString)>, stund::Instant, UserEnv);

/// The last read, kept with the environment that it was read from.
#[derive(Default)]
struct Recent(Mutex<Option<LastRead>>);

/// The environment of one user command in ROOT, from the login shell of SHELL.
async fn user_env(shell: &ShellEnv, root: &Path) -> Result<UserEnv, Error> {
    let vars = shell.vars_os();
    let recent = shell.kept::<Recent>();
    if let Some(recent) = recent
        && let Some((at, from, when, env)) = saman::lock(&recent.0).as_ref()
        && at == root
        && *from == vars
        && crate::clock::now().duration_since(*when) < READ_SERVES
    {
        return Ok(env.clone());
    }
    let (shell, folder) = (shell.clone(), root.to_owned());
    let env = crate::clock::blocking(move |b| UserEnv::read(b, &shell, &folder, None))
        .await
        .map_err(|e| failed(e.to_string()))?;
    // a shell that did not answer is asked again
    if let Some(recent) = recent
        && env.unread().is_none()
    {
        let read = (root.to_owned(), vars, crate::clock::now(), env.clone());
        *saman::lock(&recent.0) = Some(read);
    }
    Ok(env)
}

/// Run the user's git ARGS in ROOT on a blocking thread (STDIN). It writes: no deadline ends it.
async fn user_git(
    shell: &ShellEnv,
    root: PathBuf,
    args: Vec<String>,
    stdin: Option<Vec<u8>>,
) -> Result<Vec<u8>, Error> {
    let env = user_env(shell, &root).await?;
    git_quiet(&root, As::User(env), args, stdin, None).await
}

/// Git HEAD with the names of PATHS on its input (more than a command line holds), each taken as it is.
fn with_paths(head: &[&str], paths: &[String]) -> (Vec<String>, Vec<u8>) {
    let args = head
        .iter()
        .chain(&["--pathspec-from-file=-", "--pathspec-file-nul"])
        .map(|s| (*s).to_owned())
        .collect();
    let mut names = Vec::new();
    for path in paths {
        names.extend_from_slice(run::literal(path).as_bytes());
        names.push(0);
    }
    (args, names)
}

/// The bytes of ROOT's index (none: there is none yet), and where it is.
async fn saved_index(root: &Path) -> Result<(PathBuf, Option<Vec<u8>>), Error> {
    let args = ["rev-parse", "--git-path", "index"]
        .map(String::from)
        .to_vec();
    let out = git_quiet(root, As::Reader, args, None, Some(LOCAL)).await?;
    let at = root.join(String::from_utf8_lossy(&out).trim_end());
    let from = at.clone();
    let bytes = crate::clock::blocking(move |b| match eitri::fs::read(b, &from) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(format!(
            "nothing is committed: the index was not read: {e}"
        ))),
    })
    .await
    .map_err(|e| failed(e.to_string()))??;
    Ok((at, bytes))
}

/// Put the index at AT back to BYTES, under git's own lock of it.
async fn restore_index(at: PathBuf, bytes: Option<Vec<u8>>) -> Result<(), String> {
    crate::clock::blocking(move |b| {
        let mut lock = at.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let mut file = eitri::create_exclusive(b, &lock, 0o644).map_err(|e| e.to_string())?;
        let Some(bytes) = bytes else {
            // there was no index: an empty tree is staged again
            let gone =
                eitri::fs::remove_file(b, &at).and_then(|()| eitri::fs::remove_file(b, &lock));
            return gone.map_err(|e| e.to_string());
        };
        std::io::Write::write_all(&mut file, &bytes).map_err(|e| e.to_string())?;
        eitri::fs::rename(b, &lock, &at).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whether ROOT has a commit yet.
async fn has_head(root: &Path) -> bool {
    let r = root.to_path_buf();
    crate::clock::blocking(move |b| {
        run::git(
            b,
            &r,
            As::Reader,
            &["rev-parse", "--verify", "-q", "HEAD"],
            None,
            Some(LOCAL),
            None,
        )
        .is_ok()
    })
    .await
    .unwrap_or(false)
}

/// `git/stage`.
pub async fn stage(shell: &ShellEnv, p: Paths) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let (args, names) = with_paths(&["add", "-A"], &p.paths);
    user_git(shell, root, args, Some(names)).await?;
    Ok(true)
}

/// `git/unstage`: `restore --staged`, or before the first commit `rm --cached`.
pub async fn unstage(shell: &ShellEnv, p: Paths) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let head: &[&str] = if has_head(&root).await {
        &["restore", "--staged"]
    } else {
        &["rm", "--cached", "-r", "-q"]
    };
    let (args, names) = with_paths(head, &p.paths);
    user_git(shell, root, args, Some(names)).await?;
    Ok(true)
}

/// `git/discard`: the unstaged changes of tracked paths, back to the index's text.
pub async fn discard(shell: &ShellEnv, p: Paths) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let (args, names) = with_paths(&["restore", "--worktree"], &p.paths);
    user_git(shell, root, args, Some(names)).await?;
    Ok(true)
}

/// `git/commit`.
pub async fn commit(shell: &ShellEnv, p: Commit) -> Result<Committed, Error> {
    let root = repo_root(p.root.as_str()).await?;
    commit_quiet(shell, &root, &p).await
}

async fn commit_quiet(shell: &ShellEnv, root: &Path, p: &Commit) -> Result<Committed, Error> {
    // one command of the user, so one read for both of its git calls
    let env = user_env(shell, root).await?;
    if let Some(why) = env.refusal() {
        return Err(failed(format!(
            "nothing is committed: the login shell's variables were not read ({why}): repair the shell's startup files"
        )));
    }
    let notice = env.notice();
    if p.all {
        refuse_conflicts(root).await?;
        refuse_staged(root).await?;
    }
    // what the user staged by hand comes back when the commit of all is refused
    let mut staged = None;
    if p.all {
        staged = Some(saved_index(root).await?);
        let add = vec!["add".into(), "-A".into()];
        git_quiet(root, As::User(env.clone()), add, None, None).await?;
    }
    let mut args: Vec<String> = vec!["commit".into(), "-q".into()];
    if p.amend {
        args.push("--amend".into());
        if p.message.trim().is_empty() {
            args.push("--no-edit".into());
        }
    }
    let stdin = (!p.message.trim().is_empty()).then(|| p.message.clone().into_bytes());
    if stdin.is_some() {
        args.extend(["-F".into(), "-".into()]);
    }
    let done = git_quiet(root, As::User(env), args, stdin, Some(run::COMMIT)).await;
    if let Err(mut e) = done {
        if let Some((at, bytes)) = staged
            && let Err(why) = restore_index(at, bytes).await
        {
            e.message = format!("{}\nEvery change stays staged: {why}.", e.message);
        }
        return Err(e);
    }
    let sha = git_quiet(
        root,
        As::Reader,
        vec!["rev-parse".into(), "HEAD".into()],
        None,
        Some(LOCAL),
    )
    .await?;
    Ok(Committed {
        sha: String::from_utf8_lossy(&sha).trim().to_owned(),
        notice,
    })
}

/// How many files a refusal names.
const NAMED: usize = 10;

/// A commit of every change is refused while a file has a conflict: `git add -A` would mark it as resolved and commit
/// git's marks with it.
async fn refuse_conflicts(root: &Path) -> Result<(), Error> {
    let args = ["diff", "--name-only", "--diff-filter=U", "-z"]
        .map(String::from)
        .to_vec();
    let out = git_quiet(root, As::Reader, args, None, Some(LOCAL)).await?;
    let files: Vec<String> = out
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    if files.is_empty() {
        return Ok(());
    }
    let mut names = files[..files.len().min(NAMED)].join(", ");
    if files.len() > NAMED {
        names = format!("{names} and {} more", files.len() - NAMED);
    }
    Err(failed(format!(
        "nothing is committed: these files have a conflict: {names}. Repair each one, mark it as resolved, then commit"
    )))
}

/// A commit of every change is refused while something is staged: a client asks for it because its user saw nothing
/// staged, and a list that is old or cut short must not turn a commit of a part into a commit of all. Git is asked here,
/// at the commit.
async fn refuse_staged(root: &Path) -> Result<(), Error> {
    let args = ["diff", "--cached", "--name-only", "-z"]
        .map(String::from)
        .to_vec();
    let out = git_quiet(root, As::Reader, args, None, Some(LOCAL)).await?;
    if out.is_empty() {
        return Ok(());
    }
    Err(failed(
        "nothing is committed: some changes are staged now. Commit what is staged, or stage the rest first"
            .to_owned(),
    ))
}

/// `git/undo-commit`. A merge commit stays: one parent only would be left, and the merge would be lost.
pub async fn undo_commit(shell: &ShellEnv, p: Root) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let second = ["rev-parse", "--verify", "-q", "HEAD^2"]
        .map(String::from)
        .to_vec();
    if git_quiet(&root, As::Reader, second, None, Some(LOCAL))
        .await
        .is_ok()
    {
        return Err(failed(
            "nothing is undone: the last commit is a merge, and to undo it would lose the merge"
                .to_owned(),
        ));
    }
    let args = ["reset", "--soft", "HEAD~1"].map(String::from).to_vec();
    user_git(shell, root, args, None).await?;
    Ok(true)
}

/// The remote a branch with no upstream is published to: `origin`, else the only one.
fn publish_remote(b: &saman::Blocking, root: &Path) -> String {
    let out =
        run::git(b, root, As::Reader, &["remote"], None, Some(LOCAL), None).unwrap_or_default();
    let names: Vec<String> = String::from_utf8_lossy(&out)
        .lines()
        .map(str::to_owned)
        .collect();
    if names.len() == 1 && names[0] != "origin" {
        names[0].clone()
    } else {
        "origin".to_owned()
    }
}

/// `git/remote`: answers its id at once; a thread runs OP and sends `scm-remote` when it starts and ends.
pub async fn remote(
    f: &dyn Host,
    c: &Caller,
    p: Remote,
    writing: Option<crate::ops::Writing>,
) -> Result<RemoteId, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let remotes = f.remotes();
    let id = remotes.next.fetch_add(1, Ordering::Relaxed) + 1;
    let cancel = Arc::new(run::Stop::new().map_err(|e| failed(format!("git: {e}")))?);
    lock(&remotes.running).insert(id, cancel.clone());
    let Some(front) = remotes.front.get().cloned() else {
        return Err(invalid("root", "the hub is starting"));
    };
    let (conn, op) = (c.conn_id, p.op);
    let shell = f.shell_env().clone();
    let root2 = root.clone();
    let event = move |f: &dyn Host, state: &str, error: Option<String>| {
        let e = RemoteEvent {
            id,
            root: root_string(&root),
            op,
            state: state.to_owned(),
            error,
        };
        f.send_to(conn, "scm-remote", json!(e));
    };
    saman::spawn_thread("scm-remote", move |b| {
        // held to the end of the command
        let _writing = writing;
        if let Some(f) = front.upgrade() {
            event(&f, "running", None);
        }
        let steps: Vec<Vec<String>> = match op {
            RemoteOp::Push => vec![vec!["push".into()]],
            RemoteOp::Pull => vec![vec!["pull".into()]],
            RemoteOp::Fetch => vec![vec!["fetch".into()]],
            RemoteOp::Sync => vec![vec!["pull".into()], vec!["push".into()]],
            RemoteOp::Publish => {
                vec![vec![
                    "push".into(),
                    "-u".into(),
                    publish_remote(b, &root2),
                    "HEAD".into(),
                ]]
            }
        };
        let env = UserEnv::read(b, &shell, &root2, Some(&cancel));
        let mut result: Result<Vec<u8>, GitError> = Ok(Vec::new());
        for s in steps {
            let args: Vec<&str> = s.iter().map(String::as_str).collect();
            let who = As::User(env.clone());
            result = run::git(b, &root2, who, &args, None, None, Some(&cancel));
            if result.is_err() {
                break;
            }
        }
        let Some(f) = front.upgrade() else { return };
        lock(&f.remotes().running).remove(&id);
        match result {
            Ok(_) => event(&f, "done", None),
            Err(e) if e.kind() == villa::Kind::Cancelled => event(&f, "stopped", None),
            Err(e) => event(&f, "failed", Some(e.message().to_owned())),
        }
    })
    .map_err(|e| invalid("root", &e.to_string()))?;
    Ok(RemoteId { id })
}

fn root_string(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `git/remote-stop`: false when ID is not running.
pub fn remote_stop(f: &dyn Host, p: RemoteId) -> Result<bool, Error> {
    Ok(match lock(&f.remotes().running).get(&p.id) {
        Some(c) => {
            c.stop();
            true
        }
        None => false,
    })
}

/// `git for-each-ref` OUTPUT (`%(refname)NUL%(committerdate:unix)NUL%(HEAD)` per line) as the picker lists it: local
/// branches, then remote ones (not `*/HEAD`), each newest first (git sorted them).
pub fn parse_branches(output: &[u8]) -> Vec<Branch> {
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for l in String::from_utf8_lossy(output).lines() {
        let mut it = l.split('\0');
        let (Some(name), Some(time), head) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let time = time.parse().unwrap_or(0);
        let current = head == Some("*");
        if let Some(n) = name.strip_prefix("refs/heads/") {
            local.push(Branch {
                name: n.to_owned(),
                remote: false,
                current,
                time,
            });
        } else if let Some(n) = name.strip_prefix("refs/remotes/")
            && !n.ends_with("/HEAD")
        {
            remote.push(Branch {
                name: n.to_owned(),
                remote: true,
                current: false,
                time,
            });
        }
    }
    local.extend(remote);
    local
}

/// `git/branches`.
pub async fn branches(p: BranchesParams) -> Result<Branches, Error> {
    let scope = format!("git/branches|{}", p.root.as_str());
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        runstav::methods::scm::BRANCHES_DEFAULT_LIMIT,
        runstav::methods::scm::BRANCHES_MAX_LIMIT,
        &scope,
    )?;
    let root = repo_root(p.root.as_str()).await?;
    let out = crate::clock::blocking(move |b| {
        let args = [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(committerdate:unix)%00%(HEAD)",
            "refs/heads",
            "refs/remotes",
        ];
        run::git(b, &root, As::Reader, &args, None, Some(LOCAL), None)
    })
    .await
    .map_err(|e| failed(e.to_string()))?
    .map_err(|e| failed(e.message().to_owned()))?;
    let (branches, info) = runstav::page::page_offset(parse_branches(&out), &page, &scope)?;
    Ok(Branches {
        branches,
        next: info.next,
        remaining: info.remaining,
    })
}

/// The most bytes of a file that `git/blob` shows.
const BLOB_MAX: u64 = 16 << 20;

/// GIT ARGS as the trusted reader in ROOT.
async fn read(root: &Path, args: Vec<String>) -> Result<Result<Vec<u8>, GitError>, Error> {
    let root = root.to_owned();
    crate::clock::blocking(move |b| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run::git(b, &root, As::Reader, &args, None, Some(LOCAL), None)
    })
    .await
    .map_err(|e| failed(e.to_string()))
}

/// At most MOST characters of TEXT.
fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// The rows of `git log -z --format=%H%x00%P%x00%an%x00%ct%x00%D%x00%s`.
fn parse_log(output: &[u8]) -> Vec<LogRow> {
    let fields: Vec<_> = output
        .split(|b| *b == 0)
        .map(String::from_utf8_lossy)
        .collect();
    fields
        .as_chunks::<6>()
        .0
        .iter()
        .map(|f| LogRow {
            sha: f[0].trim_start_matches('\n').to_owned(),
            parents: f[1]
                .split_whitespace()
                .take(64)
                .map(str::to_owned)
                .collect(),
            author: cut(&f[2], 100),
            time: f[3].parse().unwrap_or(0),
            refs: cut(&f[4], 300),
            subject: cut(&f[5], 200),
        })
        .collect()
}

/// `git/log`: the pages go on from the HEAD of the first one, so a commit made between them moves no row.
pub async fn log(p: LogParams) -> Result<Log, Error> {
    let scope = format!("git/log|{}", p.root.as_str());
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        scm::LOG_DEFAULT_LIMIT,
        scm::LOG_MAX_LIMIT,
        &scope,
    )?;
    let root = repo_root(p.root.as_str()).await?;
    let (head, skip) = match runstav::page::after_key::<(String, u64)>(&page)? {
        Some(at) => at,
        None => {
            let args = ["rev-parse", "--verify", "-q", "HEAD"]
                .map(String::from)
                .to_vec();
            // no commit yet: no history
            let Ok(out) = read(&root, args).await? else {
                return Ok(Log {
                    commits: Vec::new(),
                    next: None,
                    remaining: None,
                });
            };
            (String::from_utf8_lossy(&out).trim().to_owned(), 0)
        }
    };
    let limit = page.limit as usize;
    let args = vec![
        "log".to_owned(),
        "-z".to_owned(),
        "--date-order".to_owned(),
        format!("--max-count={}", limit + 1),
        format!("--skip={skip}"),
        "--format=%H%x00%P%x00%an%x00%ct%x00%D%x00%s".to_owned(),
        head.clone(),
        "--".to_owned(),
    ];
    let out = read(&root, args)
        .await?
        .map_err(|e| failed(e.message().to_owned()))?;
    let mut commits = parse_log(&out);
    let more = commits.len() > limit;
    commits.truncate(limit);
    let next = more.then(|| {
        let at = json!((head, skip + limit as u64));
        runstav::page::cursor_after(&at, &scope)
    });
    Ok(Log {
        commits,
        next,
        remaining: None,
    })
}

/// `git/blob`.
pub async fn blob_text(p: BlobParams) -> Result<Blob, Error> {
    let root = repo_root(p.root.as_str()).await?;
    // `<rev>:<path>` names one file: no pattern
    let name = match p.side {
        BlobSide::Head => format!("HEAD:{}", p.path),
        BlobSide::Index => format!(":0:{}", p.path),
        BlobSide::Base => format!(":1:{}", p.path),
        BlobSide::Ours => format!(":2:{}", p.path),
        BlobSide::Theirs => format!(":3:{}", p.path),
    };
    let size = ["cat-file", "-s", &name].map(String::from).to_vec();
    let Ok(out) = read(&root, size).await? else {
        return Ok(Blob::default());
    };
    let bytes: u64 = String::from_utf8_lossy(&out).trim().parse().unwrap_or(0);
    let none = Blob {
        text: None,
        bytes: Some(bytes),
        next_byte: None,
    };
    if bytes > BLOB_MAX {
        return Ok(none);
    }
    let args = ["cat-file", "blob", &name].map(String::from).to_vec();
    let out = read(&root, args)
        .await?
        .map_err(|e| failed(e.message().to_owned()))?;
    let Ok(text) = String::from_utf8(out) else {
        return Ok(none);
    };
    if text.contains('\0') {
        return Ok(none);
    }
    let mut from =
        usize::try_from(p.from_byte.unwrap_or(0)).map_or(text.len(), |n| n.min(text.len()));
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let most = p
        .max_bytes
        .unwrap_or(scm::BLOB_DEFAULT_BYTES)
        .clamp(4, scm::BLOB_DEFAULT_BYTES);
    let mut to = from.saturating_add(most as usize).min(text.len());
    while !text.is_char_boundary(to) {
        to -= 1;
    }
    Ok(Blob {
        text: Some(text[from..to].to_owned()),
        bytes: Some(bytes),
        next_byte: (to < text.len()).then_some(to as u64),
    })
}

/// `git/checkout`: a new branch (CREATE), a remote one as a local branch tracking it, else the branch.
pub async fn checkout(shell: &ShellEnv, p: Checkout) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let branch = p.branch.clone();
    let r = root.clone();
    let remote_only = !p.create
        && crate::clock::blocking(move |b| {
            let is = |r#ref: &str| {
                run::git(
                    b,
                    &r,
                    As::Reader,
                    &["show-ref", "--verify", "-q", r#ref],
                    None,
                    Some(LOCAL),
                    None,
                )
                .is_ok()
            };
            !is(&format!("refs/heads/{branch}")) && is(&format!("refs/remotes/{branch}"))
        })
        .await
        .unwrap_or(false);
    let args: Vec<String> = if p.create {
        vec!["switch".into(), "-c".into(), p.branch]
    } else if remote_only {
        vec!["switch".into(), "--track".into(), p.branch]
    } else {
        vec!["switch".into(), p.branch]
    };
    user_git(shell, root, args, None).await?;
    Ok(true)
}

/// `git/delete-branch`.
pub async fn delete_branch(shell: &ShellEnv, p: DeleteBranch) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let flag = if p.force { "-D" } else { "-d" };
    user_git(
        shell,
        root,
        vec!["branch".into(), flag.into(), p.branch],
        None,
    )
    .await?;
    Ok(true)
}

/// `git/stash`.
pub async fn stash(shell: &ShellEnv, p: Stash) -> Result<bool, Error> {
    let root = repo_root(p.root.as_str()).await?;
    let args: Vec<String> = match p.op {
        StashOp::Push => vec!["stash".into(), "push".into(), "--include-untracked".into()],
        StashOp::Pop => vec!["stash".into(), "pop".into()],
    };
    user_git(shell, root, args, None).await?;
    Ok(true)
}
