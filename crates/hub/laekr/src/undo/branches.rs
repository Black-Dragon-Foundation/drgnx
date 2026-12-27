//! Fork from here (`docs/develop/hub.md`, "Fork from here"), and the branches a fork makes.  `history/fork` starts a
//! second agent in its own tree at a step's checkpoint (`tree::fork_tree`), its history branch at the step's record
//! (a stream of its own, seeded from the source's at the cut: `streams::branches`) and its conversation forked there
//! (`rewind::fork_conversation`); no task, no job, no approval: a direct act of the user's.  `history/fork/drop` ends
//! it, `history/compare` and `history/take` work across two branches' streams, `history/redo` puts back what a revert
//! undid.  All user only.
//!
//! The user's work is never overwritten: a take refuses a file whose disk differs from what its stream holds, and a
//! redo merges with the user's later edit or leaves the file, listed `edited-later`.

use super::Left;
use super::revert::{self, Merge, refused, user_only};
use crate::host::Host;
use crate::snapshot;
use einherjar::rewind::{self, Target};
use einherjar::session::{self, internal, invalid};
use fylgja::queue::Origin;
use runstav::methods::history as w;
use runstav::wire::Error;
use serde_json::json;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use stofn::caller::Caller;

fn hub_dir(f: &dyn Host) -> Result<PathBuf, Error> {
    f.dirs()
        .get()
        .map(|d| d.hub.clone())
        .ok_or_else(|| internal("the hub has no state folder"))
}

/// The streams' error as the wire says it: a refusal (a stale file) keeps its code, the rest is invalid or internal.
fn store(e: villa::Error) -> Error {
    match e.kind() {
        villa::Kind::Refused => refused(revert::STALE, e.message()),
        villa::Kind::Invalid => invalid("history", e.message()),
        _ => internal(e.to_string()),
    }
}

/// The streams service, or the wire's error while it is not started.
fn streams(f: &dyn Host) -> Result<std::sync::Arc<crate::streams::Service>, Error> {
    crate::streams::service_of(f).ok_or_else(|| internal("the streams are not started"))
}

/// F on a blocking thread (the store and git block).
async fn blocking<R: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> Result<R, Error> + Send + 'static,
) -> Result<R, Error> {
    crate::clock::blocking(f)
        .await
        .map_err(|e| internal(e.to_string()))?
}

async fn step_of(f: &dyn Host, t: &Target) -> Result<norn::read::steps::Step, Error> {
    let (key, seq) = (format!("session:{}", t.sid), t.seq);
    f.writer()
        .db
        .read(move |c| {
            Ok(norn::read::steps::for_session(c, &key, seq - 1)?
                .into_iter()
                .find(|s| s.seq == seq))
        })
        .await
        .map_err(|e| internal(format!("the session's step: {e}")))?
        .ok_or_else(|| invalid("seq", format!("session {} has no step {}", t.sid, t.seq)))
}

/// The trusted repository a fork of session SID's work was made in, as `tree::fork_tree` chose it: the worktree's
/// recorded repository, else the source's own folder when no sandboxed agent worked there.
async fn source_repo(f: &dyn Host, sid: &str) -> Option<PathBuf> {
    let (_, cwd, _) = rewind::source_of(f.agent_hub(), f, sid).await.ok()?;
    let cw = cwd.to_string_lossy().into_owned();
    let base = f
        .writer()
        .db
        .read(move |c| norn::read::work::base(c, &cw))
        .await
        .ok()?;
    match base {
        Some(b) => Some(PathBuf::from(b.repo)),
        None if !f.runs().git().is_touched(&cwd).await.unwrap_or(true) => Some(cwd),
        None => None,
    }
}

