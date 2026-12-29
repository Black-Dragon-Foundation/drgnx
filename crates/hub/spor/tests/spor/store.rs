//! Task 7: the store: the writers' registry, the log, the index, the seals, the causes.

use super::common::{Author, bus, editor, on, open, seg_path, take, text_of, writer};
use skra::{DocId, JournalPos, TaskId, Version};
use spor::{Cause, Crash, Keep, Step, Store, TakeFrom, WriterKind, WriterSpec};

#[test]
fn writer_registry_survives_restart() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let spec = WriterSpec {
            kind: WriterKind::Agent,
            name: "claude".into(),
            machine: "laptop".into(),
        };
        let (id, other) = {
            let mut st = open(b2, d.path(), &b);
            let id = st.writer(spec.clone()).expect("a writer");
            let other = writer(&mut st, "someone");
            assert_ne!(id, other, "two specs, two ids");
            assert_eq!(st.writer(spec.clone()).expect("again"), id, "the same spec");
            (id, other)
        };
        let mut st = open(b2, d.path(), &b);
        assert_eq!(st.writer_of(id), Some(spec.clone()), "the spec is durable");
        assert!(st.writer_of(other).is_some());
        assert_eq!(st.writer(spec).expect("after restart"), id);
    })
    .unwrap();
}

/// The spec of one agent session: what two persons can both have.
fn claude() -> WriterSpec {
    WriterSpec {
        kind: WriterKind::Agent,
        name: "claude".into(),
        machine: "/checkouts/proj".into(),
    }
}

#[test]
fn the_same_agent_name_under_two_persons_is_two_writers() {
    saman::entry(|b| {
        let (anna, ben) = (
            tempfile::tempdir().expect("a folder"),
            tempfile::tempdir().expect("a folder"),
        );
        let mut hers = open(b, anna.path(), &bus());
        let key = hulda::Secret::new([8; 32]);
        let mut his = Store::open(b, ben.path(), key, bus()).expect("another person's hub");
        let one = hers.writer(claude()).expect("her agent");
        let two = his.writer(claude()).expect("his agent");
        assert_ne!(one, two);
        assert_eq!(hers.writer_of(one), Some(claude()));
        assert_eq!(his.writer_of(two), Some(claude()));
        // both number from 0, and one stream takes the text of both
        let s = hers.trunk(&on("main")).expect("a trunk");
        let (_, of_a) = Author::new(one).create("a.txt", "for anna");
        let (_, of_z) = Author::new(two).create("z.txt", "for ben");
        for evs in [&of_a, &of_z] {
            let taken = take(b, &mut hers, s, evs);
            assert_eq!((taken.added, taken.duplicates), (2, 0));
        }
        assert_eq!(text_of(b, &mut hers, s, "a.txt"), "for anna");
        assert_eq!(text_of(b, &mut hers, s, "z.txt"), "for ben");
    })
    .unwrap();
}

#[test]
fn a_writer_of_an_older_version_is_still_read_and_gets_no_new_event() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        drop(open(b, d.path(), &bus()));
        let old = skra::WriterId([5; 16]);
        {
            let c = urdr::open_fixture(&d.path().join("streams.db")).expect("the file");
            let spec = claude();
            c.execute(
                "insert into writers(id, kind, name, machine) values (?1, ?2, ?3, ?4)",
                (&old.0[..], spec.kind.word(), &spec.name, &spec.machine),
            )
            .expect("a row with no person");
        }
        let mut st = open(b, d.path(), &bus());
        assert_eq!(st.writer_of(old), Some(claude()));
        let new = st.writer(claude()).expect("the same agent now");
        assert_ne!(new, old);
        assert_eq!(st.writer_of(new), Some(claude()), "its own row is there");
        let mut all = st
            .writers_of(WriterKind::Agent, &claude().machine)
            .expect("both");
        all.sort();
        let mut want = [new, old];
        want.sort();
        assert_eq!(all, want);
        assert!(
            st.writers_of(WriterKind::Agent, "/home/dev")
                .expect("none")
                .is_empty()
        );
    })
    .unwrap();
}
#[test]
fn the_same_event_taken_twice_is_one_event() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("a.txt", "hello");
        evs.push(au.insert(doc, 5, " world"));
        let first = take(b, &mut st, s, &evs);
        assert_eq!((first.added, first.duplicates), (3, 0));
        let again = take(b, &mut st, s, &evs);
        assert_eq!(
            (again.added, again.duplicates),
            (0, 3),
            "all are duplicates"
        );
        assert_eq!(
            again.version, first.version,
            "nothing was written, so the version stays"
        );
        let all = st.events(b, s, None, &Version::default()).expect("events");
        assert_eq!(all, evs, "each event once, in order");
    })
    .unwrap();
}

