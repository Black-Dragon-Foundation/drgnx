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
                    why: DetachWhy::Forgot,
                    ..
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

/// Pattern D. A deleted mirror is rendered again, and the user makes the file in the instant before the render goes in: the
/// user's text is an edit as any other, and it is not lost.
#[test]
fn a_file_that_the_user_makes_before_the_swap_is_an_edit() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let mine = text(&p)
            .await
            .replacen("- [ ] y", "- [ ] y, my own words", 1);
        eitri::fs::remove_file_async(&p).await.unwrap();
        let at = p.clone();
        on_step(f.mirrors.lane(), &p, Step::BeforeSwap, move || {
            let (at, mine) = (at.clone(), mine.clone());
            async move {
                eitri::fs::write_async(&at, mine).await.unwrap();
                Hook::Go
            }
        });
        let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
            .await
            .unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        let now = text(&p).await;
        assert!(now.contains("my own words"), "the text is lost: {now}");
        assert_eq!(beside(&p).await, [""; 0]);
    })
}

/// The permission bits of the file at P.
async fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    let meta = eitri::fs::symlink_metadata_async(p).await.unwrap();
    meta.permissions().mode() & 0o777
}

/// Pattern D. A render has the permission bits of the file that it replaces, also while it waits in the swap file: a file
/// that only the user can read stays so, and one that a group can write too.
#[test]
fn a_render_has_the_permission_bits_of_the_file() {
    use std::os::unix::fs::PermissionsExt;
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        for (bits, word) in [(0o600, "parked"), (0o664, "open")] {
            eitri::fs::set_permissions_async(&p, std::fs::Permissions::from_mode(bits))
                .await
                .unwrap();
            let waits = std::sync::Arc::new(std::sync::Mutex::new(None));
            let (w, swap) = (waits.clone(), swap_of(&p));
            on_step(f.mirrors.lane(), &p, Step::BeforeSwap, move || {
                let (w, swap) = (w.clone(), swap.clone());
                async move {
                    let bits = mode(&swap).await;
                    saman::lock(&w).replace(bits);
                    Hook::Go
                }
            });
            set_status(&f, &p, "1", word).await;
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert!(text(&p).await.contains(word));
            let waiting = saman::lock(&waits).expect("the render waited in the swap file");
            assert_eq!(waiting, bits, "the swap file: {waiting:o}, not {bits:o}");
            let now = mode(&p).await;
            assert_eq!(now, bits, "the file: {now:o}, not {bits:o}");
        }
    })
}

/// Pattern D. A held save that goes back into a denied file has the permission bits of that file.
#[test]
fn a_save_that_goes_back_has_the_permission_bits_of_the_file() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            eitri::fs::set_permissions_async(&p, std::fs::Permissions::from_mode(0o600))
                .await
                .unwrap();
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert!(text(&p).await.contains("my own words"));
            let bits = mode(&p).await;
            assert_eq!(bits, 0o600, "{bits:o}");
        })
    })
    .unwrap();
}

/// Pattern D. A save file is the user's alone, whatever the mirror's file lets others do.
#[test]
fn a_save_file_is_readable_by_the_user_only() {
    use std::os::unix::fs::PermissionsExt;
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let (from, to) = ("- [ ] y", "- [ ] y, my own words");
        crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
        edit(&p, from, "- [ ] y, my newer words").await;
        eitri::fs::set_permissions_async(&p, std::fs::Permissions::from_mode(0o664))
            .await
            .unwrap();
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        let bits = mode(&norn::hidden::save(&p, 1)).await;
        assert_eq!(bits, 0o600, "{bits:o}");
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
                    why: DetachWhy::Ignored,
                    ..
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

/// The user's two files say ALLOW (the opt-ins) and ENTRIES (the deny entries), and their list is in force from then on.
fn in_force(b: &saman::Blocking, f: &Fix, allow: &[&Path], entries: Value) {
    let (home, config) = (f._dir.path().join("home"), f._dir.path().join("config"));
    for (name, body) in [
        (
            norn::deny::ALLOW_FILE,
            json!({"version": 1, "paths": allow}),
        ),
        (
            norn::deny::DENY_FILE,
            json!({"version": 1, "entries": entries}),
        ),
    ] {
        eitri::replace_file(b, &config.join(name), body.to_string().as_bytes()).unwrap();
    }
    let list = Arc::new(norn::deny::DenyList::load(b, &home, &config));
    f.deny.set(list);
}

/// [`in_force`], and the hub applies that list.
async fn applied(
    b: &saman::Blocking,
    f: &Fix,
    allow: &[&Path],
    entries: Value,
) -> norn::privacy::PrivacyReport {
    in_force(b, f, allow, entries);
    let writer = f.db.graph_writer().unwrap();
    apply_privacy(f.mirrors.lane(), &f.db, writer, f.deny.held().now())
        .await
        .unwrap()
}

/// [`applied`] with an entry for each file of DENY: how many records went.
async fn privacy(b: &saman::Blocking, f: &Fix, allow: &[&Path], deny: &[&Path]) -> u64 {
    let entries: Vec<Value> = deny
        .iter()
        .map(|p| json!({"kind": "file", "path": p}))
        .collect();
    applied(b, f, allow, json!(entries)).await.excised
}

/// A user's save of the file at P just before the next render swaps its text in, so the swap displaces it.
fn save_before_the_swap(f: &Fix, p: &Path, from: &'static str, to: &'static str) {
    let at = p.to_path_buf();
    on_step(f.mirrors.lane(), p, Step::BeforeSwap, move || {
        let at = at.clone();
        async move {
            edit(&at, from, to).await;
            Hook::Go
        }
    });
}

/// The mirror at P ended and its file still holds WAS, also after a change of the records and after a restart.
async fn ended_with(f: &Fix, p: &Path, was: &str) {
    records_changed(f.mirrors.lane(), &f.db, p).await.unwrap();
    assert_eq!(text(p).await, was, "after a change of the records");
    restart(f.mirrors.lane(), &f.db).await.unwrap();
    assert_eq!(text(p).await, was, "after a restart");
    let s = now(f, p).await;
    assert!(
        matches!(
            s,
            Some(State::Detached {
                why: DetachWhy::Forgot,
                ..
            })
        ),
        "{s:?}"
    );
}

/// Pattern D. A deny entry for an adopted file takes its records out of the graph and never touches the file: the
/// mirror ends, so no render of the records that are gone writes over it.
#[test]
fn a_deny_entry_for_an_adopted_file_leaves_the_file_as_it_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            assert!(was.contains("### Task 2: b"), "{was}");
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            ended_with(&f, &p, &was).await;
        })
    })
    .unwrap();
}

