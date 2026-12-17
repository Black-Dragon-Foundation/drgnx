//! `domr`: the conformance runner's summary line, `N passed, M skipped[, P pending], K failed`. It names no row (the line
//! counts them), so the stage's test count is the line's: `ran` is every row it reports, the passed, the skipped and the
//! failed. A run whose selector matched no row prints `0 passed, 0 skipped, 0 failed`, which is a count of 0, never
//! "this parser counts none": a check that gave one selector to every shard sums the shards' counts.

use super::{Counts, Parsed};

/// The counts of the last summary line in LOG; none when it has none.
fn summary(text: &str) -> Option<(u32, u32, u32)> {
    text.lines().rev().find_map(|line| {
        let mut words = line.split(", ");
        let num = |w: Option<&str>, tail: &str| -> Option<u32> {
            w?.trim().strip_suffix(tail)?.trim().parse().ok()
        };
        let passed = num(words.next(), "passed")?;
        let skipped = num(words.next(), "skipped")?;
        let mut next = words.next()?;
        if next.ends_with("pending") {
            next = words.next()?;
        }
        let failed = num(Some(next), "failed")?;
        words.next().is_none().then_some((passed, skipped, failed))
    })
}

pub(super) fn parse(log: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(log);
    let mut p = Parsed::counting();
    if let Some((passed, skipped, failed)) = summary(&text) {
        p.counts = Counts {
            ran: passed + skipped + failed,
            passed,
            failed,
            skipped,
            crashed: 0,
        };
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] The summary line is the count: passed, skipped and failed rows are the rows ran; a pending count between does
    /// not break it; a line that is not a summary counts nothing.
    #[test]
    fn the_summary_line_is_the_count() {
        let c = |log: &str| parse(log.as_bytes()).counts;
        assert_eq!(
            c("PASS a/x\n3 passed, 1 skipped, 2 failed\n"),
            Counts {
                ran: 6,
                passed: 3,
                failed: 2,
                skipped: 1,
                crashed: 0
            }
        );
        assert_eq!(
            c("1 passed, 0 skipped, 2 pending, 0 failed\n").ran,
            1 + 0 + 0
        );
        assert_eq!(
            c("0 passed, 0 skipped, 0 failed\ndomr: no row matches --only x/*\n").ran,
            0,
            "an empty selection is a count of 0"
        );
        assert_eq!(c("no summary here\n"), Counts::default());
        assert!(
            parse(b"").counts_rows,
            "the parser counts rows: 0 is a count"
        );
        // the last summary wins
        assert_eq!(
            c("1 passed, 0 skipped, 0 failed\n2 passed, 0 skipped, 0 failed\n").ran,
            2
        );
    }
}