#[test]
fn doc_index_reads_only_its_documents() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (d1, mut evs) = au.create("one.txt", "one");
        let (d2, more) = au.create("two.txt", "two");
        evs.extend(more);
        let mid = au.insert(d1, 3, "!");
        evs.push(mid.clone());
        evs.push(au.insert(d2, 3, "?"));
        take(b, &mut st, s, &evs);
        let only1 = st.events(b, s, Some(d1), &Version::default()).expect("one");
        assert!(
            only1.iter().all(|e| spor::doc_of(&e.op) == Some(d1)),
            "only the first document's events"
        );
        assert_eq!(only1.len(), 3, "its create and its two inserts");
        let only2 = st.events(b, s, Some(d2), &Version::default()).expect("two");
        assert_eq!(only2.len(), 3);
        let none = st
            .events(b, s, Some(DocId(1)), &Version::default())
            .expect("a document with no events");
        assert!(none.is_empty());
        let after = st
            .events(b, s, Some(d1), &Version(vec![mid.id]))
            .expect("from a version");
        assert!(after.is_empty(), "nothing of d1 is after its last event");
        let before = st
            .events(b, s, Some(d1), &Version(vec![evs[1].id]))
            .expect("from the first insert");
        assert_eq!(before, vec![mid], "the events after that version");
    })
    .unwrap();
}

#[test]
fn seal_verifies_and_a_flipped_byte_fails() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("a.txt", "some text to seal");
        for i in 0..5 {
            evs.push(au.insert(doc, 0, &format!("line {i}\n")));
        }
        take(b, &mut st, s, &evs[..3]);
        take(b, &mut st, s, &evs[3..]);
        st.verify(b, s).expect("two good seals verify");
        let path = seg_path(d.path(), s);
        let mut bytes = eitri::fs::read(b, &path).expect("the segment");
        let at = bytes.len() / 2;
        bytes[at] ^= 0x01;
        eitri::fs::write(b, &path, &bytes).expect("a flipped byte");
        let e = st.verify(b, s).expect_err("a flipped byte");
        assert_eq!(e.kind(), villa::Kind::Invalid, "{e:?}");
    })
    .unwrap();
}

#[test]
fn seq_continues_after_compaction() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        st.set_segment_events(4);
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("a.txt", "x");
        for i in 0..30 {
            evs.push(au.insert(doc, 1 + i, "y"));
        }
        for chunk in evs.chunks(4) {
            take(b, &mut st, s, chunk);
        }
        assert_eq!(st.next_seq(w).expect("seq"), au.seq());
        let head = st.stream_version(b, s).expect("a version");
        let keep = Keep {
            versions: vec![head],
        };
        while let Step::More { .. } =
            spor::compact_step(b, &mut st, s, &keep, 65_536).expect("a step")
        {}
        assert_eq!(
            st.next_seq(w).expect("seq after the fold"),
            au.seq(),
            "the next number is still past every number the writer used"
        );
        st.verify(b, s).expect("the seals of what is left verify");
    })
    .unwrap();
}