/// Pattern D. The same for an adopted file under `~/org` whose opt-in the user takes out.
#[test]
fn an_opt_in_taken_out_leaves_the_adopted_file_as_it_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let org = f._dir.path().join("home/org");
            let p = org.join(REL);
            eitri::fs::create_dir_all_async(p.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&p, SMALL).await.unwrap();
            assert_eq!(privacy(b, &f, &[&p], &[]).await, 0);
            let one = std::slice::from_ref(&p);
            let r = crate::records::adopt::adopt(f.mirrors.lane(), &f.db, &org, one, false, false);
            assert_eq!(r.await.unwrap().adopted.len(), 1);
            let was = text(&p).await;
            assert!(was.contains("### Task 2: b"), "{was}");
            assert!(privacy(b, &f, &[], &[]).await > 0);
            ended_with(&f, &p, &was).await;
        })
    })
    .unwrap();
}

/// Pattern D. A render that a crash cut before the swap is not finished from records that the list took out since.
#[test]
fn a_cut_render_of_a_denied_file_is_not_finished() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            set_status(&f, &p, "1", "parked").await;
            on_step(f.mirrors.lane(), &p, Step::RenderingCommitted, || async {
                Hook::Crash
            });
            let cut = records_changed(f.mirrors.lane(), &f.db, &p).await;
            assert!(cut.is_err(), "a crash");
            let s = now(&f, &p).await;
            assert!(matches!(s, Some(State::Rendering { .. })), "{s:?}");
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            ended_with(&f, &p, &was).await;
        })
    })
    .unwrap();
}

/// Pattern D. The hub crashes right after the records went, before any pass of the mirrors: the restart, which finishes
/// each mirror from its row, writes nothing into the file.
#[test]
fn a_restart_after_a_deny_entry_leaves_the_file_as_it_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            restart(f.mirrors.lane(), &f.db).await.unwrap();
            assert_eq!(text(&p).await, was, "after the restart");
            ended_with(&f, &p, &was).await;
        })
    })
    .unwrap();
}

/// Pattern D. A crash after the swap leaves the save that the render displaced in the hidden swap file, its only copy:
/// the deny entry puts it back into the file and removes the swap file.
#[test]
fn a_save_in_the_swap_file_goes_back_into_the_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] y", "- [ ] y, my own words");
            on_step(f.mirrors.lane(), &p, Step::Swapped, || async {
                Hook::Crash
            });
            let cut = records_changed(f.mirrors.lane(), &f.db, &p).await;
            assert!(cut.is_err(), "a crash");
            let mine = text(&swap_of(&p)).await;
            assert!(mine.contains("my own words"), "{mine}");
            assert!(!text(&p).await.contains("my own words"));
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert_eq!(text(&p).await, mine);
            assert!(!eitri::fs::present_async(swap_of(&p)).await);
            ended_with(&f, &p, &mine).await;
        })
    })
    .unwrap();
}

/// Pattern D. The user saved again after that crash: the newer text stays in the file, and the older save is in a save file
/// beside it.
#[test]
fn a_newer_text_in_the_denied_file_wins_over_the_swap_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] y", "- [ ] y, my own words");
            on_step(f.mirrors.lane(), &p, Step::Swapped, || async {
                Hook::Crash
            });
            let cut = records_changed(f.mirrors.lane(), &f.db, &p).await;
            assert!(cut.is_err(), "a crash");
            let older = text(&swap_of(&p)).await;
            let newer = edit(&p, "- [ ] y", "- [ ] y, my newer words").await;
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert_eq!(beside(&p).await, [older]);
            ended_with(&f, &p, &newer).await;
        })
    })
    .unwrap();
}

/// Pattern D. A save that a render displaced and that waits as an edit, held or not applied yet, is only in the store,
/// and the file holds the render: the deny entry puts the save back into the file.
#[test]
fn a_displaced_save_that_waits_goes_back_into_the_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for applying in [false, true] {
                let f = fixed().await;
                let p = adopted(&f, REL, SMALL).await;
                set_status(&f, &p, "1", "parked").await;
                save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
                let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
                let State::Held { edit, base, .. } = s else {
                    panic!("both changed task 1: {s:?}");
                };
                let mine = edits(&f.db, &p).await.unwrap().remove(0).text;
                assert!(mine.contains("my own words"), "{mine}");
                let render = text(&p).await;
                assert!(!render.contains("my own words"));
                if applying {
                    // as a crash between the render's `written` and the apply leaves the row
                    let to = State::Applying {
                        edit,
                        author: Author::Unattributed,
                        base,
                        disk: Some(Base {
                            on_disk: Some(view::digest(&render)),
                            ..Base::default()
                        }),
                        force: false,
                    };
                    let at = shown(&p);
                    f.db.write(hub_meta(), move |tx| {
                        tx.sql().execute(
                            "update mirror set state = ?2, data = ?3 where path = ?1",
                            (at, to.word(), to_row(&to).unwrap()),
                        )?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                }
                assert!(privacy(b, &f, &[], &[&p]).await > 0);
                assert!(!eitri::fs::present_async(swap_of(&p)).await);
                ended_with(&f, &p, &mine).await;
            }
        })
    })
    .unwrap();
}

/// Pattern D. A held edit of the file: the file keeps the user's bytes, and the open confirm card is withdrawn.  The
/// user who took that edit back before the hub saw it keeps the text that is in the file.
#[test]
fn a_held_edit_of_a_denied_file_keeps_the_file_and_ends_its_card() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for undone in [false, true] {
                let f = fixed().await;
                let p = adopted(&f, REL, SMALL).await;
                let first = text(&p).await;
                let (from, to) = ("**Status:** review — built", "**Status:** done — merged");
                let mut was = edit(&p, from, to).await;
                let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
                    .await
                    .unwrap();
                assert!(held_card(&s).is_some(), "{s:?}");
                if undone {
                    eitri::fs::write_async(&p, &first).await.unwrap();
                    was = first;
                }
                assert!(privacy(b, &f, &[], &[&p]).await > 0);
                assert!(confirm_cards(&f.db, &p).await.is_empty());
                ended_with(&f, &p, &was).await;
            }
        })
    })
    .unwrap();
}

