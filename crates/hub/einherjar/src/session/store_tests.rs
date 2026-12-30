//! test-pattern: table (the row store on a real runtime.db, one case per store finding of the session state review;
//! and the list of agents over random events and restarts of the store)
//!
//! [`super::store`] on a `runtime.db` made by its migrations: a row reads back as written (F7: one store, never a
//! default), a late write never takes it back, a delivered wake is in the queue or in `wake`, never both (F7), and
//! the ended sessions' tombstones are pruned.

use super::life::{AgentExit, EndReason, Hold, Life, Row, Source, TurnMark, WheelHold};
use super::store;
use crate::queue::{Origin, Out, Queue, Queued};

fn db(b: &saman::Blocking) -> (tempfile::TempDir, urdr::Store, urdr::Handle) {
    let dir = tempfile::tempdir().unwrap();
    let (s, h) = vitni::runtime_db::open(b, dir.path()).unwrap();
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
    r.holds.insert(Hold::Held {
        source: Source::Stop,
    });
    r.holds.insert(Hold::Wheel {
        wheel: WheelHold::Held {
            base: Some("tree".into()),
        },
    });
    r.queue.push(Out::user("later".into()), Origin::User, false);
    r.relaunches = vec![3, 5];
    r.turns = 9;
    r.rev = 4;
    r
}

#[test]
fn a_row_reads_back_as_written() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        let r = exited_row();
        assert!(store::write(&h, "s1", &r, None).await.unwrap());
        assert_eq!(store::read(&h, "s1").await.unwrap(), Some(r));
        assert_eq!(store::read(&h, "nope").await.unwrap(), None);
    })
}

#[test]
fn a_late_write_never_takes_the_row_back() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        let new = exited_row();
        let mut old = Row::new();
        old.rev = 3;
        assert!(store::write(&h, "s1", &new, None).await.unwrap());
        assert!(
            !store::write(&h, "s1", &old, None).await.unwrap(),
            "rev 3 after rev 4"
        );
        assert_eq!(store::read(&h, "s1").await.unwrap(), Some(new));
    })
}

#[test]
fn a_row_that_does_not_read_back_is_unreadable_not_a_default() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        assert!(store::write(&h, "s1", &exited_row(), None).await.unwrap());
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

/// An agent that comes back into the list keeps its number, and gets a free one when another agent has it now.
#[test]
fn an_agent_that_comes_back_has_a_number_of_its_own() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        let name = |sid: &'static str| {
            let naming = store::Naming {
                project: "/p".into(),
                base: "Claude".into(),
                request: None,
            };
            h.write(move |c| store::label_row(c, sid, naming))
        };
        let label = async |sid: &str| {
            let meta = store::read_meta(&h, sid).await.unwrap();
            (meta["label"]["number"].as_u64(), meta["unlisted"].clone())
        };
        session(&h, "a").await;
        name("a").await.unwrap();
        store::set_meta_key(&h, "a", "unlisted", true.into())
            .await
            .unwrap();
        store::relist(&h, "a").await.unwrap();
        assert_eq!(label("a").await, (Some(1), serde_json::Value::Null));

        store::set_meta_key(&h, "a", "unlisted", true.into())
            .await
            .unwrap();
        session(&h, "b").await;
        name("b").await.unwrap();
        assert_eq!(label("b").await.0, Some(1), "the number was free");
        store::relist(&h, "a").await.unwrap();
        assert_eq!(label("a").await, (Some(2), serde_json::Value::Null));
        assert_eq!(label("b").await.0, Some(1));
    })
}

