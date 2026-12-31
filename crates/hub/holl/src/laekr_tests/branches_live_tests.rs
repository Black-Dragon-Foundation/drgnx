//! Fork from here, compare, take across and redo on live sessions of the mock agent (`ratatoskr-mock acp --state`,
//! real processes) in a real git repository (pattern C: each step waits for the mock's answer, its log or the step
//! bus, never a time).  The history's times are the steps' own, read from the store, so where a record falls against
//! a step is fixed, not raced.

use crate::agents::session::attach_tests::Fx;
use crate::laekr_tests::revert_live_tests::{
    FIVE, Live, base_repo, git_on, head, prompted, row_acp, streams_on, turn, turn_end, user,
};
use laekr::undo::branches::*;
use laekr::undo::revert::apply;
use runstav::methods::agents::StartParams;
use runstav::methods::history as w;
use runstav::methods::history::RestoreLevel;
use serde_json::json;
use std::path::Path;
use stjorn::host::Host;

/// A real start under Autonomous of an agent with no lock that drgnx holds: it can only chat, and a write in the
/// project that it tries writes nothing.
#[test]
fn an_agent_with_no_lock_writes_nothing_in_autonomous() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        repo(&fx).await;
        fx.front
            .matrix()
            .apply_setting(&json!({"preset": "autonomous"}))
            .unwrap();
        let locked = start_as(&fx, "mock-claude").await;
        assert!(!fx.front.matrix().capped(&locked));
        let sid = start_as(&fx, "mock-agy").await;
        assert!(fx.front.matrix().capped(&sid));
        turn(&fx.front, &sid, "fs:write b.txt one\\n").await;
        let made = fx.work().join("b.txt");
        let text = crate::clock::blocking(move |b| eitri::fs::read_to_string(b, &made).ok()).await;
        assert_eq!(text.unwrap(), None, "the write went through");
        fx.front.end_now().await;
    })
}

/// A worker's session in a repository, and after its start a deny file that cannot be read.
async fn under_a_broken_list() -> (Fx, String) {
    let fx = Fx::open().await;
    repo(&fx).await;
    let sid = start_in(&fx, "mock-claude", Some("worker")).await;
    let list = fx.dir.path().join("config").join(norn::deny::DENY_FILE);
    eitri::fs::write_async(list, "{").await.unwrap();
    (fx, sid)
}

/// Catches: a write that goes through while the deny list cannot be read, and a refusal that does not say what the
/// search says.
#[test]
fn a_write_is_refused_with_the_searchs_words_while_the_deny_list_cannot_be_read() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (fx, sid) = under_a_broken_list().await;
        turn(&fx.front, &sid, "fs:write b.txt one\\n").await;
        let made = fx.work().join("b.txt");
        let at = made.clone();
        let text = crate::clock::blocking(move |b| eitri::fs::read_to_string(b, &at).ok()).await;
        assert_eq!(text.unwrap(), None, "the write went through");
        let refused = einherjar::host::Host::why_private(&*fx.front, made).await;
        let said = refused.unwrap_err().to_string();
        assert!(said.contains("the search is stopped"), "{said}");
        assert!(said.contains("drgnx search bypass-deny"), "{said}");
        fx.front.end_now().await;
    })
}

/// Catches: a user's bypass of a broken list that holds for the search and not for a write.
#[test]
fn the_users_bypass_of_a_broken_deny_list_holds_for_a_write() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (fx, sid) = under_a_broken_list().await;
        turn(&fx.front, &sid, "fs:write b.txt one\\n").await;
        let list = einherjar::host::Host::deny_shared(&*fx.front).expect("the hub's list");
        let norn::deny::DenyState::Stopped(broken, _) = list.state() else {
            panic!("{:?}", list.state());
        };
        assert!(list.bypass(broken.mark()));
        turn(&fx.front, &sid, "fs:write b.txt one\\n").await;
        assert_eq!(fx.read("b.txt").await, "one\n");
        fx.front.end_now().await;
    })
}