/// Pattern D. The notice says in words, and with no path, that the hub does not keep the file up to date any more.
#[test]
fn the_notice_says_that_a_denied_file_is_not_followed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let r = applied(b, &f, &[], json!([{"kind": "file", "path": p}])).await;
            let said = r.notice.unwrap();
            assert!(
                said.ends_with(
                    "; the hub no longer keeps 1 of your adopted files up to date, because your deny list or your \
                     opt-ins keep them out"
                ),
                "{said}"
            );
            assert!(!said.contains(REL), "{said}");
        })
    })
    .unwrap();
}

/// Pattern D. A deny list with a fault is no decision of the user: no mirror ends, also not one that a right entry of the
/// same list names.
#[test]
fn a_deny_list_with_a_fault_ends_no_mirror() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            let entries = json!([{"kind": "file", "path": p}, {"kind": "no such kind", "path": p}]);
            let r = applied(b, &f, &[], entries).await;
            assert_eq!(r.excised, 0, "{r:?}");
            assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
            assert_eq!(text(&p).await, was);
        })
    })
    .unwrap();
}

/// A deny file that nobody can read: no move knows what the user keeps out.
const BROKEN: &str = "{not json";
/// A deny file with no problem and no entry.
const RIGHT: &str = r#"{"version": 1, "entries": []}"#;

/// What the mirrors' task does with the mirror at P when another list is in force: first the file, by the agent of an
/// open claim or by nobody, then the records.
async fn looked_at(f: &Fix, p: &Path) -> State {
    let author = author_of(&f.db, p).await.unwrap();
    file_seen(f.mirrors.lane(), &f.db, p, author).await.unwrap();
    records_changed(f.mirrors.lane(), &f.db, p).await.unwrap()
}

/// Every move that reads or writes the file at P, run once.
async fn moved(f: &Fix, p: &Path) {
    let lane = f.mirrors.lane();
    file_seen(lane, &f.db, p, Author::User).await.unwrap();
    records_changed(lane, &f.db, p).await.unwrap();
    restart_one(lane, &f.db, p).await.unwrap();
    restart(lane, &f.db).await.unwrap();
}

/// Pattern D. While the deny file has a problem, no move reads or writes the file of a mirror, and its row stays.  When
/// the file is right again, the edit that waited is taken and the records are rendered: neither side is lost.
#[test]
fn a_mirror_waits_while_the_deny_file_has_a_problem() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let before = now(&f, &p).await;
            f.deny_file(b, BROKEN);
            let mine = edit(&p, "- [ ] y", "- [ ] y, my own words").await;
            set_status(&f, &p, "1", "parked").await;
            moved(&f, &p).await;
            assert_eq!(text(&p).await, mine);
            assert_eq!(now(&f, &p).await, before);
            assert!(edits(&f.db, &p).await.unwrap().is_empty());
            assert!(!body(&f, &p, "2").await.contains("my own words"));

            f.deny_file(b, RIGHT);
            let s = looked_at(&f, &p).await;
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            let both = text(&p).await;
            assert!(both.contains("- [ ] y, my own words"), "{both}");
            assert!(both.contains("**Status:** parked"), "{both}");
            assert!(body(&f, &p, "2").await.contains("my own words"));
        })
    })
    .unwrap();
}

/// Pattern D. A record changed while the deny file had a problem, and nobody touched the file: the hub does not write it in
/// that time, and writes the change when the deny file is right.
#[test]
fn a_change_of_the_records_waits_for_a_right_deny_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            f.deny_file(b, BROKEN);
            set_status(&f, &p, "1", "parked").await;
            moved(&f, &p).await;
            assert_eq!(text(&p).await, was);

            f.deny_file(b, RIGHT);
            let s = looked_at(&f, &p).await;
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert!(text(&p).await.contains("**Status:** parked"));
        })
    })
    .unwrap();
}

/// Pattern D. The user and a record changed the same task while the deny file had a problem: the edit is held as a conflict
/// when the file is right, and the file keeps the user's bytes.
#[test]
fn a_conflict_that_waited_for_a_right_deny_file_is_held() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            f.deny_file(b, BROKEN);
            let mine = edit(&p, "- [ ] x", "- [ ] x, my own words").await;
            set_status(&f, &p, "1", "parked").await;
            moved(&f, &p).await;
            assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);

            f.deny_file(b, RIGHT);
            let s = looked_at(&f, &p).await;
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            assert_eq!(text(&p).await, mine);
        })
    })
    .unwrap();
}

/// Pattern D. A render that a crash cut short waits too: a restart while the deny file has a problem does not finish it,
/// and the first look after that does.
#[test]
fn a_cut_render_waits_for_a_right_deny_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            set_status(&f, &p, "1", "parked").await;
            on_step(f.mirrors.lane(), &p, Step::RenderingCommitted, || async {
                Hook::Crash
            });
            let cut = records_changed(f.mirrors.lane(), &f.db, &p).await;
            assert!(cut.is_err(), "a crash");
            f.deny_file(b, BROKEN);
            moved(&f, &p).await;
            assert_eq!(text(&p).await, was);
            let s = now(&f, &p).await;
            assert!(matches!(s, Some(State::Rendering { .. })), "{s:?}");

            f.deny_file(b, RIGHT);
            let s = looked_at(&f, &p).await;
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert!(text(&p).await.contains("**Status:** parked"));
        })
    })
    .unwrap();
}

/// Pattern D. The user's answer to a held mirror is refused while the deny file has a problem, with the problem in words,
/// and the hold stays.  The same answer is taken when the file is right.
#[test]
fn an_answer_to_a_held_mirror_is_refused_while_the_deny_file_has_a_problem() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let (from, to) = ("**Status:** review — built", "**Status:** done — merged");
            let mine = edit(&p, from, to).await;
            let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
                .await
                .unwrap();
            assert!(held_card(&s).is_some(), "{s:?}");
            f.deny_file(b, BROKEN);
            for answer in [Resolution::Mine, Resolution::Record, Resolution::Discard] {
                let e = resolve(f.mirrors.lane(), &f.db, &p, answer)
                    .await
                    .unwrap_err();
                assert!(e.message().contains(norn::deny::DENY_FILE), "{e:?}");
                assert_eq!(now(&f, &p).await, Some(s.clone()));
                assert_eq!(text(&p).await, mine);
            }

            f.deny_file(b, RIGHT);
            let s = resolve(f.mirrors.lane(), &f.db, &p, Resolution::Mine)
                .await
                .unwrap();
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert_eq!(status(&f, &p, "1").await, "done");
        })
    })
    .unwrap();
}