/// A fork's tree PATH removed: a linked worktree through the trusted REPO's git (`worktree remove --force`, then
/// `worktree prune`; never git in the tree, whose `.git` its agent wrote), then whatever is left (`remove_dir_all`
/// follows no link).
async fn remove_tree(repo: Option<PathBuf>, path: &Path) {
    let p = path.to_path_buf();
    annall::done(
        crate::clock::blocking(move |b| {
            let git = |args: &[&std::ffi::OsStr]| {
                if let Some(r) = &repo {
                    annall::done(
                        crate::proc::Command::new("git")
                            .arg("-C")
                            .arg(r)
                            .args(args)
                            .env("GIT_TERMINAL_PROMPT", "0")
                            .stdin(std::process::Stdio::null())
                            .output(b),
                        "std::process::Command::new",
                    );
                }
            };
            git(&[
                "worktree".as_ref(),
                "remove".as_ref(),
                "--force".as_ref(),
                p.as_os_str(),
            ]);
            if eitri::fs::present(b, &p)
                && let Err(e) = eitri::fs::remove_dir_all(b, &p)
            {
                tracing::warn!(path = %p.display(), "the fork's tree is not removed: {e}");
            }
            git(&["worktree".as_ref(), "prune".as_ref()]);
        })
        .await,
        "crate::clock::blocking",
    );
}

/// The fork's history: its checkout opened on its branch NEW_BRANCH (so its session's writes land in the branch's trunk), and
/// the trunk started from the source SRC's texts as they were at the cut of the step of target T. The source's branch.
async fn branch_fork(
    f: &dyn Host,
    t: &Target,
    src: &Path,
    dst: &Path,
    new_branch: &str,
) -> Result<String, Error> {
    let svc = streams(f)?;
    let source = svc
        .repo_branch_at(src)
        .await
        .ok_or_else(|| invalid("session", format!("{} follows no branch", src.display())))?;
    svc.open_project(dst, new_branch)
        .await
        .map_err(|e| internal(e.to_string()))?;
    // the new checkout is a worktree of the source's repository
    let nb = spor::RepoBranch {
        repo: source.repo.clone(),
        name: new_branch.to_owned(),
    };
    let (s2, sid, seq) = (source.clone(), t.sid.clone(), t.seq);
    svc.call(move |b, st| crate::streams::branches::seed_fork(b, st, &s2, &sid, seq, &nb))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(source.name)
}

/// `history/fork`: the tree, the branch and the conversation, in that order; a conversation that cannot start takes
/// the tree away again and freezes the branch.
pub async fn fork(f: &dyn Host, c: &Caller, p: w::ForkParams) -> Result<w::Forked, Error> {
    user_only(c)?;
    if p.message.trim().is_empty() {
        return Err(invalid(
            "message",
            "a fork starts with your message: what the second agent is to do",
        ));
    }
    let t = Target {
        sid: p.session.trim_start_matches("session:").to_owned(),
        seq: p.seq,
    };
    let sid = session::new_sid()?;
    let stages = eykt::stages::Stages::new("history/fork", sid.as_str());
    let (_, src_cwd, _) = rewind::source_of(f.agent_hub(), f, &t.sid).await?;
    stages.at("the source");
    step_of(f, &t).await?;
    stages.at("the step");
    let tree = super::tree::fork_tree(f, &t, &sid).await?;
    stages.at("the tree");
    let branch = tree.branch.clone();
    let source_branch = match branch_fork(f, &t, &src_cwd, &tree.path, &branch).await {
        Ok(v) => v,
        Err(e) => {
            remove_tree(source_repo(f, &t.sid).await, &tree.path).await;
            return Err(e);
        }
    };
    stages.at("the branch");
    // a worker's fork works in its own tree as its source did; a chat's stays a chat (its project read-only)
    let role = f
        .agent_hub()
        .find_process(&t.sid)
        .ok()
        .map(|s| s.role())
        .filter(|r| *r == runstav::methods::matrix::Role::Worker);
    let started = rewind::fork_conversation(
        f.agent_hub(),
        f,
        c,
        &t,
        &tree.path,
        p.profile.as_deref(),
        p.message,
        Some(sid),
        role,
    )
    .await;
    stages.at("the conversation");
    match started {
        Ok((s, level)) => Ok(w::Forked {
            id: s.id,
            branch,
            source_branch,
            path: tree.path.to_string_lossy().into_owned(),
            level,
        }),
        Err(e) => {
            remove_tree(source_repo(f, &t.sid).await, &tree.path).await;
            Err(e)
        }
    }
}

