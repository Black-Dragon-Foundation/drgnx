//! The editor's stall ring: what is recorded, the version of each stall, the cap and the ranking by owner.
//!
//! test-pattern: pure (D); times are given as arguments, never read from a clock.

use super::{Owner, STALL_MS, Stalls};

fn cmd(name: &str) -> Owner {
    Owner::Command(name.to_string())
}

const MS: u64 = 1000;

#[test]
fn a_handler_under_the_stall_bound_is_not_recorded() {
    let mut s = Stalls::new(8);
    let under = u64::from(STALL_MS) * MS - 1;
    assert_eq!(s.record(cmd("a"), 50 * MS, 1), None, "a 50 ms handler");
    assert_eq!(s.record(cmd("a"), under, 2), None, "one microsecond under");
    assert_eq!(s.version(), 0);
    assert!(s.ranked().is_empty());
    assert_eq!(s.dropped(), 0);
}

#[test]
fn each_stall_is_one_version() {
    let mut s = Stalls::new(8);
    let at_bound = u64::from(STALL_MS) * MS;
    assert_eq!(
        s.record(cmd("a"), at_bound, 1),
        Some(1),
        "the bound itself is a stall"
    );
    assert_eq!(s.record(Owner::Frame, 150 * MS, 2), Some(2));
    assert_eq!(s.record(Owner::Extension("x".into()), 400 * MS, 3), Some(3));
    assert_eq!(s.version(), 3);
}

#[test]
fn the_ring_keeps_the_newest_cap_and_counts_the_dropped() {
    let mut s = Stalls::new(3);
    for (i, name) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
        s.record(cmd(name), 200 * MS, i as u64);
    }
    assert_eq!(s.version(), 5);
    assert_eq!(s.dropped(), 2);
    let owners: Vec<Owner> = s.ranked().into_iter().map(|r| r.owner).collect();
    assert_eq!(owners.len(), 3);
    for kept in ["c", "d", "e"] {
        assert!(owners.contains(&cmd(kept)), "{kept} is in the ring");
    }
}

#[test]
fn ranked_orders_owners_by_total_time_then_count() {
    let mut s = Stalls::new(16);
    s.record(cmd("a"), 100 * MS, 1);
    s.record(cmd("b"), 300 * MS, 2);
    s.record(cmd("a"), 200 * MS, 3);
    s.record(cmd("c"), 500 * MS, 4);
    s.record(cmd("d"), 120 * MS, 5);
    let r = s.ranked();
    let order: Vec<&Owner> = r.iter().map(|x| &x.owner).collect();
    assert_eq!(
        order,
        [&cmd("c"), &cmd("a"), &cmd("b"), &cmd("d")],
        "a and b tie at 300 ms: more stalls first"
    );
    let a = &r[1];
    assert_eq!((a.count, a.worst_us, a.total_us), (2, 200 * MS, 300 * MS));
}