/// Pattern D. An agent's claim that ended while the deny file had a problem says nothing about the edit any more: the edit
/// is nobody's, so a field that only the user may set still asks the user.  No claim begins in that time either.
#[test]
fn an_edit_whose_claim_ended_while_the_deny_file_had_a_problem_still_asks_the_user() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for session_end in [false, true] {
                let f = fixed().await;
                let p = adopted(&f, REL, SMALL).await;
                let lane = f.mirrors.lane();
                let paths = std::slice::from_ref(&p);
                assert_eq!(claim_open(lane, &f.db, AGENT, paths).await.unwrap(), 1);
                f.deny_file(b, BROKEN);
                let (from, to) = ("**Status:** review — built", "**Status:** done — merged");
                let theirs = edit(&p, from, to).await;
                let ended = if session_end {
                    claims_end(lane, &f.db, AGENT).await
                } else {
                    claim_release(lane, &f.db, AGENT, paths).await
                };
                assert_eq!(ended.unwrap(), 1);
                assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
                assert_eq!(claim_open(lane, &f.db, AGENT, paths).await.unwrap(), 0);

                f.deny_file(b, RIGHT);
                let s = looked_at(&f, &p).await;
                assert_eq!(s.reason(), Some("needs-confirm"), "{s:?}");
                assert_eq!(text(&p).await, theirs);
                assert_eq!(status(&f, &p, "1").await, "in-review");
            }
        })
    })
    .unwrap();
}

/// Pattern D. The stored edits of a denied file go with its records, also those of a mirror that the user forgot before:
/// the hub keeps no text of a file that the user keeps out.
#[test]
fn a_denied_file_leaves_no_stored_edit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for forgotten in [false, true] {
                let f = fixed().await;
                let p = adopted(&f, REL, SMALL).await;
                let lane = f.mirrors.lane();
                // two edits that need the user's word: the first one is replaced, the second one waits
                let first = "**Status:** done — merged";
                edit(&p, "**Status:** review — built", first).await;
                file_seen(lane, &f.db, &p, Author::Unattributed)
                    .await
                    .unwrap();
                let mine = edit(&p, first, "**Status:** done — merged and seen").await;
                file_seen(lane, &f.db, &p, Author::Unattributed)
                    .await
                    .unwrap();
                assert_eq!(edits(&f.db, &p).await.unwrap().len(), 2);
                if forgotten {
                    forget(lane, &f.db, &p, DetachWhy::Forgot).await.unwrap();
                    assert_eq!(edits(&f.db, &p).await.unwrap().len(), 2);
                }
                privacy(b, &f, &[], &[&p]).await;
                assert_eq!(edits(&f.db, &p).await.unwrap(), []);
                ended_with(&f, &p, &mine).await;
            }
        })
    })
    .unwrap();
}

/// Pattern D. A save that a render displaced waits in the store, and the user saved a newer text since: the newer text
/// stays in the file, and the older save goes from the store into the swap file beside it, so it is not lost.
#[test]
fn a_stored_save_older_than_the_denied_files_text_goes_into_the_swap_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            let older = edits(&f.db, &p).await.unwrap().remove(0).text;
            let newer = edit(&p, "- [ ] y", "- [ ] y, my newer words").await;
            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert_eq!(beside(&p).await, [older]);
            assert_eq!(edits(&f.db, &p).await.unwrap(), []);
            ended_with(&f, &p, &newer).await;
        })
    })
    .unwrap();
}

/// Pattern D. The user forgot the mirror while such a save waited, so nothing says any more what the file held before it:
/// the file stays as it is, and the save goes from the store into the swap file beside it.
#[test]
fn a_stored_save_of_a_forgotten_mirror_goes_beside_the_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            let mine = edits(&f.db, &p).await.unwrap().remove(0).text;
            let render = text(&p).await;
            forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
                .await
                .unwrap();
            privacy(b, &f, &[], &[&p]).await;
            assert_eq!(beside(&p).await, [mine]);
            assert_eq!(edits(&f.db, &p).await.unwrap(), []);
            ended_with(&f, &p, &render).await;
        })
    })
    .unwrap();
}

fn swap_of(p: &Path) -> PathBuf {
    norn::hidden::swap(p)
}

/// The texts in the hidden files of the mirror at P, sorted.
async fn beside(p: &Path) -> Vec<String> {
    let start = format!(".{}.mirror-", p.file_name().unwrap().to_string_lossy());
    let mut found = Vec::new();
    for e in eitri::fs::read_dir_async(p.parent().unwrap())
        .await
        .unwrap()
    {
        let e = e.unwrap();
        if e.file_name().to_string_lossy().starts_with(&start) {
            found.push(text(&e.path()).await);
        }
    }
    found.sort();
    found
}

/// The mirror at P, whose next render displaces a save of the user (FROM to TO) and is cut by a crash at STEP: the text of
/// that save.
async fn crash_over_a_save(
    f: &Fix,
    p: &Path,
    step: Step,
    from: &'static str,
    to: &'static str,
) -> String {
    let mine = text(p).await.replacen(from, to, 1);
    set_status(f, p, "1", "parked").await;
    save_before_the_swap(f, p, from, to);
    on_step(f.mirrors.lane(), p, step, || async { Hook::Crash });
    let cut = records_changed(f.mirrors.lane(), &f.db, p).await;
    assert!(cut.is_err(), "a crash");
    assert_ne!(text(p).await, mine, "the render is in the file");
    mine
}

/// The user forgets the file at P and makes it a mirror again, of the same records.
async fn forgotten_and_attached(f: &Fix, p: &Path) {
    let lane = f.mirrors.lane();
    let head = head_id(f, p).await;
    forget(lane, &f.db, p, DetachWhy::Forgot).await.unwrap();
    attach(lane, &f.db, p, &head, "plan", Some(&f.root))
        .await
        .unwrap();
}

