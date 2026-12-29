//! Task 8: undo by one writer, by the identity of chars.

use super::common::{Author, bus, on, open, take, text_of, writer};
use skra::TaskId;
use spor::UndoScope;

#[test]
fn per_writer_undo_after_merge() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, dir.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("u.txt", "base");
        take(b2, &mut st, trunk, &evs);
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let mut b = Author::new(wb);
        b.see(&evs);
        let ea = a.insert(doc, 4, " A");
        take(b2, &mut st, trunk, &[ea]);
        let eb = b.insert(doc, 0, "B ");
        take(b2, &mut st, fork, &[eb]);
        st.merge(b2, trunk, fork).expect("a merge");
        assert_eq!(text_of(b2, &mut st, trunk, "u.txt"), "B base A");
        // a takes back its own change: b's stays
        let inv = st
            .undo_writer(b2, trunk, wa, UndoScope::Last)
            .expect("an undo");
        assert_eq!(inv.len(), 1);
        assert!(inv.iter().all(|e| e.id.writer == wa));
        assert_eq!(text_of(b2, &mut st, trunk, "u.txt"), "B base");
        // b takes back its own: only the base is left
        st.undo_writer(b2, trunk, wb, UndoScope::Last)
            .expect("an undo");
        assert_eq!(text_of(b2, &mut st, trunk, "u.txt"), "base");
    })
    .unwrap();
}

#[test]
fn undo_after_a_later_delete_restores_only_own_chars() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, dir.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("u.txt", "0123456789");
        take(b2, &mut st, s, &evs);
        // a deletes "3456"; b (who has seen that) then inserts in the gap's neighbours and deletes "2" and "7"
        let del = a.delete(doc, 3, 4, "3456");
        take(b2, &mut st, s, std::slice::from_ref(&del));
        let mut b = Author::new(wb);
        b.see(&evs);
        b.see(std::slice::from_ref(&del));
        let d2 = b.delete(doc, 2, 1, "2");
        let d7 = b.delete(doc, 2, 1, "7");
        take(b2, &mut st, s, &[d2, d7]);
        assert_eq!(text_of(b2, &mut st, s, "u.txt"), "0189");
        // a's undo restores a's four chars; "2" and "7" were deleted by b and stay deleted
        st.undo_writer(b2, s, wa, UndoScope::Group(vec![del.id]))
            .expect("an undo");
        assert_eq!(text_of(b2, &mut st, s, "u.txt"), "01345689");
    })
    .unwrap();
}

#[test]
fn a_second_undo_goes_back_one_more_and_a_writer_with_nothing_gets_an_empty_list() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b, dir.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut a = Author::new(w);
        let (doc, evs) = a.create("u.txt", "x");
        take(b, &mut st, s, &evs);
        let e1 = a.insert(doc, 1, "y");
        let e2 = a.insert(doc, 2, "z");
        take(b, &mut st, s, &[e1, e2]);
        assert_eq!(text_of(b, &mut st, s, "u.txt"), "xyz");
        st.undo_writer(b, s, w, UndoScope::Last).expect("undo");
        assert_eq!(text_of(b, &mut st, s, "u.txt"), "xy");
        st.undo_writer(b, s, w, UndoScope::Last).expect("undo");
        assert_eq!(
            text_of(b, &mut st, s, "u.txt"),
            "x",
            "the second undo takes back the one before"
        );
        let other = writer(&mut st, "nobody");
        assert!(
            st.undo_writer(b, s, other, UndoScope::Last)
                .expect("undo")
                .is_empty()
        );
    })
    .unwrap();
}