/// The session SID was forked from: none when it is no fork.
async fn forked_from(f: &dyn Host, sid: &str) -> Result<Option<String>, Error> {
    let key = format!("session:{sid}");
    f.writer()
        .db
        .read(move |c| {
            Ok(c.query_row(
                "select d.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
                 where l.kind = 'forked_from' and s.id = ?1 order by l.id desc limit 1",
                [&key],
                |r| r.get::<_, String>(0),
            )
            .ok())
        })
        .await
        .map_err(|e| internal(format!("the fork's link: {e}")))
        .map(|s| s.map(|s| s.trim_start_matches("session:").to_owned()))
}

/// `history/fork/drop`: the fork's agent stopped, its tree removed (only a tree the hub made for this fork).  Its git branch
/// stays, and so does its stream, which compare reads.
pub async fn drop_fork(f: &dyn Host, c: &Caller, p: w::ForkDropParams) -> Result<w::Done, Error> {
    user_only(c)?;
    let id = p.id.trim_start_matches("session:").to_owned();
    let Some(source) = forked_from(f, &id).await? else {
        return Err(invalid("id", format!("session {id} is no fork")));
    };
    let (_, cwd, _) = rewind::source_of(f.agent_hub(), f, &id).await?;
    let sid8: String = id.chars().take(8).collect();
    let ours = cwd.to_string_lossy().contains(&format!("fork-{sid8}"));
    if f.agent_hub().find_process(&id).is_ok()
        && let Err(e) = f.agent_hub().kill(&id).await
    {
        tracing::warn!(sid = id, "the fork's agent is not stopped: {}", e.message);
    }
    // the fork's stream stays: compare still reads it
    if eitri::fs::is_dir_async(&cwd).await && ours {
        remove_tree(source_repo(f, &source).await, &cwd).await;
    }
    Ok(w::Done { ok: true })
}

/// `history/compare`: two branches of the repository that the request's checkout is in.
pub async fn compare(f: &dyn Host, c: &Caller, p: w::CompareParams) -> Result<w::Compared, Error> {
    user_only(c)?;
    let scope = format!("history/compare|{}|{}|{}", p.worktree, p.a, p.b);
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::HUNKS_DEFAULT_LIMIT,
        w::HUNKS_MAX_LIMIT,
        &scope,
    )?;
    let svc = streams(f)?;
    let (root, a, b2) = (PathBuf::from(&p.worktree), p.a.clone(), p.b.clone());
    let whole = svc
        .call(move |b, st| crate::streams::branches::compare(b, st, &root, &a, &b2))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    // a page is a number of hunks, over all the files; each page groups its hunks by file again
    let rows: Vec<(String, w::ComparedHunk)> = whole
        .files
        .into_iter()
        .flat_map(|f| f.hunks.into_iter().map(move |h| (f.path.clone(), h)))
        .collect();
    let (rows, info) = runstav::page::page_offset(rows, &page, &scope)?;
    Ok(w::Compared {
        unknown: whole.unknown,
        files: runstav::page::group_runs(rows)
            .into_iter()
            .map(|(path, hunks)| w::ComparedFile { path, hunks })
            .collect(),
        next: info.next,
        remaining: info.remaining,
    })
}

/// REL's mode under DIR, read through `eitri` (no link followed).
fn mode_of(b: &saman::Blocking, dir: std::os::fd::BorrowedFd<'_>, rel: &str) -> Option<u32> {
    let o = eitri::open_beneath(b, dir, Path::new(rel), eitri::Kind::File).ok()?;
    let st = rustix::fs::fstat(&o.fd).ok()?;
    Some(perm_bits(st.st_mode))
}

/// The permission bits of a `stat` mode, as `u32` on every platform (`st_mode` is `u16` on macOS).
#[allow(clippy::useless_conversion)]
pub(super) fn perm_bits(mode: rustix::fs::RawMode) -> u32 {
    u32::from(mode) & 0o777
}