/// Pattern D. A crash after the hub read the save that a render displaced, and before the store has it: the restart finds
/// the save.
#[test]
fn a_crash_before_the_store_has_a_displaced_save_does_not_lose_it() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        crash_over_a_save(&f, &p, Step::Taken, "- [ ] y", "- [ ] y, my own words").await;
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        let now = text(&p).await;
        assert!(now.contains("my own words"), "the save is lost: {now}");
        assert!(now.contains("**Status:** parked"), "{now}");
        assert_eq!(beside(&p).await, [""; 0]);
    })
}

/// Pattern D. A crash after the swap, and the user saves the file again before the hub starts: the restart takes the text
/// in the file, and the save that the render displaced stays beside it.
#[test]
fn a_restart_keeps_the_displaced_save_beside_a_newer_text() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let (from, to) = ("- [ ] y", "- [ ] y, my own words");
        let mine = crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
        edit(&p, from, "- [ ] y, my newer words").await;
        for _ in 0..2 {
            restart(f.mirrors.lane(), &f.db).await.unwrap();
            assert!(text(&p).await.contains("my newer words"));
            assert_eq!(beside(&p).await, std::slice::from_ref(&mine));
        }
    })
}

/// Pattern D. A save that a crash left in the swap file, of a file that the user then forgot: the renders of the file as a
/// mirror again do not write over it.
#[test]
fn a_render_does_not_write_over_a_save_in_the_swap_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let (from, to) = ("- [ ] y", "- [ ] y, my own words");
        let mine = crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
        forgotten_and_attached(&f, &p).await;
        for word in ["open", "parked"] {
            set_status(&f, &p, "1", word).await;
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert_eq!(beside(&p).await, std::slice::from_ref(&mine));
        }
    })
}

/// Pattern D. The hub crashed while it put a held save back into a denied file, in the instant in which the user saved
/// again: the swap file has that newer save.  The user saves once more, and then the hub tries again: the text in the file
/// stays, and the other two saves are beside it.
#[test]
fn a_save_that_goes_back_does_not_write_over_a_newer_one() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my first save");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            let first = edits(&f.db, &p).await.unwrap().remove(0).text;
            let render = text(&p).await;
            // as the crash between the exchange and the look at the displaced text leaves the two files
            let second = render.replacen("- [ ] y", "- [ ] y, my second save", 1);
            eitri::fs::write_async(swap_of(&p), &second).await.unwrap();
            let third = first.replacen("- [ ] y", "- [ ] y, my third save", 1);
            eitri::fs::write_async(&p, &third).await.unwrap();

            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert_eq!(text(&p).await, third);
            let mut both = vec![first, second];
            both.sort();
            assert_eq!(beside(&p).await, both);
        })
    })
    .unwrap();
}

/// Pattern D. The user saves in the instant in which the hub puts a held save back into a denied file: the new text stays in
/// the file, and the save that came back is beside it.
#[test]
fn a_save_in_the_instant_of_the_way_back_stays_in_the_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            let mine = edits(&f.db, &p).await.unwrap().remove(0).text;
            let newer = text(&p)
                .await
                .replacen("- [ ] y", "- [ ] y, my newer words", 1);

            // after two looks at the swap file, its write is held: the hub has seen the render in the file by then
            let held = eitri::fs::disk::slow_after(&swap_of(&p), 2);
            let (at, new) = (p.clone(), newer.clone());
            let user = crate::clock::blocking(move |b| {
                held.reached();
                eitri::fs::write(b, &at, new).unwrap();
                held.release();
            });
            let denied = [p.as_path()];
            let (_, saved) = tokio::join!(privacy(b, &f, &[], &denied), user);
            saved.unwrap();
            assert_eq!(text(&p).await, newer);
            assert_eq!(beside(&p).await, [mine]);
            ended_with(&f, &p, &newer).await;
        })
    })
    .unwrap();
}

/// Pattern D. A forget puts the save that a crash left in the swap file into a save file, before the row forgets it.
#[test]
fn a_forget_keeps_the_save_in_the_swap_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let (from, to) = ("- [ ] y", "- [ ] y, my own words");
        let mine = crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
        forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
            .await
            .unwrap();
        assert!(!eitri::fs::present_async(swap_of(&p)).await);
        assert_eq!(beside(&p).await, [mine]);
    })
}

/// Pattern D. A text of the user in the swap file of a file that is no mirror: the file becomes a mirror again with nothing
/// to write, and the text goes to a save file then too.
#[test]
fn an_attach_that_writes_nothing_keeps_the_save_in_the_swap_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let lane = f.mirrors.lane();
        let (was, head) = (text(&p).await, head_id(&f, &p).await);
        forget(lane, &f.db, &p, DetachWhy::Forgot).await.unwrap();
        eitri::fs::write_async(swap_of(&p), "my own words")
            .await
            .unwrap();
        attach(lane, &f.db, &p, &head, "plan", Some(&f.root))
            .await
            .unwrap();
        assert_eq!(text(&p).await, was);
        assert!(!eitri::fs::present_async(swap_of(&p)).await);
        assert_eq!(beside(&p).await, ["my own words"]);
    })
}

/// Pattern D. A hub before this one ended the mirror and left a save in its swap file.  The start of this hub moves it to a
/// save file and tells the user once, also when the file is denied; no text goes.
#[test]
fn a_swap_file_of_an_ended_mirror_is_kept_and_told() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for is_denied in [false, true] {
                let f = fixed().await;
                let p = adopted(&f, REL, SMALL).await;
                forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
                    .await
                    .unwrap();
                let was = text(&p).await;
                let entries = if is_denied {
                    json!([{"kind": "file", "path": p}])
                } else {
                    json!([])
                };
                eitri::fs::write_async(swap_of(&p), "my own words")
                    .await
                    .unwrap();

                let mut said = Vec::new();
                for _ in 0..2 {
                    said.extend(applied(b, &f, &[], entries.clone()).await.notice);
                    restart(f.mirrors.lane(), &f.db).await.unwrap();
                    if f.mirrors.lane().take_kept() > 0 {
                        said.push(saves_beside(1));
                    }
                    assert!(!eitri::fs::present_async(swap_of(&p)).await);
                    assert_eq!(beside(&p).await, ["my own words"], "denied: {is_denied}");
                }
                assert_eq!(text(&p).await, was);
                let told = said.iter().filter(|s| s.contains("a text of 1 of your"));
                assert_eq!(told.count(), 1, "denied: {is_denied}: {said:?}");
                let kept = norn::hidden::save(&p, 1);
                let is_open = f.deny.held().now().file(b, &kept) == FileDoor::Open;
                assert_eq!(is_open, !is_denied);
            }
        })
    })
    .unwrap();
}