/// The jobs whose wakes are on file.
async fn wakes(h: &urdr::Handle) -> Vec<String> {
    h.read(|c| {
        let mut q = c.prepare("select job from wake order by job")?;
        Ok(q.query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .await
    .unwrap()
}

#[test]
fn a_delivered_wake_is_in_the_queue_or_in_wake_never_both() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        assert!(store::write(&h, "s1", &Row::new(), None).await.unwrap());
        h.write(|c| {
            Ok(c.execute(
                "insert into wake(job, session, at) values ('x1', 's1', 1), ('x2', 's1', 2)",
                [],
            )?)
        })
        .await
        .unwrap();
        let item = Queued::new(Out::user("[job x1 finished]".into()), Origin::Hub)
            .keyed(Some("wake:x1".into()));
        let mut r = Row::new();
        r.rev = 1;
        r.queue.put(item.clone());
        assert!(store::write(&h, "s1", &r, Some("x1")).await.unwrap());
        assert_eq!(wakes(&h).await, ["x2"], "the delivered wake's row is gone");
        let row = store::read(&h, "s1").await.unwrap().expect("the row");
        // the queue gave the prompt its number
        let mut numbered = item.clone();
        numbered.id = 1;
        assert_eq!(
            row.queue.items().cloned().collect::<Vec<_>>(),
            std::slice::from_ref(&numbered)
        );
        // a late write (a newer row holds the prompt too) still takes its wake; a write of no wake keeps them
        let mut late = Row::new();
        late.rev = 1;
        assert!(!store::write(&h, "s1", &late, Some("x2")).await.unwrap());
        assert!(wakes(&h).await.is_empty());
        h.write(|c| {
            Ok(c.execute(
                "insert into wake(job, session, at) values ('x3', 's1', 3), ('x4', 'gone', 4)",
                [],
            )?)
        })
        .await
        .unwrap();
        r.rev = 2;
        assert!(store::write(&h, "s1", &r, None).await.unwrap());
        assert!(!store::write(&h, "gone", &r, Some("x4")).await.unwrap());
        assert_eq!(
            wakes(&h).await,
            ["x3", "x4"],
            "no session's write takes another's"
        );
    })
}

#[test]
fn ended_rows_are_pruned_after_their_days() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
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
        assert!(store::write(&h, "old", &ended(10), None).await.unwrap());
        assert!(store::write(&h, "new", &ended(100), None).await.unwrap());
        assert!(
            store::write(
                &h,
                "live",
                &Row {
                    rev: 1,
                    ..Row::new()
                },
                None
            )
            .await
            .unwrap()
        );
        assert_eq!(store::unlist_ended(&h, 50).await.unwrap(), ["old"]);
        // it left the list and keeps its row
        assert!(store::read(&h, "old").await.unwrap().is_some());
        let listed = store::listed(&h, true).await.unwrap();
        let names: Vec<&str> = listed.iter().map(|l| l.rec.0.as_str()).collect();
        assert!(!names.contains(&"old") && names.contains(&"new") && names.contains(&"live"));
        assert_eq!(
            store::unlist_ended(&h, 50).await.unwrap(),
            Vec::<String>::new()
        );
        assert!(store::read(&h, "new").await.unwrap().is_some());
        assert!(store::read(&h, "live").await.unwrap().is_some());
    })
}

/// That a prompt reached the agent survives a restart, also where the turn's mark does not say it.
#[test]
fn a_row_keeps_that_its_agent_was_told() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        let mut r = Row::new();
        for (rev, turn, told, read_back) in [
            (1, TurnMark::Idle, false, false),
            (2, TurnMark::Unsent, false, false),
            (3, TurnMark::Idle, true, true),
            (4, TurnMark::Unsent, true, true),
            (5, TurnMark::Sent, false, true),
        ] {
            (r.rev, r.turn, r.told) = (rev, turn, told);
            assert!(store::write(&h, "s1", &r, None).await.unwrap());
            let row = store::read(&h, "s1").await.unwrap().expect("the row");
            assert_eq!((row.turn, row.told), (turn, read_back), "rev {rev}");
        }
    })
}

/// The columns as the version before this one writes them for an idle session: it says nothing of what reached the
/// agent, so the session counts as told and a held text does not end it.
#[test]
fn a_row_of_the_version_before_counts_as_told() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        h.write(|c| {
            Ok(c.execute(
                r#"update asession set life = '{"state":"live","epoch":1}', since = 1, turn = '"idle"',
                   holds = '[]', queue = '{"items":[]}', relaunches = '[]', rev = 7 where sid = 's1'"#,
                [],
            )?)
        })
        .await
        .unwrap();
        let row = store::read(&h, "s1").await.unwrap().expect("the row");
        assert_eq!(row.life, Life::Live { epoch: 1 });
        assert!(row.told);
    })
}

