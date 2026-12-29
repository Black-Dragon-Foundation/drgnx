//! Dates and spans: epoch seconds to RFC 3339 and back, and the one duration syntax (`1h30m`).
//!
//! test-pattern: [D] pure. Fixed instants and refusals as examples; a proptest holds each pair to its round trip.

use std::time::Duration;

use proptest::prelude::*;

#[test]
fn rfc3339_names_known_instants() {
    assert_eq!(stund::rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(stund::rfc3339(1_793_923_200), "2026-11-06T00:00:00Z");
    assert_eq!(stund::rfc3339(951_782_400 + 86_399), "2000-02-29T23:59:59Z");
    assert_eq!(stund::rfc3339(1_440_938_160), "2015-08-30T12:36:00Z");
}

#[test]
fn day_and_the_civil_pair_agree() {
    assert_eq!(stund::day(0), "1970-01-01");
    assert_eq!(stund::day(86_399), "1970-01-01");
    assert_eq!(stund::day(86_400), "1970-01-02");
    assert_eq!(stund::day(19_782 * 86_400 + 3_600), "2024-02-29");
    assert_eq!(stund::day(19_783 * 86_400), "2024-03-01");
    assert_eq!(stund::civil_from_days(11_017), (2000, 3, 1));
    for days in [-800_000_i64, -1, 0, 59, 11_016, 19_782, 2_932_896] {
        let (y, m, d) = stund::civil_from_days(days);
        assert_eq!(stund::days_from_civil(y, i64::from(m), i64::from(d)), days);
    }
}

#[test]
fn a_local_time_is_at_most_a_day_from_utc() {
    // whichever zone the machine has
    for secs in [86_400_u64, 951_782_400 + 86_399, 1_793_923_200] {
        let at = stund::local(secs);
        let far = at.day * 1440 + i64::from(at.minute) - (secs / 60) as i64;
        assert!((-12 * 60..=14 * 60).contains(&far), "{secs}: {at:?}");
        assert!(at.minute < 1440);
        let later = stund::local(secs + 60);
        let minutes = |t: stund::Local| t.day * 1440 + i64::from(t.minute);
        assert_eq!(minutes(later) - minutes(at), 1);
    }
}

#[test]
fn parse_rfc3339_takes_what_providers_print() {
    let t = stund::parse_rfc3339;
    assert_eq!(t("2026-11-06T00:00:00Z"), Some(1_793_923_200));
    assert_eq!(t(" 2026-11-06T00:00:00Z\n"), Some(1_793_923_200));
    assert_eq!(t("2026-11-06T00:00:00.250Z"), Some(1_793_923_200));
    assert_eq!(t("2026-11-06T01:00:00+01:00"), Some(1_793_923_200));
    assert_eq!(t("2026-11-05T19:00:00-05:00"), Some(1_793_923_200));
    assert_eq!(
        t("2026-11-06T00:00:00"),
        Some(1_793_923_200),
        "no zone is UTC"
    );
    assert_eq!(t("2000-02-29T00:00:00Z"), Some(951_782_400));
}

#[test]
fn parse_rfc3339_refuses_what_is_not_a_time() {
    let t = stund::parse_rfc3339;
    assert_eq!(t("2026-11-06"), None, "a date alone");
    assert_eq!(t(""), None);
    assert_eq!(t("later"), None);
    assert_eq!(t("2026-13-06T00:00:00Z"), None, "month 13");
    assert_eq!(t("2026-11-32T00:00:00Z"), None, "day 32");
    assert_eq!(t("2026-11-06T24:00:00Z"), None, "hour 24");
    assert_eq!(t("2026-11-06T00:61:00Z"), None, "minute 61");
    assert_eq!(t("1969-12-31T23:59:59Z"), None, "before the epoch");
}

#[test]
fn a_duration_is_a_run_of_number_and_unit() {
    let d = stund::parse_duration;
    assert_eq!(d("250ms"), Some(Duration::from_millis(250)));
    assert_eq!(d("45s"), Some(Duration::from_secs(45)));
    assert_eq!(d("5m"), Some(Duration::from_secs(300)));
    assert_eq!(d("2h"), Some(Duration::from_secs(7200)));
    assert_eq!(d("3d"), Some(Duration::from_secs(259_200)));
    assert_eq!(d("1h30m"), Some(Duration::from_secs(5400)));
    assert_eq!(
        d(" 1d2h3m4s5ms "),
        Some(Duration::from_millis(((26 * 60 + 3) * 60 + 4) * 1000 + 5))
    );
    assert_eq!(d("0s"), Some(Duration::ZERO));
}

#[test]
fn a_duration_refuses_what_does_not_say_its_unit() {
    let d = stund::parse_duration;
    assert_eq!(d(""), None);
    assert_eq!(d("5"), None, "no unit");
    assert_eq!(d("s"), None, "no number");
    assert_eq!(d("5x"), None, "an unknown unit");
    assert_eq!(d("1h 30m"), None, "a space inside");
    assert_eq!(d("-5s"), None, "a sign");
    assert_eq!(d("1.5h"), None, "a fraction");
    assert_eq!(
        d("99999999999999999999d"),
        None,
        "more than a Duration holds"
    );
}

#[test]
fn a_duration_prints_largest_unit_first_and_skips_zeros() {
    let f = stund::format_duration;
    assert_eq!(f(Duration::ZERO), "0s");
    assert_eq!(f(Duration::from_millis(250)), "250ms");
    assert_eq!(f(Duration::from_secs(90)), "1m30s");
    assert_eq!(f(Duration::from_secs(86_400)), "1d");
    assert_eq!(f(Duration::from_millis(1500)), "1s500ms");
    assert_eq!(f(Duration::from_secs(90_061)), "1d1h1m1s");
}

proptest! {
    /// A zone is whole quarters of an hour from UTC, 14 hours at the most (all zones since 1980).
    #[test]
    fn the_time_of_this_machine_is_that_of_a_zone(secs in 315_532_800u64..=4_102_444_800) {
        let l = stund::local(secs);
        prop_assert!(l.minute < 24 * 60);
        let off = l.day * 24 * 60 + i64::from(l.minute) - (secs / 60) as i64;
        prop_assert!(off.abs() <= 14 * 60 && off % 15 == 0, "{off} minutes from UTC");
    }

    #[test]
    fn rfc3339_round_trips(secs in 0u64..=253_402_300_799) {
        prop_assert_eq!(stund::parse_rfc3339(&stund::rfc3339(secs)), Some(secs));
    }

    #[test]
    fn a_duration_round_trips(ms in 0u64..=u64::MAX / 1000) {
        let d = Duration::from_millis(ms);
        prop_assert_eq!(stund::parse_duration(&stund::format_duration(d)), Some(d));
    }
}
