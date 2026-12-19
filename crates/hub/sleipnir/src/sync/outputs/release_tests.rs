//! test-pattern: pure (D): the phase rows of a release (`outputs-release`, and `outputs-merge` when layers merged).

use super::{Released, release_rows};
use forseti::phase_row::name;

// [D] (the release of 474 to 562 s of 2026-12-19, which had no row) A release has its own phase row; a release that merged
// layers has a second row for the merges, so the row says what the time was made of. Neither row is made for nothing.
#[test]
fn a_release_has_its_own_phase_row_and_its_merges_have_one() {
    let lap = stund::Lap::start();
    let rows = release_rows(&lap, &Released::default());
    assert_eq!(
        rows.iter().map(|r| r.phase.as_str()).collect::<Vec<_>>(),
        [name::OUTPUTS_RELEASE],
        "the release row, and no merge row without a merge"
    );
    let merged = Released {
        merge_secs: 2.5,
        ..Released::default()
    };
    let rows = release_rows(&lap, &merged);
    assert_eq!(
        rows.iter().map(|r| r.phase.as_str()).collect::<Vec<_>>(),
        [name::OUTPUTS_RELEASE, name::OUTPUTS_MERGE]
    );
    assert_eq!(rows[1].secs, 2.5);
}
