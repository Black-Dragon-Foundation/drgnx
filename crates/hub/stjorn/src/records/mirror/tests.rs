//! A mirror's lifecycle, one row per finding of the records state review: no hand edit is lost, who wrote a change is
//! a claim (never a time window), a render never overwrites bytes it did not read, conflicts are by text, one move is
//! one transaction, and a restart reads the mirror row only.
//! test-pattern: D (a temp org folder and work.db; the file written as the user or an agent would, then the mirror's
//! move called).

use super::*;
use crate::records::adopt::tests::{
    SMALL, adopted, head_id, one, set_field, set_status, status, task_id,
};
use crate::records::fixture::{Fix, fixed};
use urdr::graph::entity::{self, Changes};
use urdr::graph::{Class, TxMeta};

const REL: &str = "docs/plans/drgnx/v.md";
const AGENT: &str = "ext:claude:1-ab";

/// The file at P with FROM replaced by TO (a save): the new text.
async fn edit(p: &Path, from: &str, to: &str) -> String {
    let text = eitri::fs::read_to_string_async(p).await.unwrap();
    assert!(text.contains(from), "{from:?} in {text:?}");
    let new = text.replacen(from, to, 1);
    eitri::fs::write_async(p, new.clone()).await.unwrap();
    new
}

async fn text(p: &Path) -> String {
    eitri::fs::read_to_string_async(p).await.unwrap()
}

async fn now(f: &Fix, p: &Path) -> Option<State> {
    state(&f.db, p).await.unwrap()
}

/// The body of task NUMBER of the plan at P.
async fn body(f: &Fix, p: &Path, number: &str) -> String {
    let id = task_id(f, p, number).await;
    one(f, "select body from entity where id = ?1", vec![id]).await
}

/// Task ID set to STATUS by the hub, as a tool would (for a hook, which has no fixture).
async fn hub_status(db: CoordDb, id: String, status: &'static str) {
    db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        let e = entity::by_id(tx.sql(), &id)?.unwrap();
        entity::update(
            tx,
            e.n,
            None,
            Changes {
                status: Some(Some(status.to_owned())),
                ..Default::default()
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

fn is_clean(s: &Option<State>) -> bool {
    matches!(s, Some(State::Clean { .. }))
}

/// Pattern D. F1, the refused path: a text that does not parse is held with its bytes; the file is not rewritten.
#[test]
fn a_refused_edit_keeps_the_file_and_its_bytes() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let mine = edit(
            &p,
            "**Status:** review — built",
            "**Status:** wibble — built",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::Parse { problems }, .. }
                if problems.iter().any(|x| x.message.contains("wibble"))),
            "{s:?}"
        );
        assert_eq!(text(&p).await, mine, "the file keeps the user's bytes");
        let held = edits(&f.db, &p).await.unwrap();
        assert!(
            held.iter().any(|e| e.kind == "held" && e.text == mine),
            "{held:?}"
        );
        assert_eq!(status(&f, &p, "1").await, "in-review");
    })
}

/// Pattern D. F1, the claim path: once the agent's command released its claim, the next change is not the agent's.
#[test]
fn a_user_edit_after_the_agents_release_is_the_users() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        assert_eq!(
            claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            claim_release(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
                .await
                .unwrap(),
            1
        );
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** open — until B2",
        )
        .await;
        let who = author_of(&f.db, &p).await.unwrap();
        assert_eq!(who, Author::Unattributed);
        let s = file_seen(f.mirrors.lane(), &f.db, &p, who).await.unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_eq!(status(&f, &p, "1").await, "open");
        assert!(
            text(&p).await.contains("**Status:** open — until B2"),
            "{}",
            text(&p).await
        );
    })
}

/// Pattern D. M1: an agent's session end (`records/release` with no path) ends every claim it holds, and only its own:
/// the next change is nobody's.
#[test]
fn a_session_end_ends_the_agents_claims() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        claim_open(
            f.mirrors.lane(),
            &f.db,
            "ext:claude:2-cd",
            std::slice::from_ref(&p),
        )
        .await
        .unwrap();
        assert_eq!(claims_end(f.mirrors.lane(), &f.db, AGENT).await.unwrap(), 2);
        assert!(
            matches!(author_of(&f.db, &p).await.unwrap(), Author::Agent { agent, .. } if agent == "ext:claude:2-cd"),
            "the other agent's claim stays"
        );
        assert_eq!(
            claims_end(f.mirrors.lane(), &f.db, "ext:claude:2-cd")
                .await
                .unwrap(),
            1
        );
        assert_eq!(author_of(&f.db, &p).await.unwrap(), Author::Unattributed);
    })
}

