//! The sizes that are not read: the event that found them reads all of them, and then the limit is judged.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, with the real register and folders.

use super::*;
use crate::sync::register::Change;

fn unread(reg: &Register) -> usize {
    let items = reg.items();
    items.iter().filter(|i| !i.sizing.settled()).count()
}

/// [D] (review of the flat folder, 2026-12-28: the limit did not act until some other event came) The time of one read ends
/// before all sizes are read. The same event goes on, with no other event and no clock, and with the last size it finds the
/// runner over its limit: the oldest item goes, and no other one.
#[test]
fn an_event_reads_all_sizes_and_then_judges_the_limit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, ..) = serve(b, d.path());
        hello(b, &mut s);
        let ids = ["outputs/x", "outputs/y", "outputs/z"];
        for (n, id) in ids.iter().enumerate() {
            put_of(b, d.path(), id, ItemKind::Output, n as u64 + 1, 0);
        }
        let root = d.path().join("root");
        let mut reg = Register::open(b, &root).unwrap();
        reg.measure(b, Duration::from_secs(60));
        assert_eq!(unread(&reg), 0);
        let all = forseti::disk::freed::ours(&reg.items());
        for id in ids {
            reg.transition(b, id, Change::Measuring, 3).unwrap();
        }
        one_size_a_read(b, &mut reg, Some(all - 1));
        out.take();
        assert!(s.disk_event() == Next::Go);
        let reg = Register::open(b, &root).unwrap();
        assert_eq!(unread(&reg), 0, "{:?}", reg.items());
        let left = ids.map(|id| reg.get(id).is_some());
        assert_eq!(left, [false, true, true]);
        let last = reports(out.take()).pop().expect("a report");
        assert!(last.items.iter().all(|i| i.sizing.settled()));
    })
    .unwrap();
}

/// [D] (the same review) The removal of an artifact makes the sizes of the others unknown (they may have had its files). The
/// pass that removed it owes their read: no other event has to come.
#[test]
fn the_sizes_that_a_removal_changed_are_read_after_the_pass() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, ..) = serve(b, d.path());
        hello(b, &mut s);
        for id in ["artifacts/x", "artifacts/y", "artifacts/z"] {
            put(b, d.path(), id, ItemKind::Artifact, 0);
        }
        let root = d.path().join("root");
        one_size_a_read(b, &mut Register::open(b, &root).unwrap(), None);
        out.take();
        assert!(s.evict(7, vec!["artifacts/x".into()], "the test".into()) == Next::Go);
        let reg = Register::open(b, &root).unwrap();
        assert_eq!(reg.get("artifacts/x"), None);
        assert_eq!(unread(&reg), 0, "{:?}", reg.items());
    })
    .unwrap();
}

/// [D] (the second review of the flat folder, 2026-12-28: a whole report after each turn) One event that reads the sizes in
/// several turns says the disk once, at its last turn.
#[test]
fn an_event_of_several_turns_sends_one_report() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, ..) = serve(b, d.path());
        hello(b, &mut s);
        for id in ["outputs/x", "outputs/y", "outputs/z"] {
            put_of(b, d.path(), id, ItemKind::Output, 1, 0);
        }
        let mut reg = Register::open(b, &d.path().join("root")).unwrap();
        assert_eq!(unread(&reg), 3);
        one_size_a_read(b, &mut reg, None);
        out.take();
        assert!(s.disk_event() == Next::Go);
        let all = reports(out.take());
        assert_eq!(all.len(), 1);
        assert!(all[0].items.iter().all(|i| i.sizing.settled()));
    })
    .unwrap();
}

/// [D] (the same review) An event that cannot read the register, or cannot write the sizes that it read, stays owed. It does not
/// come back at once: the end of the next pass runs it.
#[test]
fn an_event_that_failed_runs_again_after_the_next_one() {
    saman::entry(|b| {
        for what in ["register.json", "register.lock"] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, ..) = serve(b, d.path());
            hello(b, &mut s);
            put_of(b, d.path(), "outputs/x", ItemKind::Output, 1, 0);
            let root = d.path().join("root");
            let left = || unread(&Register::open(b, &root).unwrap());
            assert_eq!(left(), 1);
            // a folder has its name for a moment, so it is not read and not written
            let (at, aside) = (root.join(what), d.path().join("aside"));
            eitri::fs::rename(b, &at, &aside).unwrap();
            eitri::fs::create_dir(b, &at).unwrap();
            assert!(s.disk_event() == Next::Go);
            eitri::fs::remove_dir(b, &at).unwrap();
            eitri::fs::rename(b, &aside, &at).unwrap();
            assert!(s.disk.event_owed, "{what}");
            assert_eq!(left(), 1, "{what}: the setup");
            assert!(s.evict(7, vec!["outputs/none".into()], "the test".into()) == Next::Go);
            assert_eq!(left(), 0, "{what}");
            assert!(!s.disk.event_owed, "{what}");
        }
    })
    .unwrap();
}
