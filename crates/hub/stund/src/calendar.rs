//! Dates and spans as text: the one conversion between epoch seconds and RFC 3339, and the one duration syntax.
//!
//! **Duration syntax.** One or more `NUMBER UNIT` pairs, written together with no space: `250ms`, `45s`, `5m`, `2h`,
//! `3d`, `1h30m`, `1d2h3m4s5ms`. The units are `ms`, `s`, `m`, `h` and `d`; a number is whole digits. [`format_duration`]
//! prints the largest unit first and skips zeros (`1m30s`, `0s` for none), so [`parse_duration`] reads back what it
//! prints.

use std::time::Duration;

/// SECS since the Unix epoch as `2026-11-06T00:00:00Z` (UTC, whole seconds).
pub fn rfc3339(_secs: u64) -> String {
    String::new()
}

/// An RFC 3339 time as Unix seconds. A fraction is dropped, a `+hh:mm` or `-hh:mm` offset is applied, and no zone is UTC;
/// a date with no time, a field out of range and a time before the epoch are `None`.
pub fn parse_rfc3339(_s: &str) -> Option<u64> {
    None
}

/// S as a [`Duration`] (the syntax is in the module's doc); `None` for anything else, or more than a `Duration` holds.
pub fn parse_duration(_s: &str) -> Option<Duration> {
    None
}

/// D (to the millisecond) in the syntax [`parse_duration`] reads.
pub fn format_duration(_d: Duration) -> String {
    String::new()
}