/// Pattern D. F1, the checkout path: bytes equal to an older render (an untick that brings one back) are held, not
/// silently overwritten and not silently applied.
#[test]
fn an_untick_equal_to_an_older_render_is_held() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let old = text(&p).await;
        set_status(&f, &p, "1", "parked").await;
        let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_ne!(text(&p).await, old);
        eitri::fs::write_async(&p, &old).await.unwrap();
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(
                s,
                State::Held {
                    why: HoldReason::LooksLikeCheckout { .. },
                    ..
                }
            ),
            "{s:?}"
        );
        assert_eq!(text(&p).await, old, "the bytes stay");
        assert_eq!(status(&f, &p, "1").await, "parked");
    })
}

/// Pattern D. F2: a field only the user may set, changed with no claim and no word from the user, waits for the user's
/// confirm (a card); the user's `mine` applies it.
#[test]
fn an_unclaimed_done_waits_for_the_users_confirm() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let mine = edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::NeedsConfirm { fields, card }, .. }
                if fields.iter().any(|x| x == "status") && card.is_some()),
            "{s:?}"
        );
        assert_eq!(status(&f, &p, "1").await, "in-review");
        assert_eq!(text(&p).await, mine);
        let s = resolve(f.mirrors.lane(), &f.db, &p, Resolution::Mine)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_eq!(status(&f, &p, "1").await, "done");
    })
}

/// Pattern D. The user's save of the bytes a hold already keeps is the user's word: an unclaimed done the watch saw
/// first (held, it needs the user's confirm) is applied when the editor's save (`records/saved`) brings the same bytes
/// as the user's; the same bytes seen again unattributed change nothing.
#[test]
fn the_users_save_of_held_bytes_applies_them() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let mine = edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        assert!(
            matches!(
                &s,
                State::Held {
                    why: HoldReason::NeedsConfirm { .. },
                    ..
                }
            ),
            "{s:?}"
        );
        let again = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        assert_eq!(again, s, "the same bytes unattributed: nothing moves");
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_eq!(status(&f, &p, "1").await, "done");
        assert_eq!(text(&p).await, mine);
    })
}

/// Pattern D. F2: a change seen while an agent's claim is open is the agent's: held with its bytes, nothing applied.
#[test]
fn a_claimed_change_is_held_as_the_agents() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        let theirs = edit(&p, "**Status:** review — built", "**Status:** done — sed").await;
        let who = author_of(&f.db, &p).await.unwrap();
        assert!(
            matches!(&who, Author::Agent { agent, .. } if agent == AGENT),
            "{who:?}"
        );
        let s = file_seen(f.mirrors.lane(), &f.db, &p, who).await.unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::AgentWrote { agent, .. }, .. } if agent == AGENT),
            "{s:?}"
        );
        assert_eq!(text(&p).await, theirs);
        assert_eq!(status(&f, &p, "1").await, "in-review");
    })
}

/// Pattern D. M1: a claim holds until its release, however long the command runs; no window ends it.
#[test]
fn a_claim_ends_on_release_not_time() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        // the claim's row says when it was opened; a long command is as old as it likes
        f.db.write(TxMeta::new("hub", Class::System, "test"), |tx| {
            tx.sql()
                .execute("update mirror_claim set at = at - 86400", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let who = author_of(&f.db, &p).await.unwrap();
        assert!(matches!(who, Author::Agent { .. }), "{who:?}");
        claim_release(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        assert_eq!(author_of(&f.db, &p).await.unwrap(), Author::Unattributed);
    })
}

/// Pattern D. F3: a save that lands while the render writes is never lost: the displaced bytes are the user's edit,
/// applied, and the render comes after it.
#[test]
fn a_save_raced_by_the_render_is_kept() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "parked").await;
        let q = p.clone();
        on_step(f.mirrors.lane(), &p, Step::BeforeSwap, move || {
            let q = q.clone();
            async move {
                let t = eitri::fs::read_to_string_async(&q).await.unwrap();
                eitri::fs::write_async(&q, t.replacen("- [ ] y", "- [ ] y and z", 1))
                    .await
                    .unwrap();
                Hook::Go
            }
        });
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        assert!(body(&f, &p, "2").await.contains("- [ ] y and z"));
        assert_eq!(status(&f, &p, "1").await, "parked");
        let t = text(&p).await;
        assert!(
            t.contains("- [ ] y and z") && t.contains("**Status:** parked"),
            "{t}"
        );
        assert!(is_clean(&now(&f, &p).await));
    })
}

