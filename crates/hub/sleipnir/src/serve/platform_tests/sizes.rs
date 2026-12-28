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
