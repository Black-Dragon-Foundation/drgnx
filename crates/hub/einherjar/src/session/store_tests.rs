//! test-pattern: table (the row store on a real runtime.db, one case per store finding of the session state review)
//!
//! [`super::store`] on a `runtime.db` made by its migrations: a row reads back as written (F7: one store, never a
//! default), a late write never takes it back, a delivered wake is in the queue or in `wake`, never both (F7), and
//! the ended sessions' tombstones are pruned.

use super::life::{AgentExit, EndReason, Hold, Life, Row, TurnMark, WheelHold};
use super::store;
use crate::queue::{Origin, Queued};

fn db() -> (tempfile::TempDir, urdr::Store, urdr::Handle) {
    let dir = tempfile::tempdir().unwrap();
    let (s, h) = vitni::runtime_db::open(dir.path()).unwrap();
    (dir, s, h)
}

async fn session(h: &urdr::Handle, sid: &str) {
    let sid = sid.to_owned();
    h.write(move |c| {
        Ok(c.execute(
            "insert into asession(sid, name, profile, at) values (?1, 'n', 'p', 1)",
            [sid],
        )?)
    })
    .await
    .unwrap();
}

fn exited_row() -> Row {
    let mut r = Row::new();
    r.life = Life::Exited {
        exit: AgentExit {
            code: None,
            signal: Some(9),
            stderr_tail: "killed".into(),
            stop_due: false,
        },
        at: 7,
    };
    r.turn = TurnMark::Idle;
    r.holds.insert(Hold::UserStop);
    r.holds.insert(Hold::Wheel {
        wheel: WheelHold::Held {
            base: Some("tree".into()),
        },
    });
    r.queue.push("later".into(), Origin::User, false);
    r.relaunches = vec![3, 5];
    r.rev = 4;
    r
}

#[test]
fn a_row_reads_back_as_written() {
    saman::block_on_current(async move {
        let (_d, _s, h) = db();
        session(&h, "s1").await;
        let r = exited_row();
        assert!(store::write(&h, "s1", &r).await.unwrap());
        assert_eq!(store::read(&h, "s1").await.unwrap(), Some(r));
        assert_eq!(store::read(&h, "nope").await.unwrap(), None);
    })
}

#[test]
fn a_late_write_never_takes_the_row_back() {
    saman::block_on_current(async move {
        let (_d, _s, h) = db();
        session(&h, "s1").await;
        let new = exited_row();
        let mut old = Row::new();
        old.rev = 3;
        assert!(store::write(&h, "s1", &new).await.unwrap());
        assert!(
            !store::write(&h, "s1", &old).await.unwrap(),
            "rev 3 after rev 4"
        );
        assert_eq!(store::read(&h, "s1").await.unwrap(), Some(new));
    })
}

#[test]
fn a_row_that_does_not_read_back_is_unreadable_not_a_default() {
    saman::block_on_current(async move {
        let (_d, _s, h) = db();
        session(&h, "s1").await;
        assert!(store::write(&h, "s1", &exited_row()).await.unwrap());
        // before the store's migration there is no `life` column: the assertion below is the red, not this write
        let _corrupted = h
            .write(|c| {
                Ok(c.execute(
                    "update asession set life = '{\"state\": \"nope\"}' where sid = 's1'",
                    [],
                )?)
            })
            .await;
        let got = store::read(&h, "s1").await.unwrap().map(|r| r.life);
        assert!(
            matches!(
                got,
                Some(Life::Ended {
                    reason: EndReason::Unreadable { .. },
                    ..
                })
            ),
            "{got:?}"
        );
    })
}

#[test]
fn a_delivered_wake_is_in_the_queue_or_in_wake_never_both() {
    saman::block_on_current(async move {
        let (_d, _s, h) = db();
        session(&h, "s1").await;
        assert!(store::write(&h, "s1", &Row::new()).await.unwrap());
        h.write(|c| {
            Ok(c.execute(
                "insert into wake(job, session, state, at) values ('x1', 's1', 'pending', 1)",
                [],
            )?)
        })
        .await
        .unwrap();
        let item = Queued {
            text: "[job x1 finished]".into(),
            origin: Origin::Hub,
            steer: false,
            key: Some("wake:x1".into()),
        };
        assert!(
            store::deliver_wake(&h, "x1", "s1", item.clone())
                .await
                .unwrap()
        );
        let wakes: i64 = h
            .read(|c| Ok(c.query_row("select count(*) from wake", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(wakes, 0, "the delivered wake's row is gone");
        let row = store::read(&h, "s1").await.unwrap().expect("the row");
        assert_eq!(
            row.queue.items().cloned().collect::<Vec<_>>(),
            std::slice::from_ref(&item)
        );
        assert!(
            !store::deliver_wake(&h, "x1", "s1", item).await.unwrap(),
            "a second delivery finds no wake"
        );
    })
}

#[test]
fn ended_rows_are_pruned_after_their_days() {
    saman::block_on_current(async move {
        let (_d, _s, h) = db();
        for sid in ["old", "new", "live"] {
            session(&h, sid).await;
        }
        let ended = |at| Row {
            life: Life::Ended {
                reason: EndReason::UserKill,
                at,
            },
            rev: 1,
            ..Row::new()
        };
        assert!(store::write(&h, "old", &ended(10)).await.unwrap());
        assert!(store::write(&h, "new", &ended(100)).await.unwrap());
        assert!(
            store::write(
                &h,
                "live",
                &Row {
                    rev: 1,
                    ..Row::new()
                }
            )
            .await
            .unwrap()
        );
        assert_eq!(store::prune_ended(&h, 50).await.unwrap(), 1);
        assert_eq!(store::read(&h, "old").await.unwrap(), None);
        assert!(store::read(&h, "new").await.unwrap().is_some());
        assert!(store::read(&h, "live").await.unwrap().is_some());
    })
}