/// Pattern D. F3 and M2: the worker runs the moves of one mirror one after the other, whoever sends them.
#[test]
fn reconcile_and_a_watch_event_run_in_order() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let w = crate::records::worker::Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            std::sync::Arc::new(|_: &str, _: serde_json::Value| {}),
        );
        set_status(&f, &p, "1", "parked").await;
        edit(&p, "- [ ] y", "- [ ] y and z").await;
        let (a, b) = tokio::join!(
            w.send(&p, Event::RecordsChanged),
            w.send(
                &p,
                Event::FileSeen {
                    author: Author::User
                }
            )
        );
        a.unwrap();
        b.unwrap();
        assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
        assert!(edits(&f.db, &p).await.unwrap().is_empty());
        assert!(body(&f, &p, "2").await.contains("y and z"));
        let t = text(&p).await;
        assert!(
            t.contains("y and z") && t.contains("**Status:** parked"),
            "{t}"
        );
    })
}

/// Pattern D. F4: a record change that lands after the render's snapshot is not reverted by the next edit (the render's
/// text and its stamps are one snapshot).
#[test]
fn a_record_change_mid_render_is_not_reverted() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "parked").await;
        let (db, id2) = (f.db.clone(), task_id(&f, &p, "2").await);
        on_step(f.mirrors.lane(), &p, Step::RenderingCommitted, move || {
            let (db, id2) = (db.clone(), id2.clone());
            async move {
                hub_status(db, id2, "parked").await;
                Hook::Go
            }
        });
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        edit(&p, "- [ ] x", "- [ ] x, fixed").await;
        file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert_eq!(status(&f, &p, "2").await, "parked");
        assert!(body(&f, &p, "1").await.contains("x, fixed"));
        assert!(is_clean(&now(&f, &p).await));
    })
}

/// Pattern D. F5: a version bump with the same text (a ledger mark) is no conflict: the user's typo fix applies.
#[test]
fn a_typo_fix_after_a_ledger_mark_applies() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_field(
            &f,
            &p,
            "1",
            Changes {
                data_patch: Some(serde_json::json!({"ledger": {"marked": true}})),
                ..Default::default()
            },
        )
        .await;
        edit(&p, "- [ ] x", "- [ ] x, fixed").await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert!(body(&f, &p, "1").await.contains("x, fixed"));
    })
}

/// Pattern D. F6: a record change that lands after the edit's bytes are stored and before its apply is kept.
#[test]
fn a_record_change_before_the_apply_is_kept() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let (db, id2) = (f.db.clone(), task_id(&f, &p, "2").await);
        on_step(f.mirrors.lane(), &p, Step::EditStored, move || {
            let (db, id2) = (db.clone(), id2.clone());
            async move {
                hub_status(db, id2, "parked").await;
                Hook::Go
            }
        });
        edit(&p, "- [ ] x", "- [ ] x, fixed").await;
        file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert_eq!(status(&f, &p, "2").await, "parked");
        assert!(body(&f, &p, "1").await.contains("x, fixed"));
        assert!(text(&p).await.contains("x, fixed"));
    })
}