/// `history/take`.
pub async fn take(f: &dyn Host, c: &Caller, p: w::TakeParams) -> Result<w::Taken, Error> {
    user_only(c)?;
    if p.hunks.is_empty() {
        return Err(invalid("hunks", "nothing to take"));
    }
    for h in &p.hunks {
        if !super::tree::restorable(Path::new(&h.path), &[]) {
            return Err(invalid(
                "hunks",
                format!("protected: the hub never writes {}", h.path),
            ));
        }
    }
    let svc = streams(f)?;
    let root = PathBuf::from(&p.worktree);
    let to = svc
        .branch_at(&root)
        .await
        .ok_or_else(|| invalid("worktree", format!("{} follows no branch", p.worktree)))?;
    let Some(_held) = f.reverts().hold(&root) else {
        return Err(refused(
            "busy",
            "a revert, a redo or a take of this tree runs",
        ));
    };
    let (r2, from, hunks, key) = (
        root.clone(),
        p.from.clone(),
        p.hunks.clone(),
        format!("take:{}", p.from),
    );
    let taken = svc
        .call(move |b, st| crate::streams::branches::take(b, st, &r2, &from, &to, &hunks, &key))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    let (written, skipped, taken) = blocking(move |b| {
        let top = taken.top.dir();
        let dir =
            eitri::fs::open(b, top).map_err(|e| internal(format!("{}: {e}", top.display())))?;
        let (mut written, mut skipped) = (Vec::new(), Vec::new());
        for (rel, text) in &taken.files {
            let mode = mode_of(b, dir.as_fd(), rel).unwrap_or(0o644);
            match eitri::write_regular(b, dir.as_fd(), Path::new(rel), text.as_bytes(), mode) {
                Ok(()) => written.push(rel.clone()),
                Err(e) => skipped.push(w::RevertSkipped {
                    path: rel.clone(),
                    reason: e.to_string(),
                }),
            }
        }
        Ok((written, skipped, taken))
    })
    .await?;
    let (op, done) = (taken.op, written.clone());
    svc.call(move |_b, st| crate::streams::branches::taken_written(st, &taken, &done))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    f.broadcast(
        "history/applied",
        json!({"op": op, "paths": written, "worktree": p.worktree}),
    );
    Ok(w::Taken {
        op,
        written_total: written.len() as u64,
        written,
        skipped_total: skipped.len() as u64,
        skipped,
    })
}

/// What a redo writes: paths back from the files as the revert found them, merged texts, and the paths left.
type RedoPlan = (Vec<PathBuf>, Vec<Merge>, Vec<(PathBuf, String)>);