/// Messages that wait in a row of the version before this one have no number: each gets one at the load, so a removal
/// takes the message that is named.
#[test]
fn queued_messages_of_the_version_before_get_numbers_at_the_load() {
    saman::block_on_current(async move {
        let (_d, _s, h) = crate::clock::blocking(db).await.unwrap();
        session(&h, "s1").await;
        let mut queue = Queue::default();
        for text in ["one", "two"] {
            queue.push(Out::user(text.into()), Origin::User, false);
        }
        let mut kept = serde_json::to_value(&queue).unwrap();
        kept.as_object_mut().unwrap().remove("last");
        for item in kept["items"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("id");
        }
        let kept = kept.to_string();
        h.write(move |c| {
            Ok(c.execute(
                r#"update asession set life = '{"state":"live","epoch":1}', since = 1, turn = '"idle"',
                   holds = '[]', queue = ?1, relaunches = '[]', rev = 7 where sid = 's1'"#,
                [kept],
            )?)
        })
        .await
        .unwrap();
        let mut row = store::read(&h, "s1").await.unwrap().expect("the row");
        let ids: Vec<u64> = row.queue.items().map(|q| q.id).collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(row.queue.remove(2).expect("the second").text, "two");
    })
}

/// What happens to the list next.
#[derive(Clone, Copy, Debug)]
enum ListStep {
    Start,
    End,
    Forget,
    Unlist,
    /// Marked for delete: the file and the row go later (or a restart finishes it).
    Mark,
    Erase,
    Restart,
}

const LIST_STEPS: [ListStep; 7] = [
    ListStep::Start,
    ListStep::End,
    ListStep::Forget,
    ListStep::Unlist,
    ListStep::Mark,
    ListStep::Erase,
    ListStep::Restart,
];

struct Modeled {
    label: Option<serde_json::Value>,
    ended: bool,
    unlisted: bool,
    deleting: bool,
}

fn roll(dice: &mut u64, sides: u64) -> u64 {
    *dice ^= *dice << 13;
    *dice ^= *dice >> 7;
    *dice ^= *dice << 17;
    *dice % sides
}

fn pick(dice: &mut u64, model: &std::collections::BTreeMap<String, Modeled>) -> Option<String> {
    let n = model.len() as u64;
    (n > 0).then(|| model.keys().nth(roll(dice, n) as usize).unwrap().clone())
}

fn ended_row() -> Row {
    let mut r = Row::new();
    r.life = Life::Ended {
        reason: EndReason::UserStop,
        at: 1,
    };
    r.rev = 9;
    r
}