async fn start_as(fx: &Fx, profile: &str) -> String {
    start_in(fx, profile, None).await
}

/// A session of PROFILE in the work folder, in the matrix column ROLE (none: a chat).
async fn start_in(fx: &Fx, profile: &str, role: Option<&str>) -> String {
    let p: StartParams =
        serde_json::from_value(json!({"profile": profile, "cwd": fx.work(), "role": role}))
            .unwrap();
    fx.front
        .core
        .agents
        .start(&fx.front, p, &user())
        .await
        .expect("a session")
        .id
}

/// A repository with `a.txt` at its first commit, and the fixture's streams started (the sessions write into them).
async fn repo(fx: &Fx) {
    streams_on(fx).await;
    base_repo(fx).await;
}

async fn fork_at(fx: &Fx, sid: &str, seq: i64, message: &str) -> w::Forked {
    fork(
        &fx.front,
        &user(),
        w::ForkParams {
            session: sid.into(),
            seq,
            message: message.into(),
            profile: None,
        },
    )
    .await
    .expect("a fork")
}

/// SID's steps: `(seq, message_id, start, end)`.
async fn steps(fx: &Fx, sid: &str) -> Vec<(i64, Option<String>, f64, Option<f64>)> {
    let key = format!("session:{sid}");
    fx.front
        .writer
        .db
        .read(move |c| norn::read::steps::for_session(c, &key, 0))
        .await
        .unwrap()
        .into_iter()
        .map(|s| (s.seq, s.message_id, s.start, s.end))
        .collect()
}

/// The takes of the trunk of `branch` that session `sid` caused (not the undo's), as `(list index, step, writer name)`;
/// none while the branch has no stream.
async fn takes_of(fx: &Fx, branch: &str, sid: &str) -> Vec<(usize, Option<String>, String)> {
    let svc = laekr::streams::service_of(&fx.front).unwrap();
    let (branch, sid) = (branch.to_owned(), sid.to_owned());
    svc.call(
        move |b, st| -> villa::Result<Vec<(usize, Option<String>, String)>> {
            let Some(s) = st
                .streams()?
                .into_iter()
                .find(|s| s.branch.as_deref() == Some(branch.as_str()))
            else {
                return Ok(Vec::new());
            };
            let mut out = Vec::new();
            for t in st.takes(b, s.id)? {
                if t.cause.session.as_deref() == Some(sid.as_str())
                    && t.cause.step.as_deref() != Some("undo")
                {
                    let who = st
                        .writer_at(b, s.id, t.index)?
                        .and_then(|w| st.writer_of(w))
                        .map(|spec| spec.name)
                        .unwrap_or_default();
                    out.push((t.index, t.cause.step, who));
                }
            }
            Ok(out)
        },
    )
    .await
    .unwrap()
    .unwrap()
}

/// The key of branch `name` as the one repository of this test has a trunk of it.
fn repo_branch_of(st: &spor::Store, name: &str) -> spor::RepoBranch {
    let trunk = st
        .streams()
        .unwrap()
        .into_iter()
        .find(|s| s.branch.as_deref() == Some(name))
        .expect("a trunk of that branch");
    spor::RepoBranch {
        repo: trunk.repo.expect("its repository"),
        name: name.to_owned(),
    }
}

/// The text of `rel` in the trunk of `branch`.
async fn stream_text(fx: &Fx, branch: &str, rel: &str) -> Option<String> {
    let svc = laekr::streams::service_of(&fx.front).unwrap();
    let (branch, rel) = (branch.to_owned(), rel.to_owned());
    svc.call(move |b, st| -> villa::Result<Option<String>> {
        let s = st.trunk(&repo_branch_of(st, &branch))?;
        Ok(st
            .text(b, s, Path::new(&rel))?
            .map(|t| String::from_utf8_lossy(&t).into_owned()))
    })
    .await
    .unwrap()
    .unwrap()
}