/// The redo of the revert that kept the files as it found them under UNDONE, from the step's CHECKPOINT: each path
/// the revert changed goes back to UNDONE's version when the user has not touched it since (it is the checkpoint's
/// still), is merged with the user's later edit where they do not meet (`merge3`: base the checkpoint's, ours the
/// user's, theirs the undone), and is left, `edited-later`, where they meet.
fn redo_plan(
    b2: &saman::Blocking,
    root: &Path,
    cwd: &Path,
    checkpoint: &str,
    undone: &str,
) -> villa::Result<RedoPlan> {
    let now = snapshot::tree_now(b2, root, cwd, cwd, &[])?;
    let (mut back, mut merges, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    let regular = |m: u32| m == 0o100644 || m == 0o100755;
    for c in snapshot::changed(b2, root, cwd, checkpoint, undone)? {
        let rel = c.path.to_string_lossy().into_owned();
        if !super::tree::restorable(&c.path, &[]) {
            skipped.push((c.path, "protected".into()));
            continue;
        }
        if c.from_mode == 0o160000 || c.to_mode == 0o160000 {
            skipped.push((c.path, "gitlink".into()));
            continue;
        }
        let id = |t: &str| snapshot::blob_id(b2, root, cwd, t, &rel);
        let (n, k, u) = (id(&now), id(checkpoint), id(undone));
        if n == u {
            continue;
        }
        if n == k {
            back.push(c.path);
            continue;
        }
        let text = |t: &str| {
            snapshot::blob(b2, root, cwd, t, &rel)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        };
        if regular(c.from_mode)
            && regular(c.to_mode)
            && let (Some(base), Some(ours), Some(theirs)) =
                (text(checkpoint), text(&now), text(undone))
            && let Some(merged) = spor::coarse::merge_clean(&base, &ours, &theirs)
        {
            merges.push(Merge {
                path: c.path,
                text: merged,
                mode: c.to_mode & 0o777,
            });
            continue;
        }
        skipped.push((c.path, "edited-later".into()));
    }
    Ok((back, merges, skipped))
}

/// `history/redo`: a revert's files put back, one `redo` record naming it, one forward commit, and the agent told by
/// a message (its conversation is not restored).
pub async fn redo(f: &dyn Host, c: &Caller, p: w::RedoParams) -> Result<w::Redone, Error> {
    user_only(c)?;
    let sid = p.session.trim_start_matches("session:").to_owned();
    let hubdir = hub_dir(f)?;
    let (_, cwd, _) = rewind::source_of(f.agent_hub(), f, &sid).await?;
    let svc =
        crate::streams::service_of(f).ok_or_else(|| internal("the streams are not started"))?;
    let op = p.op;
    let (row_id, saved) = crate::streams::revert::row_of_op(&svc, &sid, op)
        .await
        .ok_or_else(|| invalid("op", format!("record {op} is no revert of session {sid}")))?;
    let seq = serde_json::from_str::<revert::Saved>(&saved)
        .map_err(|e| invalid("op", format!("revert {op} names no step: {e}")))?
        .plan
        .seq;
    let Some(_held) = f.reverts().hold(&cwd) else {
        return Err(refused(
            "busy",
            "a revert, a redo or a take of this tree runs",
        ));
    };
    let root = hubdir.join("checkpoints");
    let t = Target {
        sid: sid.clone(),
        seq,
    };
    let checkpoint = match step_of(f, &t).await?.snapshot {
        Some(cp) => cp,
        None => {
            let (r, w2, s3) = (root.clone(), cwd.clone(), sid.clone());
            crate::clock::blocking(move |b| snapshot::tree_at(b, &r, &w2, &s3, seq))
                .await
                .map_err(|e| internal(e.to_string()))?
                .ok_or_else(|| refused(revert::NOT_REVERTIBLE, "the step has no checkpoint"))?
        }
    };
    let undone = format!("refs/drgnx/undone/{row_id}");
    let (r, w2, cp, ud) = (
        root.clone(),
        cwd.clone(),
        checkpoint.clone(),
        undone.clone(),
    );
    let (back, merges, left) =
        blocking(move |b| redo_plan(b, &r, &w2, &cp, &ud).map_err(internal)).await?;
    let (r, w2, ud, cp) = (
        root.clone(),
        cwd.clone(),
        undone.clone(),
        checkpoint.clone(),
    );
    let (written, mut skipped, finals) = blocking(move |b| {
        let dir =
            eitri::fs::open(b, &w2).map_err(|e| internal(format!("{}: {e}", w2.display())))?;
        // what the redo leaves at each path: the streams get it as the user's takes, so they hold the files as the redo
        // leaves them
        let modes: std::collections::HashMap<PathBuf, u32> =
            snapshot::changed(b, &r, &w2, &cp, &ud)
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.path, c.to_mode))
                .collect();
        let mut puts = Vec::new();
        for path in &back {
            let rel = path.to_string_lossy().into_owned();
            let bytes = || snapshot::blob(b, &r, &w2, &ud, &rel).ok();
            let left = match modes.get(path) {
                Some(0) => Some(Left::Gone),
                Some(0o100644 | 0o100755) => bytes().map(Left::Bytes),
                Some(0o120000) => bytes().map(|_| Left::Link),
                _ => None,
            };
            // a file the streams do not read (a link, a binary) is only written back
            if let Some(left) = left {
                puts.push((rel, left));
            }
        }
        for m in &merges {
            let rel = m.path.to_string_lossy().into_owned();
            puts.push((rel, Left::Bytes(m.text.as_bytes().to_vec())));
        }
        let finals = revert::finals_of(puts);
        let done =
            snapshot::restore_into(b, &r, &w2, &w2, &ud, Some(&back), &[]).map_err(internal)?;
        let (mut written, mut skipped) = (done.written, done.skipped);
        for m in merges {
            match eitri::write_regular(b, dir.as_fd(), &m.path, m.text.as_bytes(), m.mode) {
                Ok(()) => written.push(m.path),
                Err(e) => skipped.push((m.path, e.to_string())),
            }
        }
        Ok((written, skipped, finals))
    })
    .await?;
    skipped.extend(left);
    let branch = svc
        .repo_branch_at(&cwd)
        .await
        .ok_or_else(|| internal(format!("{} follows no branch", cwd.display())))?;
    let redone =
        crate::streams::revert::put(&svc, &branch, &sid, &format!("redo:{row_id}"), finals)
            .await
            .map_err(|e| internal(e.to_string()))?;
    let mut out = w::Redone {
        op: redone,
        written_total: written.len() as u64,
        skipped_total: skipped.len() as u64,
        written: written
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        skipped: skipped
            .into_iter()
            .map(|(p, reason)| w::RevertSkipped {
                path: p.to_string_lossy().into_owned(),
                reason,
            })
            .collect(),
        commit: None,
    };
    if !written.is_empty() {
        let subject = format!("redo of the revert to step {seq} of session {sid}");
        match super::tree::commit_in_sandbox(f, &sid, &cwd, &written, &subject).await {
            Ok(c) => out.commit = c,
            Err(e) => out.skipped.push(w::RevertSkipped {
                path: String::new(),
                reason: format!("commit: {e}"),
            }),
        }
    }
    tell_agent(f, &sid, seq, &out).await;
    f.broadcast(
        "history/applied",
        json!({"op": out.op, "paths": out.written, "worktree": cwd}),
    );
    Ok(out)
}

