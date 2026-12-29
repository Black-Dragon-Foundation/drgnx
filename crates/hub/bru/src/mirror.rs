//! The `stream/<task>` mirror ref, and its push.
//!
//! - `mirror` writes `refs/heads/stream/<slug>` and no other ref. The slug is plain: letters, digits, `.`, `_` and `-`,
//!   not starting with `.` or `-`, with no `..`.
//! - `push_mirror` sends that one ref to the one remote the setting `streams.mirror-remote` names, and only after the
//!   repository's own `pre-commit` hook (its leak rules) has passed on it. With no remote named, nothing leaves.

use std::ffi::OsStr;
use std::time::Duration;

use draugr::git::{GitCall, Place};
use draugr::spawn::Spec;
use gix::refs::transaction::PreviousValue;
use skra::StreamId;
use spor::Store;

use crate::io_err;
use crate::snapshot::{commit_of, tree_of};

/// What a push did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// No remote is named: the mirror stays in this repository.
    LocalOnly,
    /// The mirror ref went to this remote.
    Pushed { remote: String },
}

/// How long the leak check may run, and how long a push may.
const HOOK_DEADLINE: Duration = Duration::from_secs(120);
const PUSH_DEADLINE: Duration = Duration::from_secs(300);

/// A name part of a ref or a remote: plain characters only.
fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !s.starts_with(['.', '-'])
        && !s.ends_with(['.'])
        && !s.contains("..")
        && !s.ends_with(".lock")
}

fn ref_of(slug: &str) -> villa::Result<String> {
    if !plain_name(slug) {
        return Err(villa::Error::invalid(format!(
            "the mirror name {slug:?} is not a plain name"
        )));
    }
    Ok(format!("refs/heads/stream/{slug}"))
}

fn tip_of(repo: &gix::Repository, name: &str) -> villa::Result<Option<gix::ObjectId>> {
    let found = repo
        .try_find_reference(name)
        .map_err(io_err("looking up a git ref failed"))?;
    Ok(found.and_then(|r| r.target().try_id().map(ToOwned::to_owned)))
}

/// Updates `refs/heads/stream/<task_slug>` to a snapshot of stream `s` and no other ref. The commit chains onto the
/// ref's last one; when the files are the same as in that commit, the ref stays and its commit is the answer.
///
/// Only tests can call it (feature `test-hooks`): see [`crate::snapshot`].
#[cfg(any(test, feature = "test-hooks"))]
pub fn mirror(
    b: &saman::Blocking,
    repo: &gix::Repository,
    st: &mut Store,
    s: StreamId,
    task_slug: &str,
) -> villa::Result<gix::ObjectId> {
    let name = ref_of(task_slug)?;
    let parent = tip_of(repo, &name)?;
    let tree = tree_of(b, repo, st, s, parent)?;
    if let Some(p) = parent {
        let ptree = repo
            .find_commit(p)
            .map_err(io_err("reading a git commit failed"))?
            .tree_id()
            .map_err(io_err("reading a git commit failed"))?
            .detach();
        if ptree == tree {
            return Ok(p);
        }
    }
    let id = commit_of(repo, tree, parent, &format!("stream {task_slug}"))?;
    // the ref's log needs a committer: the repository's own, or git's generic one when it has none
    let mut with_committer = repo.clone();
    with_committer
        .committer_or_set_generic_fallback()
        .map_err(io_err("finding a committer failed"))?;
    with_committer
        .reference(name.as_str(), id, PreviousValue::Any, "bru: mirror")
        .map_err(io_err("updating the mirror ref failed"))?;
    Ok(id)
}

/// The environment of a child of the bridge: a few names of this process, the repository, and `extra`.
fn env_of(
    repo: &gix::Repository,
    extra: &[(&str, &OsStr)],
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut set: Vec<(&str, &OsStr)> = vec![("GIT_DIR", repo.git_dir().as_os_str())];
    set.extend_from_slice(extra);
    draugr::env::build(
        &["PATH", stig::HOME_VAR, "USER", "LANG", "SSH_AUTH_SOCK"],
        &[],
        &set,
    )
}

/// The repository's `pre-commit` hook, if it has one, run on the mirror ref: its non-zero exit refuses the push.
fn leak_check(
    b: &saman::Blocking,
    repo: &gix::Repository,
    name: &str,
    commit: gix::ObjectId,
) -> villa::Result<()> {
    let hook = repo.git_dir().join("hooks").join("pre-commit");
    if !eitri::fs::is_file(b, &hook) {
        return Ok(());
    }
    let id = commit.to_string();
    let spec = Spec {
        program: hook,
        args: vec![],
        env: env_of(
            repo,
            &[
                ("BRU_MIRROR_REF", OsStr::new(name)),
                ("BRU_MIRROR_COMMIT", OsStr::new(&id)),
            ],
        ),
        cwd: Some(repo.workdir().unwrap_or(repo.git_dir()).to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out =
        draugr::run::run(b, spec, HOOK_DEADLINE).map_err(io_err("the leak check did not run"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(villa::Error::refused(format!(
        "the leak check refused the push: {}",
        out.stderr_text().trim()
    )))
}

/// Pushes the mirror ref `stream/<task_slug>` to `remote` (the setting `streams.mirror-remote`), after the
/// repository's leak check. `None` pushes nothing. A name that is not a remote of this repository is refused.
pub fn push_mirror(
    b: &saman::Blocking,
    repo: &gix::Repository,
    task_slug: &str,
    remote: Option<&str>,
) -> villa::Result<Pushed> {
    let name = ref_of(task_slug)?;
    let Some(remote) = remote else {
        return Ok(Pushed::LocalOnly);
    };
    if !plain_name(remote) {
        return Err(villa::Error::invalid(format!(
            "the remote name {remote:?} is not a plain name"
        )));
    }
    repo.find_remote(remote).map_err(|_| {
        villa::Error::invalid(format!("{remote:?} is not a remote of this repository"))
    })?;
    let Some(tip) = tip_of(repo, &name)? else {
        return Err(villa::Error::invalid(format!(
            "{name} does not exist: mirror first"
        )));
    };
    leak_check(b, repo, &name, tip)?;
    let refspec = format!("{name}:{name}");
    let call = GitCall {
        place: Place::Trusted { read_only: false },
        allow_protocols: vec!["file", "https", "ssh"],
        args: ["push", remote, refspec.as_str()]
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect(),
    };
    let (argv, mut env) =
        draugr::git::command(&call).map_err(|e| villa::Error::refused(e.to_string()))?;
    let program = draugr::git::git_program(b)
        .map_err(|e| villa::Error::unavailable(format!("no trusted git: {e}")))?;
    let mut all = env_of(repo, &[]);
    all.append(&mut env);
    let spec = Spec {
        program: program.path,
        args: argv,
        env: all,
        cwd: Some(repo.workdir().unwrap_or(repo.git_dir()).to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = draugr::run::run(b, spec, PUSH_DEADLINE).map_err(io_err("git push did not run"))?;
    if !out.status.success() {
        return Err(villa::Error::unavailable(format!(
            "git push to {remote} failed: {}",
            out.stderr_text().trim()
        )));
    }
    Ok(Pushed::Pushed {
        remote: remote.into(),
    })
}