/// The second agent starts from the step: its tree is the step's checkpoint, its conversation is the source's forked
/// at the step's message and told the user's message, the source runs on untouched, and the history has one fork.
#[test]
fn second_agent_runs_from_the_checkpoint() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let edited = l.fx.read("a.txt").await;
        let src_acp = row_acp(&l.fx, &l.sid).await.unwrap();
        let f = fork_at(&l.fx, &l.sid, l.target, "try it the other way").await;
        assert_ne!(f.id, l.sid);
        assert_eq!(f.level, RestoreLevel::Message);
        assert_ne!(f.branch, f.source_branch);
        assert_eq!(
            eitri::fs::read_to_string_async(Path::new(&f.path).join("a.txt"))
                .await
                .unwrap(),
            FIVE
        );
        assert_eq!(l.fx.read("a.txt").await, edited, "the source's files stay");
        // the cut: the last message at or before the step
        let cut = steps(&l.fx, &l.sid)
            .await
            .into_iter()
            .filter(|s| s.0 <= l.target)
            .filter_map(|s| s.1)
            .next_back();
        let forks = l.fx.logged("a.log", "session/fork").await;
        assert_eq!(forks.len(), 1, "{forks:?}");
        assert_eq!(
            (&forks[0]["from"], &forks[0]["messageId"]),
            (&json!(src_acp), &json!(cut))
        );
        let b = row_acp(&l.fx, &f.id).await.unwrap();
        let prompts = prompted(&l.fx, "try it the other way").await;
        assert!(
            prompts
                .iter()
                .any(|p| p["sessionId"] == json!(b) && p["text"] == json!("try it the other way")),
            "{prompts:?}"
        );
        let src = l.fx.front.core.agents.find_process(&l.sid).unwrap();
        assert!(!src.is_closed());
        assert_eq!(
            row_acp(&l.fx, &l.sid).await.as_deref(),
            Some(src_acp.as_str())
        );
        // the history of the fork: its branch has a stream of its own
        let svc = laekr::streams::service_of(&l.fx.front).unwrap();
        let known = svc
            .call({
                let branch = f.branch.clone();
                move |_b, st| -> villa::Result<bool> {
                    Ok(st
                        .streams()?
                        .iter()
                        .any(|s| s.branch.as_deref() == Some(branch.as_str())))
                }
            })
            .await
            .unwrap()
            .unwrap();
        assert!(known, "the fork's branch {} has a stream", f.branch);
        l.fx.front.end_now().await;
    })
}

/// A Codex fork in its new tree marks that tree untrusted, so a `.codex/config.toml` there is not loaded as the user's
/// (codex-acp reads `projects."<cwd>".trust_level`; the lock puts it in the `CODEX_CONFIG` its process starts with, and
/// the mock logs that config).
#[test]
fn codex_new_cwd_is_marked_untrusted() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        repo(&fx).await;
        let sid = start_as(&fx, "mock-codex").await;
        turn(&fx.front, &sid, "zero").await;
        let target = turn(&fx.front, &sid, "one").await;
        let f = fork_at(&fx, &sid, target, "go on").await;
        let configs = fx.logged("c.log", "codex_config").await;
        assert_eq!(
            configs
                .last()
                .map(|c| &c["config"]["projects"][f.path.as_str()]["trust_level"]),
            Some(&json!("untrusted")),
            "{} in {configs:?}",
            f.path
        );
        fx.front.end_now().await;
    })
}

/// The entities of a task, a job, a proposal or an exec, and the `jtask` rows: what a fork never makes.
async fn work_rows(fx: &Fx) -> (i64, i64) {
    fx.front
        .writer
        .db
        .read(|c| {
            let ents = c.query_row(
                "select count(*) from entity where kind in ('task', 'job', 'proposal', 'exec', 'card')",
                [],
                |r| r.get(0),
            )?;
            let tasks = c
                .query_row("select count(*) from jtask", [], |r| r.get(0))
                .unwrap_or(0);
            Ok((ents, tasks))
        })
        .await
        .unwrap()
}

