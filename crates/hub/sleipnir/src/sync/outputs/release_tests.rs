//! test-pattern: pure (D): the phase row of a release (`outputs-release`; a merge is the settle's, never the release's).

use super::release_rows;
use forseti::phase_row::name;

// [D] (the release of 474 to 562 s of 2026-12-19, which had no row) A release has its own phase row. A layer merge is no
// part of a release (P6 step A: the settle after the result runs it), so a release has no merge row.
#[test]
fn a_release_has_its_own_phase_row_and_no_merge_row() {
    let lap = stund::Lap::start();
    let rows = release_rows(&lap);
    assert_eq!(
        rows.iter().map(|r| r.phase.as_str()).collect::<Vec<_>>(),
        [name::OUTPUTS_RELEASE]
    );
}