/// Pattern D. F7: a crash after the edit is stored loses nothing: the restart applies it, and its notice goes out once
/// (the apply and its notices are one transaction; a second restart changes nothing).
#[test]
fn a_crash_in_the_apply_loses_no_notice() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_field(
            &f,
            &p,
            "2",
            Changes {
                assignee: Some(Some("agent:c".into())),
                ..Default::default()
            },
        )
        .await;
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        on_step(f.mirrors.lane(), &p, Step::EditStored, || async {
            Hook::Crash
        });
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        assert!(
            file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
                .await
                .is_err(),
            "a crash"
        );
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        assert_eq!(status(&f, &p, "1").await, "done");
        let told = one(
            &f,
            "select cast(count(*) as text) from message where recipient = ?1 and text like '%now ready%'",
            vec!["agent:c".into()],
        )
        .await;
        assert_eq!(told, "1");
        assert!(is_clean(&now(&f, &p).await));
    })
}

/// Pattern D. F8: a mirror is its row: adoption leaves no `records-*` kv keys, and the restart answers from the rows.
#[test]
fn a_restart_reads_only_the_view_row() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let keys = one(
            &f,
            "select cast(count(*) as text) from meta where key like ?1",
            vec!["records-%".into()],
        )
        .await;
        assert_eq!(keys, "0");
        assert!(is_clean(&now(&f, &p).await));
        let all = restart(f.mirrors.lane(), &f.db).await.unwrap();
        assert!(
            all.iter()
                .any(|(q, s)| *q == p && matches!(s, State::Clean { .. })),
            "{all:?}"
        );
    })
}

/// Pattern D. F9: every move is stored as the mirror's state and told to the editors as one `mirror-state`.
#[test]
fn every_outcome_is_stored_and_broadcast() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let h = heard.clone();
        let w = crate::records::worker::Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            std::sync::Arc::new(move |name: &str, body: serde_json::Value| {
                saman::lock(&h).push((name.to_owned(), body));
            }),
        );
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** wibble — built",
        )
        .await;
        w.send(
            &p,
            Event::FileSeen {
                author: Author::User,
            },
        )
        .await
        .unwrap();
        let heard = saman::lock(&heard).clone();
        let shown = p.to_string_lossy().into_owned();
        assert!(
            heard.iter().any(|(n, b)| n == "mirror-state"
                && b["path"] == shown.as_str()
                && b["state"] == "held"
                && b["reason"] == "parse"),
            "{heard:?}"
        );
        assert!(matches!(now(&f, &p).await, Some(State::Held { .. })));
    })
}

/// Pattern D. F10: a crash after the new bytes are in place and before the render commits is no edit at the restart.
#[test]
fn a_crash_after_the_swap_is_not_an_edit() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "parked").await;
        on_step(f.mirrors.lane(), &p, Step::Swapped, || async {
            Hook::Crash
        });
        assert!(
            records_changed(f.mirrors.lane(), &f.db, &p).await.is_err(),
            "a crash"
        );
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
        assert!(edits(&f.db, &p).await.unwrap().is_empty());
        assert_eq!(status(&f, &p, "1").await, "parked");
        assert!(text(&p).await.contains("**Status:** parked"));
    })
}

/// A decision recorded as the user would, and its mirror written: the file's path.
async fn decision_mirror(f: &Fix) -> PathBuf {
    f.db.write(TxMeta::new("user", Class::User, "test"), |tx| {
        let d = norn::write::decisions::Decide {
            kind: "build".into(),
            subject: "Warm targets".into(),
            reason: Some("A warm target builds fast.".into()),
            author: "ext:claude:42-abcdef".into(),
            ..Default::default()
        };
        norn::write::decisions::decide(tx, d, 1000.0)?;
        Ok(())
    })
    .await
    .unwrap();
    crate::records::render::render_decision(f.mirrors.lane(), &f.db, &f.root, 1)
        .await
        .unwrap()
        .path
}

/// Pattern D. F11: a hand edit of a decision's mirror is held with its bytes (a decision changes through its tools).
#[test]
fn a_decision_mirror_edit_is_held() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = decision_mirror(&f).await;
        let mine = edit(
            &p,
            "A warm target builds fast.",
            "A warm target builds fast, mostly.",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(
                s,
                State::Held {
                    why: HoldReason::ReadOnly,
                    ..
                }
            ),
            "{s:?}"
        );
        assert_eq!(text(&p).await, mine);
    })
}

