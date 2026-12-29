//! Dates and spans as text: the one conversion between epoch seconds and RFC 3339, and the one duration syntax.
//!
//! **Duration syntax.** One or more `NUMBER UNIT` pairs, written together with no space: `250ms`, `45s`, `5m`, `2h`,
//! `3d`, `1h30m`, `1d2h3m4s5ms`. The units are `ms`, `s`, `m`, `h` and `d`; a number is whole digits. [`format_duration`]
//! prints the largest unit first and skips zeros (`1m30s`, `0s` for none), so [`parse_duration`] reads back what it
//! prints.

use std::time::Duration;

/// The civil date (year, month 1-12, day 1-31) of DAYS since 1970-01-01 (proleptic Gregorian; Howard Hinnant's
/// `civil_from_days`). The one place calendar arithmetic is written.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

/// The days from 1970-01-01 to the civil date Y-M-D (Howard Hinnant's `days_from_civil`); the inverse of
/// [`civil_from_days`].
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The UTC day of SECS since the Unix epoch as `2026-11-06`.
pub fn day(secs: u64) -> String {
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A time on the clock of this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Local {
    /// The civil day, as days since 1970-01-01 ([`civil_from_days`]).
    pub day: i64,
    /// The minute of that day, from 0.
    pub minute: u32,
}

/// SECS since the Unix epoch in the time zone of this machine; in UTC when the system cannot say.
pub fn local(secs: u64) -> Local {
    let utc = Local {
        day: (secs / 86_400) as i64,
        minute: (secs % 86_400 / 60) as u32,
    };
    // the type is the one of localtime_r: its name is deprecated for musl
    let Ok(t) = secs.try_into() else {
        return utc;
    };
    // SAFETY: `tm` is plain data, for which zeroed is a valid value; localtime_r writes only into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to values of this frame, which live through the call.
    if unsafe { libc::localtime_r(&t, &mut tm).is_null() } {
        return utc;
    }
    Local {
        day: days_from_civil(
            i64::from(tm.tm_year) + 1900,
            i64::from(tm.tm_mon) + 1,
            i64::from(tm.tm_mday),
        ),
        minute: (tm.tm_hour * 60 + tm.tm_min) as u32,
    }
}

/// SECS since the Unix epoch as `2026-11-06T00:00:00Z` (UTC, whole seconds).
pub fn rfc3339(secs: u64) -> String {
    let rem = secs % 86_400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        day(secs),
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// An RFC 3339 time as Unix seconds. A fraction is dropped, a `+hh:mm` or `-hh:mm` offset is applied, and no zone is UTC;
/// a date with no time, a field out of range and a time before the epoch are `None`.
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let (date, rest) = s.trim().split_once('T')?;
    let mut d = date.split('-');
    let (y, m, day): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    if d.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, offset) = match rest.find(['Z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "Z"),
    };
    let mut t = clock.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.split('.').next()?.parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..=60).contains(&sec) {
        return None;
    }
    let off = match offset {
        "Z" => 0,
        o => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let (oh, om) = o[1..].split_once(':').unwrap_or((&o[1..], "0"));
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
        }
    };
    u64::try_from(days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + sec - off).ok()
}

/// S as a [`Duration`] (the syntax is in the module's doc); `None` for anything else, or more than a `Duration` holds.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let mut rest = s.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total_ms: u64 = 0;
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let n: u64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (unit_ms, len) = if rest.starts_with("ms") {
            (1, 2)
        } else if rest.starts_with('s') {
            (1000, 1)
        } else if rest.starts_with('m') {
            (60_000, 1)
        } else if rest.starts_with('h') {
            (3_600_000, 1)
        } else if rest.starts_with('d') {
            (86_400_000, 1)
        } else {
            return None;
        };
        total_ms = total_ms.checked_add(n.checked_mul(unit_ms)?)?;
        rest = &rest[len..];
    }
    Some(Duration::from_millis(total_ms))
}

/// D (to the millisecond) in the syntax [`parse_duration`] reads.
pub fn format_duration(d: Duration) -> String {
    let mut ms = d.as_millis();
    let mut out = String::new();
    for (unit_ms, name) in [
        (86_400_000, "d"),
        (3_600_000, "h"),
        (60_000, "m"),
        (1000, "s"),
        (1, "ms"),
    ] {
        if ms >= unit_ms {
            out.push_str(&format!("{}{name}", ms / unit_ms));
            ms %= unit_ms;
        }
    }
    if out.is_empty() {
        out.push_str("0s");
    }
    out
}

/// A span for a line of prose, to the second below a minute and to the minute above: `30 s`, `4 min`.
pub fn span_short(secs: f64) -> String {
    if secs < 60.0 {
        format!("{} s", secs.round() as i64)
    } else {
        format!("{} min", (secs / 60.0).round() as i64)
    }
}

/// A span in hours or minutes: `3 h`, `1.5 h` (a tenth of an hour apart from whole), `40 min`.
pub fn span_hours(secs: f64) -> String {
    if secs >= 3600.0 {
        let h = secs / 3600.0;
        if (h - h.round()).abs() < 0.05 {
            format!("{:.0} h", h.round())
        } else {
            format!("{h:.1} h")
        }
    } else {
        format!("{:.0} min", (secs / 60.0).round())
    }
}

/// A span in hours and minutes: 7800 s is `2 h 10`, 14400 is `4 h`, 600 is `10 min`.
pub fn span_hm(secs: f64) -> String {
    let m = (secs / 60.0).round() as u64;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m}"),
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    #[test]
    fn spans_read_as_the_lines_that_had_them() {
        assert_eq!(span_short(30.0), "30 s");
        assert_eq!(span_short(240.0), "4 min");
        assert_eq!(span_hours(3.0 * 3600.0), "3 h");
        assert_eq!(span_hours(5400.0), "1.5 h");
        assert_eq!(span_hours(2400.0), "40 min");
        assert_eq!(span_hm(7800.0), "2 h 10");
        assert_eq!(span_hm(14400.0), "4 h");
        assert_eq!(span_hm(600.0), "10 min");
    }
}
