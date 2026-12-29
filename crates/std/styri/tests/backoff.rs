//! The one backoff ([`styri::Backoff`]): each use keeps its old numbers; the wait grows by the factor up to the cap and
//! ends at the stop.

use styri::{Backoff, Steps};

// [D] pure: the runner redial's old table (5, 15, 45, then every 120 s) is a backoff of first 5 s, factor 3, cap 120 s
#[test]
fn the_redial_table_is_a_backoff_of_factor_three_with_a_cap() {
    let b = Backoff::of(5_000, 3, 120_000);
    let waits: Vec<u64> = (0..6).map(|n| b.wait_ms(n).unwrap()).collect();
    assert_eq!(waits, [5_000, 15_000, 45_000, 120_000, 120_000, 120_000]);
    assert_eq!(
        b.wait_ms(u32::MAX),
        Some(120_000),
        "no overflow past the cap"
    );
}

// [D] pure: a doubling with a stop gives up after its tries
#[test]
fn a_backoff_with_a_stop_gives_up_after_its_tries() {
    let b = Backoff::of(1_000, 2, 30_000).stop_after(3);
    assert_eq!(b.wait_ms(0), Some(1_000));
    assert_eq!(b.wait_ms(2), Some(4_000));
    assert_eq!(b.wait_ms(3), None);
}

// [D] pure: numbers that make no backoff are refused, from a setting too
#[test]
fn a_backoff_of_no_wait_or_a_cap_under_the_first_is_refused() {
    assert!(Backoff::new(0, 2, 10, None).is_err());
    assert!(Backoff::new(10, 0, 100, None).is_err());
    assert!(Backoff::new(100, 2, 10, None).is_err());
    let s: Result<Backoff, _> =
        serde_json::from_str(r#"{"first_ms": 5, "factor": 2, "cap_ms": 1}"#);
    assert!(s.is_err());
    let b: Backoff = serde_json::from_str(r#"{"first_ms": 5, "factor": 2, "cap_ms": 40}"#).unwrap();
    assert_eq!(Steps::from(b).stop, None);
    assert_eq!(b.wait_ms(3), Some(40));
}