/// Pattern D. F11: the walker never imports a decision's mirror as a record of its own.
#[test]
fn a_decision_mirror_is_not_imported() {
    saman::block_on_current(async move {
        let f = fixed().await;
        decision_mirror(&f).await;
        f.import(None, false).await;
        let from_mirror = one(
            &f,
            "select cast(count(*) as text) from entity where retired_tx is null \
             and json_extract(data, '$.records.file') like ?1",
            vec!["%/docs/decisions/%".into()],
        )
        .await;
        assert_eq!(from_mirror, "0");
        assert!(matches!(
            now(&f, &f.root.join("docs/decisions/org/0001-warm-targets.md")).await,
            Some(State::Clean { .. })
        ));
    })
}

/// Pattern D. A `**Status:** blocked — REASON` goes to the task's lifecycle: a reason naming nothing is held with the
/// lifecycle's refusal; an open task's naming a task (by its id) makes it wait on that task.
#[test]
fn a_blocked_status_line_becomes_waiting_or_held() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** blocked — on nothing in particular",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::Blocked { task, refused }, .. }
                if task == "1" && refused.contains("on nothing in particular")),
            "{s:?}"
        );
        resolve(f.mirrors.lane(), &f.db, &p, Resolution::Record)
            .await
            .unwrap();
        // the lifecycle names a task by its id (`norn::lifecycle::task::blocked_on`); task 2 is open, which may wait
        let first = task_id(&f, &p, "1").await;
        edit(
            &p,
            "### Task 2: b\n\n",
            &format!("### Task 2: b\n\n**Status:** blocked — on {first}\n\n"),
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_eq!(status(&f, &p, "2").await, "waiting");
    })
}

/// Pattern D. Forget ends a mirror from any state, held included, and its bytes stay where they were.
#[test]
fn forget_ends_a_held_mirror_and_keeps_its_bytes() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let mine = edit(
            &p,
            "**Status:** review — built",
            "**Status:** wibble — built",
        )
        .await;
        file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        let s = forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
            .await
            .unwrap();
        assert!(
            matches!(
                s,
                State::Detached {
                    why: DetachWhy::Forgot
                }
            ),
            "{s:?}"
        );
        assert_eq!(text(&p).await, mine);
        assert!(
            edits(&f.db, &p)
                .await
                .unwrap()
                .iter()
                .any(|e| e.text == mine),
            "the held bytes stay stored"
        );
    })
}

/// Pattern D. A deleted mirror is rendered again from its records, which stay.
#[test]
fn a_deleted_mirror_is_rendered_again() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p).await;
        eitri::fs::remove_file_async(&p).await.unwrap();
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert_eq!(text(&p).await, before);
        assert_eq!(status(&f, &p, "1").await, "in-review");
    })
}

/// Pattern D. An edit made while the hub was down is applied when it starts.
#[test]
fn an_edit_made_while_the_hub_was_down_is_applied_at_start() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** open — until B2",
        )
        .await;
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        assert_eq!(status(&f, &p, "1").await, "open");
        assert!(is_clean(&now(&f, &p).await));
    })
}

/// Pattern D. A task heading removed from a mirror deletes no task: the edit is held with its problem.
#[test]
fn removing_a_task_heading_is_held_and_deletes_no_task() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        edit(&p, "### Task 2: b\n\n**Depends:** Task 1\n\n- [ ] y\n", "").await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::Parse { problems }, .. }
                if problems.iter().any(|x| x.task.as_deref() == Some("2"))),
            "{s:?}"
        );
        assert_ne!(task_id(&f, &p, "2").await, "", "task 2 is still a record");
    })
}

/// Pattern D. A piece the user edited whose record changed since the render too is held, both texts kept.
#[test]
fn a_record_and_a_file_change_of_one_piece_are_held() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "parked").await;
        let mine = edit(&p, "- [ ] x", "- [ ] x, mine").await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(
            matches!(&s, State::Held { why: HoldReason::PieceConflict { pieces }, .. } if pieces.len() == 1),
            "{s:?}"
        );
        assert_eq!(text(&p).await, mine);
        assert_eq!(status(&f, &p, "1").await, "parked");
        resolve(f.mirrors.lane(), &f.db, &p, Resolution::Mine)
            .await
            .unwrap();
        assert!(body(&f, &p, "1").await.contains("x, mine"));
    })
}