/// A fork is the user's own act: no task, no job, no proposal or card, and the new session works on nothing.
#[test]
fn has_no_task_or_job() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let before = work_rows(&l.fx).await;
        let f = fork_at(&l.fx, &l.sid, l.target, "go on").await;
        assert_eq!(work_rows(&l.fx).await, before);
        assert!(
            l.fx.front
                .core
                .exec
                .list(Some(&f.id), false)
                .await
                .unwrap()
                .is_empty()
        );
        let key = format!("session:{}", f.id);
        let works_on: i64 =
            l.fx.front
                .writer
                .db
                .read(move |c| {
                    Ok(c.query_row(
                        "select count(*) from link l join entity s on s.n = l.src \
                 where s.id = ?1 and l.kind = 'works_on'",
                        [&key],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
        assert_eq!(works_on, 0);
        l.fx.front.end_now().await;
    })
}

/// A fork whose branches differ in `b.txt`.
struct Two {
    fx: Fx,
    sid: String,
    f: w::Forked,
}

/// The source agent (a worker) wrote `b.txt` as "one\n" in the turn before the step and "one\ntwo\n" in the turn after
/// it; the fork's agent wrote "one\nthree\n" in its tree in its first turn.  Every write is the agent's own
/// `fs/write_text_file`, served and recorded by the session's handler.
async fn two() -> Two {
    let fx = Fx::open().await;
    repo(&fx).await;
    let sid = start_in(&fx, "mock-claude", Some("worker")).await;
    turn(&fx.front, &sid, "fs:write b.txt one\\n").await;
    assert_eq!(fx.read("b.txt").await, "one\n", "the handler wrote it");
    let target = turn(&fx.front, &sid, "one").await;
    turn(&fx.front, &sid, "fs:write b.txt one\\ntwo\\n").await;
    let mut steps = fx.front.core.agents.subscribe_steps();
    let f = fork_at(&fx, &sid, target, "fs:write b.txt one\\nthree\\n").await;
    turn_end(&mut steps, &f.id).await;
    assert_eq!(
        eitri::fs::read_to_string_async(Path::new(&f.path).join("b.txt"))
            .await
            .unwrap(),
        "one\nthree\n",
        "the fork's agent wrote over the checkpoint"
    );
    Two { fx, sid, f }
}

/// Every write the handler serves is in the streams before the file is written: one take per write, by the agent's
/// writer, caused by its session, the document's text the written text.
#[test]
fn the_handlers_writes_are_the_agents_records() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let t = two().await;
        let mine = takes_of(&t.fx, "main", &t.sid).await;
        assert_eq!(mine.len(), 2, "{mine:?}");
        assert_eq!(
            stream_text(&t.fx, "main", "b.txt").await.as_deref(),
            Some("one\ntwo\n")
        );
        assert_eq!(mine[0].2, t.sid, "the writer is the agent's session");
        t.fx.front.end_now().await;
    })
}

async fn compared(t: &Two, a: &str, b: &str) -> w::Compared {
    compare(
        &t.fx.front,
        &user(),
        w::CompareParams {
            worktree: t.fx.work().display().to_string(),
            a: a.into(),
            b: b.into(),
            limit: Some(w::HUNKS_MAX_LIMIT),
            cursor: None,
        },
    )
    .await
    .unwrap()
}

/// Compare names, per hunk, who wrote the text and in which record and step: the fork's agent for the fork's text,
/// the source's for the source's.
#[test]
fn compare_names_author_and_step() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let t = two().await;
        let c = compared(&t, &t.f.source_branch, &t.f.branch).await;
        assert_eq!(c.files.len(), 1, "{c:?}");
        assert_eq!(c.files[0].path, "b.txt");
        let [h] = &c.files[0].hunks[..] else {
            panic!("one hunk: {c:?}")
        };
        assert_eq!(
            (h.ours_text.as_str(), h.theirs_text.as_str()),
            ("two\n", "three\n")
        );
        assert_eq!(h.author, Some(json!({"kind": "agent", "session": t.f.id})));
        // the write's step is not known yet when it is recorded (its row is written when the step ends): its session is
        assert_eq!(h.session.as_deref(), Some(t.f.id.as_str()));
        assert!(h.record.is_some());
        let back = compared(&t, &t.f.branch, &t.f.source_branch).await;
        let h = &back.files[0].hunks[0];
        assert_eq!(h.theirs_text, "two\n");
        assert_eq!(h.author, Some(json!({"kind": "agent", "session": t.sid})));
        assert_eq!(h.session.as_deref(), Some(t.sid.as_str()));
        t.fx.front.end_now().await;
    })
}