/// Pattern D. A text that the file or a save file has already makes no new file, and nobody is told.  Another text gets the
/// next free name, and the file that has the first name stays as it is.
#[test]
fn a_text_that_is_there_already_makes_no_new_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        let lane = f.mirrors.lane();
        forget(lane, &f.db, &p, DetachWhy::Forgot).await.unwrap();
        // not what the records render to, so only the copy in the file can answer for it
        let now = edit(&p, "- [ ] y", "- [ ] y, my own words").await;
        for (left, kept, told) in [
            (now.as_str(), vec![], 0),
            ("one", vec!["one"], 1),
            ("one", vec!["one"], 0),
            ("two", vec!["one", "two"], 1),
        ] {
            eitri::fs::write_async(swap_of(&p), left).await.unwrap();
            restart(lane, &f.db).await.unwrap();
            assert!(!eitri::fs::present_async(swap_of(&p)).await);
            assert_eq!(beside(&p).await, kept, "{left}");
            assert_eq!(lane.take_kept(), told, "{left}");
        }
        assert_eq!(text(&norn::hidden::save(&p, 1)).await, "one");
        assert_eq!(text(&norn::hidden::save(&p, 2)).await, "two");
        assert_eq!(text(&p).await, now);
    })
}

/// Pattern D. A hub before this one stopped before the exchange and then ended the mirror, so the swap file has a render and no
/// save.  While the records still render to exactly that text it is proved: it goes, and nobody is told.  When the records
/// changed since, nothing proves it: it is kept, and the notice says only that it can be a save.
#[test]
fn a_render_in_the_swap_file_of_an_ended_mirror_goes_only_when_it_is_proved() {
    saman::block_on_current(async move {
        for records_changed_since in [false, true] {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let lane = f.mirrors.lane();
            let render = text(&p).await;
            forget(lane, &f.db, &p, DetachWhy::Forgot).await.unwrap();
            // the user wrote more, so the file is not a second copy of the render
            let newer = edit(&p, "- [ ] y", "- [ ] y, my own words").await;
            eitri::fs::write_async(swap_of(&p), &render).await.unwrap();
            if records_changed_since {
                set_status(&f, &p, "1", "parked").await;
            }
            restart(lane, &f.db).await.unwrap();
            assert_eq!(text(&p).await, newer);
            assert!(!eitri::fs::present_async(swap_of(&p)).await);
            if records_changed_since {
                assert_eq!(beside(&p).await, [render]);
                assert_eq!(lane.take_kept(), 1);
                assert!(saves_beside(1).contains("it can be a save of yours"));
            } else {
                assert_eq!(beside(&p).await, [""; 0]);
                assert_eq!(lane.take_kept(), 0);
            }
        }
    })
}

/// Pattern D. At a start of the hub, one task applies the deny list and another one restarts the mirrors, in any order.  A
/// crash left a displaced save in the swap file: in both orders the save is in the file, or beside it when the file has a
/// newer text, and the hub writes nothing else into the denied file.
#[test]
fn a_save_is_kept_in_each_order_of_the_restart_and_the_deny_entry() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for restart_first in [false, true] {
                for saved_again in [false, true] {
                    let f = fixed().await;
                    let p = adopted(&f, REL, SMALL).await;
                    let (from, to) = ("- [ ] y", "- [ ] y, my own words");
                    let mine = crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
                    let (wanted, hidden) = if saved_again {
                        (edit(&p, from, "- [ ] y, my newer words").await, vec![mine])
                    } else {
                        (mine, Vec::new())
                    };
                    let entries = json!([{"kind": "file", "path": p}]);
                    if restart_first {
                        in_force(b, &f, &[], entries.clone());
                        restart(f.mirrors.lane(), &f.db).await.unwrap();
                    }
                    applied(b, &f, &[], entries).await;
                    let order = format!("restart first: {restart_first}, saved: {saved_again}");
                    assert_eq!(text(&p).await, wanted, "{order}");
                    assert_eq!(beside(&p).await, hidden, "{order}");
                    ended_with(&f, &p, &wanted).await;
                    assert_eq!(beside(&p).await, hidden, "{order}");
                }
            }
        })
    })
    .unwrap();
}

/// Pattern D. A held edit was in the file itself, and the user wrote more after the mirror ended: nothing waits, so a deny
/// entry puts no old text beside the file.
#[test]
fn a_held_edit_that_was_in_the_file_does_not_go_beside_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let (from, to) = ("**Status:** review — built", "**Status:** done — merged");
            edit(&p, from, to).await;
            let s = file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed)
                .await
                .unwrap();
            assert_eq!(s.reason(), Some("needs-confirm"), "{s:?}");
            forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot)
                .await
                .unwrap();
            let newer = edit(&p, "- [ ] y", "- [ ] y, my newer words").await;
            privacy(b, &f, &[], &[&p]).await;
            assert_eq!(text(&p).await, newer);
            assert_eq!(beside(&p).await, [""; 0]);
            assert_eq!(edits(&f.db, &p).await.unwrap(), []);
        })
    })
    .unwrap();
}

/// Pattern D. A displaced save waited in the store as the user forgot the file, and the file is a mirror again since: a
/// deny entry puts that save beside the file before the store forgets it.
#[test]
fn a_displaced_save_from_before_a_forget_goes_beside_the_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            let mine = edits(&f.db, &p).await.unwrap().remove(0).text;
            forgotten_and_attached(&f, &p).await;
            let s = now(&f, &p).await;
            assert!(is_clean(&s), "{s:?}");
            let was = text(&p).await;

            assert!(privacy(b, &f, &[], &[&p]).await > 0);
            assert_eq!(text(&p).await, was);
            assert_eq!(beside(&p).await, [mine]);
            assert_eq!(edits(&f.db, &p).await.unwrap(), []);
        })
    })
    .unwrap();
}