/// The session's agent told what the user's redo did (a message from the hub, queued behind its turn when it is
/// busy); a session not running is not told: the redo is in its record.
async fn tell_agent(f: &dyn Host, sid: &str, seq: i64, out: &w::Redone) {
    if out.written.is_empty() {
        return;
    }
    let text = format!(
        "[drgnx] The user redid what reverting you to your step {seq} undid: {} are back as they were before that \
         revert{}. Your conversation is not restored: it goes on from where the revert left it.{}",
        out.written.join(", "),
        if out.skipped.is_empty() {
            String::new()
        } else {
            format!(
                ", except {}, which the user changed since",
                out.skipped
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        out.commit
            .as_deref()
            .map(|c| format!(" The redo is commit {c}."))
            .unwrap_or_default()
    );
    // the text names files of the session's tree: the deny list is asked about them
    let dir = f.agents().worktree(sid);
    let roots = match &dir {
        Some(dir) => stjorn::cleared::roots(f, dir).await,
        None => None,
    };
    // the paths start at the session's folder
    let files = out
        .written
        .iter()
        .cloned()
        .chain(out.skipped.iter().map(|s| s.path.clone()))
        .map(|p| match &dir {
            Some(dir) => dir.join(&p).to_string_lossy().into_owned(),
            None => p,
        })
        .collect();
    let Some(roots) = roots else {
        stjorn::cleared::unplaced_card(f, sid).await;
        return;
    };
    let facts = stjorn::cleared::Facts {
        files,
        roots,
        ..Default::default()
    };
    let Some(cleared) = stjorn::cleared::judged(f, facts, text).await else {
        stjorn::cleared::held_card(f, sid).await;
        return;
    };
    if let Err(e) = f.agent_hub().prompt(sid, cleared, Origin::Hub) {
        tracing::info!(sid, "the agent is not told of the redo: {}", e.message);
    }
}
