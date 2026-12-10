//! The slot's locks. A `flock` belongs to an open file description, and a child forked by another thread shares it
//! until it execs; the other tests spawn git all the time, so this test runs alone in its own binary, where no other
//! thread forks while it holds a lock.

#![cfg(feature = "sync")]

mod slot {
    use sleipnir::sync::slot::{Locks, SlotFamily, paths};

    // [D] pure: one open file description per lock, in one process with no other thread
    #[test]
    fn an_update_waits_for_its_readers_and_the_target_is_exclusive() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let key = SlotFamily {
                project: "p".into(),
                trust: forseti::JobTrust::Private,
                toolchain: "t".into(),
                cone: String::new(),
                role: forseti::Role::Author,
            };
            let l = Locks::of(&paths(t.path(), &key, 0));
            let r1 = l.read(b).unwrap();
            let r2 = l.read(b).unwrap();
            assert!(
                l.try_update(b).unwrap().is_none(),
                "two readers hold the slot"
            );
            drop(r1);
            assert!(
                l.try_update(b).unwrap().is_none(),
                "one reader still holds it"
            );
            drop(r2);
            let u = l.try_update(b).unwrap().expect("no reader left");
            assert!(l.try_update(b).unwrap().is_none(), "one update at a time");
            drop(u);
            let w = l.target(b).unwrap();
            assert!(
                l.try_target(b).unwrap().is_none(),
                "a writer into the target is exclusive"
            );
            drop(w);
            assert!(l.try_target(b).unwrap().is_some());
        })
        .unwrap();
    }

    fn slot_at(t: &std::path::Path) -> sleipnir::sync::slot::SlotPaths {
        paths(
            t,
            &SlotFamily {
                project: "p".into(),
                trust: forseti::JobTrust::Private,
                toolchain: "t".into(),
                cone: String::new(),
                role: forseti::Role::Author,
            },
            0,
        )
    }

    // [D] pure: a job held at its inputs keeps the slot there, whoever asks next: a `serve` of another hub (which
    // never sees the job) asking for other inputs gets `None` and moves nothing; one asking for the same inputs shares
    // it without a move; once the reader is gone the slot moves. Before the hold, only `serve`'s own list of its
    // running jobs kept a slot still, so another hub's checkout moved it under a running job.
    #[test]
    fn a_slot_held_at_its_inputs_is_never_moved_under_its_job() {
        saman::entry(|b| {
            use sleipnir::sync::slot::hold;
            let t = tempfile::tempdir().unwrap();
            let p = slot_at(t.path());
            let moves = std::cell::RefCell::new(vec![]);
            let to = |k: &'static str| {
                let moves = &moves;
                move || {
                    moves.borrow_mut().push(k);
                    Ok(())
                }
            };
            let job = hold(b, &p, "k1", to("k1"))
                .unwrap()
                .expect("a free slot moves");
            assert_eq!(*moves.borrow(), ["k1"]);
            assert!(hold(b, &p, "k2", to("k2")).unwrap().is_none(), "k1 is read");
            let same = hold(b, &p, "k1", to("k1"))
                .unwrap()
                .expect("same inputs share");
            assert_eq!(*moves.borrow(), ["k1"], "no move under a reader");
            drop(job);
            assert!(
                hold(b, &p, "k2", to("k2")).unwrap().is_none(),
                "one reader is left"
            );
            drop(same);
            let next = hold(b, &p, "k2", to("k2"))
                .unwrap()
                .expect("no reader left");
            assert_eq!(*moves.borrow(), ["k1", "k2"]);
            drop(next);
            // a move that fails leaves no record: the next hold moves again
            let failed = hold(b, &p, "k3", || {
                Err(sleipnir::sync::SyncError::Io(std::io::Error::other("x")))
            });
            assert!(failed.is_err());
            assert!(hold(b, &p, "k2", to("k2")).unwrap().is_some());
            assert_eq!(*moves.borrow(), ["k1", "k2", "k2"]);
        })
        .unwrap();
    }

    // [D] pure: job-exec takes its own read lock on the slot its folder names, and refuses to start when the slot
    // moved between its `serve`'s checkout and its start (that `serve` gone); a folder that names none holds nothing
    #[test]
    fn a_job_refuses_a_slot_moved_since_its_checkout() {
        saman::entry(|b2| {
            use sleipnir::sync::slot::{Locks, hold, hold_for_job, write_job_hold};
            let t = tempfile::tempdir().unwrap();
            let p = slot_at(t.path());
            let (a, b) = (t.path().join("a.1"), t.path().join("b.1"));
            for d in [&a, &b] {
                eitri::fs::create_dir_all(b2, d).unwrap();
            }
            assert!(hold_for_job(b2, &a).unwrap().is_none());
            let serve_a = hold(b2, &p, "k1", || Ok(())).unwrap().unwrap();
            write_job_hold(b2, &a, &p, "k1").unwrap();
            let job_a = hold_for_job(b2, &a).unwrap().expect("at k1");
            drop(serve_a);
            assert!(
                Locks::of(&p).try_update(b2).unwrap().is_none(),
                "the job's own lock holds the slot"
            );
            drop(job_a);
            // A's serve went before its job started; B moved the slot meanwhile
            let serve_b = hold(b2, &p, "k2", || Ok(())).unwrap().unwrap();
            write_job_hold(b2, &b, &p, "k2").unwrap();
            let why = hold_for_job(b2, &a).err().expect("moved");
            assert!(why.message().contains("moved to other inputs"), "{why}");
            assert!(hold_for_job(b2, &b).unwrap().is_some());
            drop(serve_b);
        })
        .unwrap();
    }
}