/// Pattern D. The user hears of a save that is beside the file: one notice for the whole start of the hub, with the number
/// of files.  The notice of a deny entry says it too, and neither names a file.
#[test]
fn the_user_is_told_of_a_save_that_is_beside_the_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let (from, to) = ("- [ ] y", "- [ ] y, my own words");
            let two = ["docs/plans/drgnx/v.md", "docs/plans/drgnx/w.md"];
            let mut files = Vec::new();
            for rel in two {
                let p = adopted(&f, rel, SMALL).await;
                crash_over_a_save(&f, &p, Step::Swapped, from, to).await;
                edit(&p, from, "- [ ] y, my newer words").await;
                files.push(p);
            }
            let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let h = heard.clone();
            let w = crate::records::worker::Worker::start(
                f.mirrors.clone(),
                f.db.clone(),
                f.hub.clone(),
                std::sync::Arc::new(move |name: &str, body: serde_json::Value| {
                    if name == "notice" {
                        saman::lock(&h).push(body);
                    }
                }),
            );
            w.restart().await.unwrap();
            w.restart().await.unwrap();
            let said = saman::lock(&heard).clone();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(
                runstav::events::event("notice").is_some_and(|e| (e.check)(&said[0]).is_ok()),
                "{said:?}"
            );
            let words = said[0]["text"].as_str().unwrap();
            assert!(words.contains("a text of 2 of your files"), "{words}");
            assert!(!words.contains("v.md"), "{words}");

            // a third save, held and then followed by a newer text, and the deny entry
            let p = &files[0];
            set_status(&f, p, "1", "open").await;
            save_before_the_swap(&f, p, "- [ ] x", "- [ ] x, my own words");
            let s = records_changed(f.mirrors.lane(), &f.db, p).await.unwrap();
            assert_eq!(s.reason(), Some("piece-conflict"), "{s:?}");
            edit(p, "my newer words", "my last words").await;
            let entry = json!([{"kind": "file", "path": p}]);
            let words = applied(b, &f, &[], entry).await.notice.unwrap();
            assert!(words.contains("a text of 1 of your files"), "{words}");
            assert!(!words.contains("v.md"), "{words}");
            assert_eq!(saman::lock(&heard).len(), 1, "said once");
        })
    })
    .unwrap();
}

/// Pattern D. A hidden file of a mirror is no record file: it is not adopted, whatever its text is.
#[test]
fn a_hidden_file_of_a_mirror_is_not_adopted() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, REL, SMALL).await;
        for name in [".v.md.mirror-swap", ".v.md.mirror-save-1"] {
            let at = p.with_file_name(name);
            eitri::fs::write_async(&at, SMALL).await.unwrap();
            let r = crate::records::adopt::adopt(
                f.mirrors.lane(),
                &f.db,
                &f.root,
                std::slice::from_ref(&at),
                false,
                true,
            )
            .await
            .unwrap();
            assert_eq!(r.adopted, [], "{name}");
            assert_eq!(r.problems.len(), 1, "{r:?}");
            assert_eq!(now(&f, &at).await, None);
        }
    })
}

/// Pattern D. A save that cannot be put back into the denied file (the disk refuses it) stays in the store, and the mirror
/// does not end: the next time that the list is applied it goes back.
#[test]
fn a_save_that_cannot_go_back_into_the_denied_file_is_tried_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            set_status(&f, &p, "1", "parked").await;
            save_before_the_swap(&f, &p, "- [ ] x", "- [ ] x, my own words");
            let held = records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            assert_eq!(held.reason(), Some("piece-conflict"), "{held:?}");
            let mine = edits(&f.db, &p).await.unwrap().remove(0).text;
            // a folder in the place of the swap file: no save can be written there
            eitri::fs::create_dir_all_async(swap_of(&p)).await.unwrap();
            let entry = json!([{"kind": "file", "path": p}]);
            let r = applied(b, &f, &[], entry.clone()).await;
            assert!(r.excised > 0, "{r:?}");
            let said = r.notice.unwrap();
            assert!(said.contains("a save of 1 of your files waits"), "{said}");
            assert!(!said.contains("no longer keeps"), "{said}");
            assert!(!said.contains(REL), "{said}");
            assert_eq!(now(&f, &p).await, Some(held));
            assert_eq!(edits(&f.db, &p).await.unwrap()[0].text, mine);
            moved(&f, &p).await;

            eitri::fs::remove_dir(b, swap_of(&p)).unwrap();
            let said = applied(b, &f, &[], entry).await.notice.unwrap();
            assert!(said.contains("no longer keeps 1 of your"), "{said}");
            assert!(!said.contains("waits"), "{said}");
            assert_eq!(text(&p).await, mine);
            assert_eq!(edits(&f.db, &p).await.unwrap(), []);
            ended_with(&f, &p, &mine).await;
        })
    })
    .unwrap();
}

/// Pattern D. A live decision whose file the user keeps out: its mirror ends, and no later pass makes it a mirror again.
#[test]
fn a_decision_with_a_denied_file_is_not_attached_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            // an adopted plan gives the folder that the decisions are written under
            adopted(&f, REL, SMALL).await;
            let p = decision_mirror(&f).await;
            let was = text(&p).await;
            privacy(b, &f, &[], &[&p]).await;
            crate::records::render::render_decisions(f.mirrors.lane(), &f.db)
                .await
                .unwrap();
            ended_with(&f, &p, &was).await;
            let live = "select id from entity where id = ?1 and retired_tx is null";
            let id = one(&f, live, vec!["decision:1".into()]).await;
            assert_eq!(id, "decision:1", "the decision itself stays");
        })
    })
    .unwrap();
}

/// Pattern D. A decision made while the deny file has a problem gets no file; the first pass after that writes it.
#[test]
fn a_decision_waits_for_its_file_while_the_deny_file_has_a_problem() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            adopted(&f, REL, SMALL).await;
            f.deny_file(b, BROKEN);
            let p = decision_mirror(&f).await;
            assert!(!eitri::fs::present_async(&p).await);
            assert_eq!(now(&f, &p).await, None);

            f.deny_file(b, RIGHT);
            crate::records::render::render_decisions(f.mirrors.lane(), &f.db)
                .await
                .unwrap();
            assert!(text(&p).await.contains("# Warm targets"));
        })
    })
    .unwrap();
}