/// Pattern D. The user closes a blocker in the mirror: the waiting task's assignee hears "now ready", once.
#[test]
fn a_users_edit_that_closes_a_blocker_sends_now_ready() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        set_field(
            &f,
            &p,
            "2",
            Changes {
                assignee: Some(Some("agent:c".into())),
                ..Default::default()
            },
        )
        .await;
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        let told = one(
            &f,
            "select cast(count(*) as text) from message where recipient = ?1 and text like '%now ready%'",
            vec!["agent:c".into()],
        )
        .await;
        assert_eq!(told, "1");
    })
}

/// Pattern D. The exit table names every state's ways out, and every non-terminal state has one the user can take.
#[test]
fn every_state_has_its_exits() {
    for from in ["rendering", "clean", "applying", "held"] {
        assert!(
            EXITS.iter().any(|e| e.from == from && e.event == "forget"),
            "{from}: forget"
        );
    }
    assert!(
        EXITS
            .iter()
            .any(|e| e.from == "held" && e.event == "resolve")
    );
    assert!(
        EXITS
            .iter()
            .any(|e| e.from == "detached" && e.event == "adopt")
    );
    assert!(
        !EXITS
            .iter()
            .any(|e| e.from == "detached" && e.event != "adopt")
    );
}

/// The open `mirror-confirm` cards of the mirror at P.
pub(super) async fn confirm_cards(db: &CoordDb, p: &Path) -> Vec<i64> {
    let p = shown(p);
    db.read(move |c| {
        let mut st = c.prepare(
            "select id from card where kind = 'mirror-confirm' and state = 'open' \
             and json_extract(data, '$.path') = ?1 order by id",
        )?;
        let ids = st
            .query_map([&p], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    })
    .await
    .unwrap()
}

/// The card a held mirror waits on (none: no confirm hold).
pub(super) fn held_card(s: &State) -> Option<i64> {
    match s {
        State::Held {
            why: HoldReason::NeedsConfirm { card, .. },
            ..
        } => *card,
        _ => None,
    }
}

/// Pattern D. RF5: a mirror whose file became git-ignored is detached by its next render, never rewritten; its
/// pieces lose the mirror mark in the same move.
#[test]
fn a_mirror_whose_file_became_ignored_is_detached_not_rewritten() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p).await;
        eitri::fs::write_async(f.root.join(".gitignore"), format!("{REL}\n"))
            .await
            .unwrap();
        set_status(&f, &p, "2", "parked").await;
        let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        assert!(
            matches!(
                s,
                State::Detached {
                    why: DetachWhy::Ignored
                }
            ),
            "{s:?}"
        );
        assert_eq!(text(&p).await, before, "never rewritten");
        let id = task_id(&f, &p, "1").await;
        let mark = one(
            &f,
            "select coalesce(json_extract(data, '$.records.mirror'), 'none') from entity where id = ?1",
            vec![id],
        )
        .await;
        assert_eq!(mark, "none");
    })
}

/// Pattern D. A confirm hold's card is the hold's view: made when the hold is entered, withdrawn when it is left (a
/// newer edit makes the next hold's card; forget ends the last).
#[test]
fn a_confirm_card_lives_and_ends_with_its_hold() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        let first = held_card(&s).expect("a confirm hold has its card");
        assert_eq!(confirm_cards(&f.db, &p).await, vec![first]);
        edit(&p, "**Status:** done — merged", "**Status:** done — landed").await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        let second = held_card(&s).expect("the newer hold has its card");
        assert_ne!(second, first);
        assert_eq!(
            confirm_cards(&f.db, &p).await,
            vec![second],
            "the first hold's card is withdrawn"
        );
        forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
            .await
            .unwrap();
        assert!(confirm_cards(&f.db, &p).await.is_empty(), "forget ends it");
    })
}