#[test]
fn the_list_keeps_names_apart_and_loses_no_row_over_random_events_and_restarts() {
    saman::block_on_current(async move {
        for seed in 1..=12u64 {
            let (dir, mut s, mut h) = crate::clock::blocking(db).await.unwrap();
            let mut dice = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut model = std::collections::BTreeMap::<String, Modeled>::new();
            let mut next = 0u64;
            let mut trace = Vec::new();
            for _ in 0..60 {
                let step = LIST_STEPS[roll(&mut dice, LIST_STEPS.len() as u64) as usize];
                trace.push(step);
                match step {
                    ListStep::Start => {
                        next += 1;
                        let sid = format!("s{next}");
                        let project = ["p1", "p2"][roll(&mut dice, 2) as usize];
                        let base = ["Claude", "Codex"][roll(&mut dice, 2) as usize];
                        let record = store::Record {
                            sid: sid.clone(),
                            name: sid.clone(),
                            profile: "p".into(),
                            role: "chat".into(),
                            cwd: project.into(),
                            task: None,
                            job: None,
                            acp: String::new(),
                            enforced: false,
                            parent: None,
                            at: next as f64,
                        };
                        let naming = store::Naming {
                            project: project.into(),
                            base: base.into(),
                            request: None,
                        };
                        store::record_first(&h, record, Some(naming)).await.unwrap();
                        model.insert(
                            sid,
                            Modeled {
                                label: None,
                                ended: false,
                                unlisted: false,
                                deleting: false,
                            },
                        );
                    }
                    ListStep::End => {
                        if let Some(sid) = pick(&mut dice, &model) {
                            store::write(&h, &sid, &ended_row(), None).await.unwrap();
                            model.get_mut(&sid).unwrap().ended = true;
                        }
                    }
                    ListStep::Forget => {
                        if let Some(sid) = pick(&mut dice, &model)
                            && model[&sid].ended
                        {
                            store::set_meta_key(&h, &sid, "unlisted", true.into())
                                .await
                                .unwrap();
                            model.get_mut(&sid).unwrap().unlisted = true;
                        }
                    }
                    ListStep::Unlist => {
                        store::unlist_ended(&h, 1_000).await.unwrap();
                        for m in model.values_mut().filter(|m| m.ended) {
                            m.unlisted = true;
                        }
                    }
                    ListStep::Mark => {
                        if let Some(sid) = pick(&mut dice, &model)
                            && model[&sid].ended
                        {
                            store::set_meta_key(&h, &sid, "deleting", true.into())
                                .await
                                .unwrap();
                            model.get_mut(&sid).unwrap().deleting = true;
                        }
                    }
                    ListStep::Erase => {
                        if let Some(sid) = pick(&mut dice, &model)
                            && model[&sid].deleting
                        {
                            store::delete_session(&h, &sid).await.unwrap();
                            model.remove(&sid);
                        }
                    }
                    ListStep::Restart => {
                        drop(h);
                        let path = dir.path().to_owned();
                        (s, h) = crate::clock::blocking(move |b| {
                            // the store's thread has ended before the file opens again
                            s.close(std::time::Duration::from_secs(10));
                            drop(s);
                            vitni::runtime_db::open(b, &path).unwrap()
                        })
                        .await
                        .unwrap();
                        for l in store::listed(&h, false).await.unwrap() {
                            if l.meta["deleting"].as_bool() == Some(true) {
                                store::delete_session(&h, &l.rec.0).await.unwrap();
                                model.remove(&l.rec.0);
                            }
                        }
                    }
                }
                let all = store::listed(&h, false).await.unwrap();
                let listed = store::listed(&h, true).await.unwrap();
                let mut kept: Vec<&str> = all.iter().map(|l| l.rec.0.as_str()).collect();
                kept.sort_unstable();
                let want: Vec<&str> = model.keys().map(String::as_str).collect();
                assert_eq!(kept, want, "seed {seed}: {trace:?}");
                let mut shown: Vec<&str> = listed.iter().map(|l| l.rec.0.as_str()).collect();
                shown.sort_unstable();
                let want: Vec<&str> = model
                    .iter()
                    .filter(|(_, m)| !m.unlisted && !m.deleting)
                    .map(|(sid, _)| sid.as_str())
                    .collect();
                assert_eq!(shown, want, "seed {seed}: {trace:?}");
                let mut names = std::collections::BTreeSet::new();
                for l in &listed {
                    let label = &l.meta["label"];
                    let name = (
                        l.meta["project"].to_string(),
                        label["base"].to_string(),
                        label["number"].to_string(),
                    );
                    assert!(
                        names.insert(name),
                        "seed {seed}: two agents of one name: {trace:?}"
                    );
                }
                for l in &all {
                    let m = model.get_mut(&l.rec.0).unwrap();
                    let label = l.meta["label"].clone();
                    assert!(label.is_object(), "seed {seed}: no label: {trace:?}");
                    assert_eq!(
                        *m.label.get_or_insert_with(|| label.clone()),
                        label,
                        "seed {seed}: a name changed: {trace:?}"
                    );
                }
            }
        }
    })
}