#[test]
fn a_take_writes_its_cause_and_journal_position_in_one_transaction() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let cause = Cause {
            session: Some("sess-1".into()),
            turn: Some("t3".into()),
            step: Some("s2".into()),
            decision: None,
            task: Some("task-9".into()),
            unsure: false,
        };
        let root = std::path::PathBuf::from("/journals/proj");
        let upto = JournalPos {
            segment: 2,
            offset: 4096,
        };
        let (s, evs, doc) = {
            let mut st = open(b2, d.path(), &b);
            let s = st.trunk(&on("main")).expect("a trunk");
            let w = editor(&mut st, "a");
            let mut au = Author::new(w);
            let (doc, evs) = au.create("a.txt", "abc");
            // a crash after the segment was written and before the commit: neither row is there
            let staged = st
                .stage(
                    b2,
                    s,
                    &evs,
                    &cause,
                    TakeFrom::Journal {
                        root: root.clone(),
                        doc,
                        upto,
                    },
                )
                .expect("staged");
            drop(staged);
            drop(st);
            (s, evs, doc)
        };
        let mut st = open(b2, d.path(), &b);
        assert!(
            st.events(b2, s, None, &Version::default())
                .expect("events")
                .is_empty(),
            "the segment bytes past the last commit are cut"
        );
        assert_eq!(st.cause_of(b2, s, evs[0].id).expect("a read"), None);
        assert_eq!(st.journal_pos(&root, doc).expect("a read"), None);
        // the commit: both rows are there, also after a restart
        let staged = st
            .stage(
                b2,
                s,
                &evs,
                &cause,
                TakeFrom::Journal {
                    root: root.clone(),
                    doc,
                    upto,
                },
            )
            .expect("staged");
        let taken = st.commit(staged).expect("committed");
        assert_eq!(taken.added, 2);
        drop(st);
        let mut st = open(b2, d.path(), &b);
        assert_eq!(
            st.cause_of(b2, s, evs[1].id).expect("a read"),
            Some(cause),
            "the cause covers the whole batch"
        );
        assert_eq!(st.journal_pos(&root, doc).expect("a read"), Some(upto));
        assert_eq!(
            st.events(b2, s, None, &Version::default()).expect("events"),
            evs
        );
    })
    .unwrap();
}

fn hex(w: skra::WriterId) -> String {
    w.0.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn another_event_under_a_known_number_is_an_error() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let (_, evs) = Author::new(w).create("a.txt", "hello");
        let first = take(b, &mut st, s, &evs);
        // the same writer numbers again from 0, with another text
        let (_, other) = Author::new(w).create("a.txt", "HELLO");
        let err = st
            .take(b, s, &other, &Cause::default(), TakeFrom::Tool)
            .expect_err("another content")
            .to_string();
        assert!(err.contains(&hex(w)), "names the writer: {err}");
        assert!(err.contains("number 1"), "names the number: {err}");
        assert_eq!(st.version().expect("a version"), first.version);
        let all = st.events(b, s, None, &Version::default()).expect("events");
        assert_eq!(all, evs, "nothing of the refused batch is in the stream");
        // and two contents under one id in one batch
        let (_, mut twice) = Author::new(writer(&mut st, "b")).create("b.txt", "one");
        let mut changed = twice[1].clone();
        changed.time_ms += 1;
        twice.push(changed);
        st.take(b, s, &twice, &Cause::default(), TakeFrom::Tool)
            .expect_err("two contents in one batch");
    })
    .unwrap();
}

#[test]
fn a_journal_that_clashes_keeps_its_place_and_the_user_is_told() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = editor(&mut st, "a");
        let (doc, evs) = Author::new(w).create("a.txt", "hello");
        take(b, &mut st, s, &evs);
        let (_, other) = Author::new(w).create("a.txt", "HELLO");
        let journal = d.path().join("journal");
        for _ in 0..2 {
            let from = TakeFrom::JournalChecked {
                root: journal.clone(),
                doc,
                upto: JournalPos {
                    segment: 0,
                    offset: 99,
                },
                bad: Vec::new(),
            };
            st.take(b, s, &other, &Cause::default(), from)
                .expect_err("another content");
        }
        assert_eq!(
            st.journal_pos(&journal, doc).expect("a position"),
            None,
            "the text is not behind the store's position"
        );
        let told: Vec<String> = st
            .effects()
            .expect("effects")
            .into_iter()
            .filter(|e| e.kind == "notice" && e.payload.contains(&hex(w)))
            .map(|e| e.payload)
            .collect();
        assert_eq!(told.len(), 1, "one notice for the document: {told:?}");
    })
    .unwrap();
}