/// Dropping a fork stops its agent and removes its tree; its branch is frozen, kept for compare.
#[test]
fn drop_frees_the_tree_and_keeps_compare() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let t = two().await;
        let before = compared(&t, &t.f.source_branch, &t.f.branch).await;
        drop_fork(
            &t.fx.front,
            &user(),
            w::ForkDropParams { id: t.f.id.clone() },
        )
        .await
        .unwrap();
        assert!(!eitri::fs::present_async(&Path::new(&t.f.path)).await);
        let life = crate::agents::session::store::read(&t.fx.runtime, &t.f.id)
            .await
            .unwrap()
            .map(|r| r.life);
        assert!(
            matches!(life, Some(crate::agents::session::life::Life::Ended { .. })),
            "the fork's agent ended, its row a tombstone: {life:?}"
        );
        let listed = git_on(&t.fx.work(), &["worktree", "list", "--porcelain"]).await;
        assert!(!listed.contains(&t.f.path), "{listed}");
        assert_eq!(compared(&t, &t.f.source_branch, &t.f.branch).await, before);
        assert_eq!(
            stream_text(&t.fx, &t.f.branch, "b.txt").await.as_deref(),
            Some("one\nthree\n"),
            "the fork's stream is kept for compare"
        );
        assert!(
            !t.fx
                .front
                .core
                .agents
                .find_process(&t.sid)
                .unwrap()
                .is_closed()
        );
        // the source is no fork
        let r = drop_fork(
            &t.fx.front,
            &user(),
            w::ForkDropParams { id: t.sid.clone() },
        )
        .await;
        assert!(r.is_err(), "{r:?}");
        t.fx.front.end_now().await;
    })
}

/// Take across: a whole hunk of the fork into the source's tree as the user's new text; part of a hunk is refused,
/// and a file that differs from its history on disk is never overwritten.
#[test]
fn take_writes_whole_hunks_into_the_worktree() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let t = two().await;
        let wt = t.fx.work();
        let c = compared(&t, &t.f.source_branch, &t.f.branch).await;
        let h = &c.files[0].hunks[0];
        let taking = |end: i64| w::TakeParams {
            from: t.f.branch.clone(),
            worktree: wt.to_string_lossy().into_owned(),
            hunks: vec![w::TakeHunk {
                path: "b.txt".into(),
                theirs_start: h.theirs_start,
                theirs_end: end,
            }],
        };
        let part = take(&t.fx.front, &user(), taking(h.theirs_end - 1)).await;
        assert!(part.is_err(), "{part:?}");
        eitri::fs::write_async(wt.join("b.txt"), "mine\n")
            .await
            .unwrap();
        let r = take(&t.fx.front, &user(), taking(h.theirs_end)).await;
        assert!(
            r.as_ref().is_err_and(|e| e.message.contains("stale")),
            "{r:?}"
        );
        assert_eq!(t.fx.read("b.txt").await, "mine\n");
        eitri::fs::write_async(wt.join("b.txt"), "one\ntwo\n")
            .await
            .unwrap();
        let r = take(&t.fx.front, &user(), taking(h.theirs_end))
            .await
            .unwrap();
        assert_eq!(r.written, ["b.txt"]);
        assert_eq!((r.written_total, r.skipped_total), (1, 0));
        assert_eq!(t.fx.read("b.txt").await, "one\nthree\n");
        // the take is one take of the user in the source's trunk, named by the branch it came from, at the record `r.op`
        let svc = laekr::streams::service_of(&t.fx.front).unwrap();
        let (op, from) = (usize::try_from(r.op).unwrap(), t.f.branch.clone());
        let found = svc
            .call(move |b, st| -> villa::Result<bool> {
                let s = st.trunk(&repo_branch_of(st, "main"))?;
                Ok(st.takes(b, s)?.iter().any(|k| {
                    k.index == op
                        && k.cause.step.as_deref() == Some(format!("take:{from}").as_str())
                }))
            })
            .await
            .unwrap()
            .unwrap();
        assert!(found, "no take {op} of the trunk is the take across");
        t.fx.front.end_now().await;
    })
}

