//! streams.db's schema chain: the generated tests, and a newer file refused untouched.

use super::common::{Author, bus, key, on, open, take, writer};
use skra::{DocId, StreamId, TaskId};
use spor::{Cause, Store, TakeFrom};

urdr::schema_tests!(spor::SCHEMA_CHAIN);

#[test]
fn the_store_file_opens_only_through_its_schema() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        drop(Store::open(b, d.path(), key(), bus()).expect("a new store"));
        let file = d.path().join("streams.db");
        {
            let c = urdr::open_fixture(&file).expect("the file");
            c.execute("update meta set value = '99' where key = 'schema'", [])
                .expect("a newer schema number");
        }
        let before = eitri::fs::read(b, &file).expect("bytes");
        assert!(
            Store::open(b, d.path(), key(), bus()).is_err(),
            "a newer streams file must not open"
        );
        assert_eq!(
            eitri::fs::read(b, &file).expect("bytes"),
            before,
            "never written"
        );
        assert!(eitri::fs::present(b, &file), "never deleted");
    })
    .unwrap();
}

fn text(b: &saman::Blocking, st: &mut Store, s: StreamId, doc: DocId) -> String {
    let v = st.stream_version(b, s).expect("a version");
    let at = st.doc_at_any(b, s, doc, &v).expect("the document");
    at.text.iter().collect()
}

/// Schema step 6 on a store of the version before with many events, a fork and a revert: the texts and the revert stay, a writer that is there starts
/// far above its numbers, and the store goes on taking its events.
#[test]
fn step_6_starts_the_writers_of_a_full_store_above_their_numbers() {
    urdr::schema::testing::as_the_update();
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let (s, fork, doc, w, held, x, reverted, texts) = {
            let mut st = open(b, d.path(), &bus());
            let s = st.trunk(&on("main")).expect("a trunk");
            let w = writer(&mut st, "a");
            let mut au = Author::new(w);
            let (doc, mut evs) = au.create("a.txt", "x");
            for i in 0..20_000 {
                evs.push(au.insert(doc, 1 + i, "y"));
            }
            take(b, &mut st, s, &evs);
            let last = evs.last().expect("an event").id;
            let fork = st
                .stream_for(b, Some(TaskId(7)), &on("main"))
                .expect("a fork");
            let mut there = Author::new(writer(&mut st, "there"));
            there.task = Some(TaskId(7));
            there.see(&evs);
            let edit = there.insert(doc, 0, "f");
            take(b, &mut st, fork, &[edit]);
            let taker = writer(&mut st, "revert");
            st.undo_group(b, s, taker, &[last], &Cause::default())
                .expect("the revert");
            let texts = [text(b, &mut st, s, doc), text(b, &mut st, fork, doc)];
            let x = writer(&mut st, "folded away");
            (s, fork, doc, w, au.seq(), x, last, texts)
        };
        {
            let c = urdr::open_fixture(&d.path().join("streams.db")).expect("the file");
            for sql in [
                "drop table writer_top",
                "drop table seq_folded",
                "drop table journal_base",
                "drop table unknown",
                "drop table on_disk",
                "alter table quarantine drop column event",
                "drop index streams_branch",
                "alter table streams drop column repo",
                "create unique index streams_branch on streams(branch) where branch is not null",
                "create table seq_floor(stream integer not null, writer blob not null, seq integer not null, \
                 primary key(stream, writer)) without rowid",
                "update meta set value = '5' where key = 'schema'",
            ] {
                c.execute(sql, []).expect("back to version 5");
            }
            // a floor that the version before left: the numbers below 5 of a writer were folded, or were never there
            c.execute(
                "insert into seq_floor(stream, writer, seq) values (?1, ?2, 5)",
                (s.0 as i64, &x.0[..]),
            )
            .expect("a floor");
        }
        let mut st = open(b, d.path(), &bus());
        assert_eq!(
            [text(b, &mut st, s, doc), text(b, &mut st, fork, doc)],
            texts
        );
        assert!(st.undone(b, s).expect("the reverts").contains(&reverted));
        // the trunk and its fork are of no repository now, and a repository's trunk is another one
        assert!(st.of_an_old_trunk(s).expect("the trunk"));
        assert!(st.of_an_old_trunk(fork).expect("the fork"));
        let trunk = st.trunk(&on("main")).expect("a new trunk");
        assert_ne!(trunk, s);
        assert!(!st.of_an_old_trunk(trunk).expect("the new trunk"));
        let next = st.next_seq(w).expect("seq");
        assert_eq!(next, 1 << 40);
        assert!(next > held);
        let mut au = Author::new(w);
        au.number_from(next);
        take(b, &mut st, s, &au.create("b.txt", "after the step").1);
        assert_eq!(st.next_seq(w).expect("seq"), next + 2);
        st.verify(b, s).expect("the seals");
        // what only the old floor covers is not dropped as a duplicate with no word
        let mut under = Author::new(x);
        under.number_from(3);
        let under = under.create("c.txt", "c").1;
        st.take(b, s, &under, &Cause::default(), TakeFrom::Tool)
            .expect_err("a number that the old floor covers");
    })
    .unwrap();
}