/// A clash is set aside and the hub starts again: the kept event is complete, with its parents, its place and its kind.
#[test]
fn a_clash_keeps_the_whole_event_across_a_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let journal = d.path().join("journal");
        let (doc, clash);
        {
            let mut st = open(b, d.path(), &bus());
            let s = st.trunk(&on("main")).expect("a trunk");
            let w = editor(&mut st, "a");
            let (made, evs) = Author::new(w).create("a.txt", "hello");
            take(b, &mut st, s, &evs);
            doc = made;
            // the number of the insert again, as a delete in the middle
            let mut other = evs[1].clone();
            other.op = skra::Op::Delete {
                doc,
                pos: 1,
                len: 2,
                text: "el".to_owned(),
            };
            clash = other;
            let (_, good) = Author::new(editor(&mut st, "b")).create("b.txt", "x");
            let from = TakeFrom::JournalChecked {
                root: journal.clone(),
                doc,
                upto: JournalPos {
                    segment: 0,
                    offset: 99,
                },
                bad: vec![skra::BadRecord {
                    segment: 0,
                    offset: 42,
                    why: skra::BadWhy::Clash {
                        event: clash.clone(),
                    },
                }],
            };
            st.take(b, s, &good, &Cause::default(), from)
                .expect("a take");
        }
        let st = open(b, d.path(), &bus());
        let kept = st.quarantined(&journal, doc).expect("the rows");
        assert_eq!(kept.len(), 1, "one row: {kept:?}");
        assert_eq!(kept[0].why, skra::BadWhy::Clash { event: clash });
    })
    .unwrap();
}

/// A number that a writer drew early and that reaches a fork late (the journal of one document is taken after the journal
/// of another) is below numbers that the trunk has folded, and was never in the trunk. A merge takes it.
#[test]
fn a_number_in_a_gap_of_the_folded_ones_is_merged() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        st.set_segment_events(2);
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        // drawn first, taken last
        let late = Author::new(w).create("fork.txt", "in the fork").1;
        let mut trunk = Author::new(w);
        trunk.number_from(100);
        for n in 0..6 {
            take(b, &mut st, s, &trunk.create(&format!("t{n}.txt"), "t").1);
        }
        let fork = st.fork(b, s, TaskId(1)).expect("a fork");
        take(b, &mut st, fork, &late);
        let head = st.stream_version(b, s).expect("a version");
        let keep = Keep {
            versions: vec![head],
        };
        while let Step::More { .. } =
            spor::compact_step(b, &mut st, s, &keep, 65_536).expect("a step")
        {}
        st.merge(b, s, fork).expect("a merge");
        assert_eq!(text_of(b, &mut st, s, "fork.txt"), "in the fork");
    })
    .unwrap();
}

/// A new editor writer's row is part of the take's transaction: a take that stops before its commit leaves neither.
#[test]
fn a_take_that_stops_before_its_commit_registers_no_writer() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = skra::WriterId([7; 16]);
        let (doc, evs) = Author::new(w).create("a.txt", "x");
        let from = || TakeFrom::Journal {
            root: d.path().join("journal"),
            doc,
            upto: JournalPos {
                segment: 0,
                offset: 99,
            },
        };
        drop(
            st.stage(b, s, &evs, &Cause::default(), from())
                .expect("staged"),
        );
        assert_eq!(st.writer_of(w), None, "nothing is committed");
        drop(st);
        let mut st = open(b, d.path(), &bus());
        st.take(b, s, &evs, &Cause::default(), from())
            .expect("a take");
        assert_eq!(st.writer_of(w).expect("registered").machine, "editor");
    })
    .unwrap();
}

/// The top of a writer is raised by the take that commits, not by one that fails.
#[test]
fn a_take_that_fails_does_not_use_up_a_number() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let (_, evs) = Author::new(w).create("a.txt", "x");
        st.inject_crash(Some(Crash::InWrite));
        st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
            .expect_err("the crash");
        assert_eq!(st.next_seq(w).expect("seq"), 0);
    })
    .unwrap();
}

/// Two compactions of numbers with no gap between them keep one range.
#[test]
fn folded_runs_that_touch_are_one() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        st.set_segment_events(2);
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        for round in 0..2 {
            for n in 0..4 {
                take(
                    b,
                    &mut st,
                    s,
                    &au.create(&format!("{round}-{n}.txt"), "x").1,
                );
            }
            let keep = Keep {
                versions: vec![st.stream_version(b, s).expect("a version")],
            };
            while let Step::More { .. } =
                spor::compact_step(b, &mut st, s, &keep, 65_536).expect("a step")
            {}
        }
        drop(st);
        let c = urdr::open_fixture(&d.path().join("streams.db")).expect("the file");
        let (rows, first): (i64, i64) = c
            .query_row(
                "select count(*), min(first) from seq_folded where stream = ?1",
                [s.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("the ranges");
        assert_eq!((rows, first), (1, 0));
    })
    .unwrap();
}