async fn reverted(l: &Live) -> w::Applied {
    let card = l.preview().await;
    apply(
        &l.fx.front,
        &user(),
        w::RevertApplyParams {
            preview_id: card.preview_id,
            mode: None,
            choices: vec![],
            message: None,
        },
    )
    .await
    .unwrap()
}

async fn redone(l: &Live, op: i64) -> w::Redone {
    redo(
        &l.fx.front,
        &user(),
        w::RedoParams {
            session: l.sid.clone(),
            op,
        },
    )
    .await
    .unwrap()
}

/// Redo puts back what the revert undid, merged with the user's later edit that does not meet it: one `redo` record
/// naming the revert, one forward commit, and the agent told by a message (its conversation is not restored).
#[test]
fn redo_puts_back_what_the_revert_undid() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let edited = l.fx.read("a.txt").await;
        let a = reverted(&l).await;
        assert_eq!(l.fx.read("a.txt").await, FIVE);
        eitri::fs::write_async(l.wt().join("a.txt"), FIVE.replace("l1", "L1"))
            .await
            .unwrap();
        let head_was = head(l.wt()).await;
        let r = redone(&l, a.op).await;
        assert_eq!(l.fx.read("a.txt").await, edited.replace("l1", "L1"));
        assert_eq!(r.written, ["a.txt"]);
        assert_eq!((r.written_total, r.skipped_total), (1, 0));
        assert!(r.commit.is_some() && head(l.wt()).await != head_was);
        // the redo is takes of the streams with the cause `redo:<row id>`, the first at the record `r.op`
        let key = a.undone.replace("refs/drgnx/undone/", "redo:");
        let svc = laekr::streams::service_of(&l.fx.front).unwrap();
        let firsts = svc
            .call(move |b, st| -> villa::Result<Vec<usize>> {
                let mut v = Vec::new();
                for s in st.streams()? {
                    for t in st.takes(b, s.id)? {
                        if t.cause.step.as_deref() == Some(key.as_str()) {
                            v.push(t.index);
                        }
                    }
                }
                Ok(v)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(firsts.first().copied(), usize::try_from(r.op).ok());
        let acp = row_acp(&l.fx, &l.sid).await.unwrap();
        let prompts = prompted(&l.fx, "redid").await;
        assert!(
            prompts.iter().any(|p| p["sessionId"] == json!(acp)
                && p["text"].as_str().is_some_and(|t| t.contains("redid"))),
            "{prompts:?}"
        );
        l.fx.front.end_now().await;
    })
}

/// A later edit of the user's that meets what the redo would put back stays, listed `edited-later`.
#[test]
fn redo_keeps_the_users_conflicting_edit() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let a = reverted(&l).await;
        let mine = format!("{FIVE}mine\n");
        eitri::fs::write_async(l.wt().join("a.txt"), &mine)
            .await
            .unwrap();
        let r = redone(&l, a.op).await;
        assert_eq!(l.fx.read("a.txt").await, mine);
        assert!(r.written.is_empty(), "{r:?}");
        assert_eq!(
            r.skipped,
            [w::RevertSkipped {
                path: "a.txt".into(),
                reason: "edited-later".into()
            }]
        );
        // only a revert is redone
        let other = redo(
            &l.fx.front,
            &user(),
            w::RedoParams {
                session: l.sid.clone(),
                op: r.op,
            },
        )
        .await;
        assert!(other.is_err(), "{other:?}");
        l.fx.front.end_now().await;
    })
}