/// Pattern D. A file that the user keeps out is a problem of its adoption, with the reason, and none of it is read: the way
/// of the mirrors' worker, which does not ask before it adopts.
#[test]
fn an_adoption_of_a_denied_file_is_refused_unread() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for list in [None, Some(BROKEN)] {
                let f = fixed().await;
                let p = f.root.join(REL);
                eitri::fs::create_dir_all_async(p.parent().unwrap())
                    .await
                    .unwrap();
                eitri::fs::write_async(&p, SMALL).await.unwrap();
                match list {
                    Some(text) => f.deny_file(b, text),
                    None => assert_eq!(privacy(b, &f, &[], &[&p]).await, 0),
                }
                let why = f.deny.held().door().refusal(b, &p).unwrap();
                let one = std::slice::from_ref(&p);
                let r = crate::records::adopt::adopt(
                    f.mirrors.lane(),
                    &f.db,
                    &f.root,
                    one,
                    false,
                    false,
                )
                .await
                .unwrap();
                assert_eq!(r.adopted, []);
                assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
                assert_eq!(r.problems[0].message, why);
                assert_eq!(now(&f, &p).await, None);
                assert_eq!(text(&p).await, SMALL);
            }
        })
    })
    .unwrap();
}

/// Pattern D. An adopted file that the user opted in and that is away for a time (its disk, a move) is no decision: its
/// mirror waits with its records, and nothing is written in its place.  When the file is back and the list is loaded
/// again, the mirror works both ways: an edit in the file is taken, and a change of the records is rendered.
#[test]
fn a_mirror_whose_opted_in_file_is_away_waits_for_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let org = f._dir.path().join("home/org");
            let p = org.join(REL);
            eitri::fs::create_dir_all_async(p.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&p, SMALL).await.unwrap();
            assert_eq!(privacy(b, &f, &[&p], &[]).await, 0);
            let one = std::slice::from_ref(&p);
            let r = crate::records::adopt::adopt(f.mirrors.lane(), &f.db, &org, one, false, false);
            assert_eq!(r.await.unwrap().adopted.len(), 1);

            let away = f._dir.path().join("away.md");
            eitri::fs::rename(b, &p, &away).unwrap();
            let r = applied(b, &f, &[&p], json!([])).await;
            assert_eq!(r.excised, 0);
            // the notice names the entry that opens nothing now, and no mirror that ended
            let said = r.notice.unwrap();
            assert!(!said.contains("no longer keeps"), "{said}");
            moved(&f, &p).await;
            assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
            assert!(!eitri::fs::present_async(&p).await);

            edit(&away, "- [ ] y", "- [ ] y, my own words").await;
            eitri::fs::rename(b, &away, &p).unwrap();
            applied(b, &f, &[&p], json!([])).await;
            let s = looked_at(&f, &p).await;
            assert!(matches!(s, State::Clean { .. }), "{s:?}");
            assert!(body(&f, &p, "2").await.contains("my own words"));
            set_status(&f, &p, "1", "parked").await;
            records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
            let both = text(&p).await;
            assert!(both.contains("**Status:** parked"), "{both}");
            assert!(both.contains("- [ ] y, my own words"), "{both}");
        })
    })
    .unwrap();
}

/// Pattern D. A mirror with no record whose file is empty too has lost nothing: it stays a mirror.
#[test]
fn an_adopted_file_that_the_user_emptied_stays_a_mirror() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/v.ledger.md", "# L\n\n- a note\n").await;
        eitri::fs::write_async(&p, "").await.unwrap();
        file_seen(f.mirrors.lane(), &f.db, &p, Author::User)
            .await
            .unwrap();
        // the head of an empty ledger is a record still: it goes too, as a revert takes it
        let at = p.clone();
        f.db.write(user_meta("graph/revert"), move |tx| {
            for piece in pieces_in(tx.sql(), &at)? {
                entity::retire(tx, piece.n)?;
            }
            assert!(pieces_in(tx.sql(), &at)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
        records_changed(f.mirrors.lane(), &f.db, &p).await.unwrap();
        restart(f.mirrors.lane(), &f.db).await.unwrap();
        assert!(is_clean(&now(&f, &p).await), "{:?}", now(&f, &p).await);
        assert_eq!(text(&p).await, "");
    })
}

/// Pattern D. A revert takes back the transaction that made a record: its mirror has nothing to show, so it ends, and
/// the file keeps its text.
#[test]
fn a_mirror_whose_records_a_revert_took_leaves_the_file_as_it_is() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = f.root.join(REL);
        let (kind, doc) = (RecordKind::Plans, SMALL.to_owned());
        let at = p.clone();
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        let (_, made) = create(
            f.mirrors.lane(),
            &f.db,
            &p,
            &super::super::kind_name(kind),
            Some(&f.root),
            user_meta("records/write"),
            move |tx| {
                let ops = structure::ops_of(kind, &at, &doc, &[])
                    .map_err(|e| CoordError::Refused(e.message().to_owned()))?;
                let data: Vec<Value> = ops.iter().map(|o| data_of(o, &at, kind)).collect();
                let acts = structure::diff(tx.sql(), &ops, &data)?;
                let home = urdr::graph::entity::Home::found(None, "a fixture");
                structure::apply_acts(acts, &ops, &data, Some((&mut *tx, home)))?;
                Ok((ops[0].id.clone(), tx.id()))
            },
        )
        .await
        .unwrap();
        let was = text(&p).await;
        assert!(was.contains("### Task 2: b"), "{was}");
        f.db.write(user_meta("graph/revert"), move |tx| {
            let r = urdr::graph::hist::revert(tx, made)?;
            assert!(matches!(r, urdr::graph::hist::Revert::Done { .. }), "{r:?}");
            Ok(())
        })
        .await
        .unwrap();
        ended_with(&f, &p, &was).await;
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

/// Pattern D. The user saves the deny file and nothing tells the hub: the next move of the mirror neither reads nor writes
/// the file.
#[test]
fn a_save_of_the_deny_file_is_in_force_at_the_next_move_of_a_mirror() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let was = text(&p).await;
            assert_eq!(f.mirrors.lane().refusal(&p).await.unwrap(), None);
            let list = json!({"version": 1, "entries": [{"kind": "file", "path": p}]});
            let file = f._dir.path().join("config").join(norn::deny::DENY_FILE);
            eitri::replace_file(b, &file, list.to_string().as_bytes()).unwrap();
            assert!(f.mirrors.lane().refusal(&p).await.unwrap().is_some());
            set_status(&f, &p, "1", "parked").await;
            // it may say why it did not
            let moved = records_changed(f.mirrors.lane(), &f.db, &p).await;
            assert_eq!(text(&p).await, was, "{moved:?}");
        })
    })
    .unwrap();
}