/// Pattern D. Answering the confirm card is `records resolve`: `mine` applies the held bytes and settles the card.
#[test]
fn answering_the_confirm_card_resolves_the_hold() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        )
        .await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        let card = held_card(&s).expect("a confirm hold has its card");
        let w = crate::coord::Writer {
            db: f.db.clone(),
            signals: Default::default(),
        };
        let user = crate::dispatch::Caller {
            class: runstav::registry::Class::User,
            sid: None,
            job: None,
            conn_id: 1,
        };
        let r = crate::graph::settle_with(
            &w,
            None,
            crate::graph::Moves {
                emit: None,
                lane: Some(f.mirrors.lane()),
            },
            &user,
            card,
            "mine".into(),
            0.0,
        )
        .await
        .unwrap();
        assert_eq!(r, json!({"settled": true}));
        assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
        assert_eq!(status(&f, &p, "1").await, "done");
        assert!(confirm_cards(&f.db, &p).await.is_empty());
        let settled = one(
            &f,
            "select state || ':' || coalesce(choice, '') from card where id = ?1",
            vec![card.to_string()],
        )
        .await;
        assert_eq!(settled, "settled:mine");
    })
}

/// Pattern D. A claim ends when its agent's process ends with no `session-end`: the claim is gone, only the agent's own,
/// and the change it made under the claim is seen as the agent's (held), not as nobody's.
#[test]
fn a_claim_ends_when_its_agent_process_ends() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let other = "ext:claude:2-cd";
        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
            .await
            .unwrap();
        claim_open(f.mirrors.lane(), &f.db, other, std::slice::from_ref(&p))
            .await
            .unwrap();
        let theirs = edit(&p, "**Status:** review — built", "**Status:** done — sed").await;
        let ended = claims_end_for_key(f.mirrors.lane(), &f.db, AGENT, ClaimEnd::ProcessEnded)
            .await
            .unwrap();
        assert_eq!(ended, vec![(p.clone(), ClaimEnd::ProcessEnded)]);
        assert!(
            matches!(author_of(&f.db, &p).await.unwrap(), Author::Agent { agent, .. } if agent == other),
            "the other agent's claim stays"
        );
        let s = now(&f, &p).await;
        assert!(
            matches!(&s, Some(State::Held { why: HoldReason::AgentWrote { agent, .. }, .. }) if agent == AGENT),
            "{s:?}"
        );
        assert_eq!(text(&p).await, theirs);
        assert_eq!(status(&f, &p, "1").await, "in-review");
        assert!(
            claims_end_for_key(f.mirrors.lane(), &f.db, AGENT, ClaimEnd::ProcessEnded)
                .await
                .unwrap()
                .is_empty(),
            "a second end finds nothing"
        );
    })
}

/// A ruling of the plan `PLAN` (the plan's head id), recorded as `ruling_add` records it.
async fn ruling_of(f: &Fix, plan: String, what: &str) {
    let r = norn::write::process::RulingIn {
        plan: Some(plan),
        task: None,
        what: what.to_owned(),
        why: "the rounds are the cap".into(),
        cost_if_wrong: "a loop".into(),
    };
    f.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        let hub = norn::lifecycle::caller_of(tx);
        norn::write::process::ruling(tx, r, &hub, 1.0)?;
        Ok(())
    })
    .await
    .unwrap();
}

/// Pattern D. A plan's mirror lists its rulings at its end, each with its reason and its cost; the list is a view: the
/// user's edit of a task takes none of it into a record, and the next render keeps one list.
#[test]
fn a_plan_mirror_lists_its_rulings_at_its_end() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let plain = text(&p).await;
        assert!(!plain.contains("## Rulings"), "{plain}");
        ruling_of(&f, head_id(&f, &p).await, "keep the cap").await;
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        let listed = text(&p).await;
        assert!(listed.starts_with(&plain), "{listed}");
        assert_eq!(
            &listed[plain.len()..],
            "\n## Rulings\n\n- **keep the cap** — the rounds are the cap. Cost if wrong: a loop.\n"
        );
        // a user's save of the plan with the list in it: the list stays out of the records
        edit(&p, "- [ ] y", "- [ ] y, fixed").await;
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        assert!(body(&f, &p, "2").await.contains("y, fixed"));
        assert!(!body(&f, &p, "2").await.contains("Rulings"));
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        let again = text(&p).await;
        assert_eq!(again.matches("## Rulings").count(), 1, "{again}");
        assert!(again.contains("y, fixed"), "{again}");
    })
}
