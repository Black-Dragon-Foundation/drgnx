//! The phases of one attempt, as the runner measures them. The runner's serve notes the phases before the launch (the
//! checkout, the borrowed output folders, the launch) in the attempt's folder as they end; job-exec adds its own (setup,
//! command, results-write) and puts all of them into `result.json` ([`super::result::ResultJson::phases`]). The hub keeps
//! them with the job's end. One file, one writer for each row: a row is written once, by the part that measured it.

use forseti::phase_row::PhaseRow;
use std::io;
use std::path::Path;

/// The file in the attempt's folder.
pub const FILE: &str = "phases.json";

/// The row of phase NAME that LAP started and that ends now.
pub fn row(name: &str, lap: &stund::Lap) -> PhaseRow {
    PhaseRow {
        phase: name.into(),
        start: lap.start_s(),
        secs: lap.secs(),
    }
}

/// ROW added to the attempt's file in DIR, after the rows that are there.
pub fn note(b: &saman::Blocking, dir: &Path, row: PhaseRow) -> io::Result<()> {
    note_all(b, dir, [row])
}

/// The rows MORE added in one write, as [`note`] adds one (each write waits for the disk).
pub fn note_all(
    b: &saman::Blocking,
    dir: &Path,
    more: impl IntoIterator<Item = PhaseRow>,
) -> io::Result<()> {
    let mut rows = read(b, dir);
    rows.extend(more);
    let text = serde_json::to_string(&rows).map_err(io::Error::other)?;
    eitri::fs::write_atomic(b, &dir.join(FILE), &text)
}

/// The rows in DIR's file, oldest first; none when there is no file, or when it is no list of rows (a phase time is a
/// measure, never a reason to fail an attempt).
pub fn read(b: &saman::Blocking, dir: &Path) -> Vec<PhaseRow> {
    eitri::fs::read_to_string(b, dir.join(FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, start: u64, secs: f64) -> PhaseRow {
        PhaseRow {
            phase: name.into(),
            start,
            secs,
        }
    }

    /// [D] The rows noted in an attempt's folder are read back in the order they were noted.
    #[test]
    fn noted_rows_read_back_in_order() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            note(b, d.path(), r("checkout", 10, 1.5)).unwrap();
            note(b, d.path(), r("launch", 12, 0.25)).unwrap();
            assert_eq!(
                read(b, d.path()),
                vec![r("checkout", 10, 1.5), r("launch", 12, 0.25)]
            );
        })
        .unwrap();
    }

    /// [D] A folder with no file, or with a file that is no list of rows, has no rows: a measure never fails an attempt.
    #[test]
    fn a_missing_or_broken_file_has_no_rows() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert!(read(b, d.path()).is_empty());
            eitri::replace_file(b, std::path::Path::new(&d.path().join(FILE)), b"{not rows")
                .unwrap();
            assert!(read(b, d.path()).is_empty());
            // and a row can be noted after a broken file: the broken rows are dropped
            note(b, d.path(), r("launch", 5, 0.5)).unwrap();
            assert_eq!(read(b, d.path()), vec![r("launch", 5, 0.5)]);
        })
        .unwrap();
    }

    /// [D] A row is its lap: the time of day it began and the seconds it lasted, on the installed clock.
    #[test]
    fn a_row_is_a_lap_on_the_installed_clock() {
        use std::time::{Duration, UNIX_EPOCH};
        let clock = stund::Manual::with_wall(UNIX_EPOCH + Duration::from_secs(40));
        let _on = clock.on_this_thread();
        let lap = stund::Lap::start();
        clock.advance(Duration::from_secs(3));
        assert_eq!(row("command", &lap), r("command", 40, 3.0));
    }
}
