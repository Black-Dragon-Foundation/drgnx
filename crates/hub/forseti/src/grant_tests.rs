//! test-pattern: pure (D): the machine, the job and the basis are values the test gives; nothing is read and nothing
//! sleeps.

use crate::admit::budget;
use crate::estimate::{Estimate, UnknownWhy};
use crate::grant::{Basis, SizeWhy, size_for};
use crate::history::Predicted;
use crate::model::{Limits, Profile, Range};
use crate::sizing::SizingSettings;
use crate::testkit::{machine, spec};
use crate::warm::WarmMode;

/// [D] pure: the evictions of a job in its basis never make it a probe. The hub ends a job `evicted` at the eviction that
/// reaches `evict-max` (the job store counts them), so a job that is sized again has fewer; the count in the basis is for
/// `jobs why` only.
#[test]
fn the_evictions_in_the_basis_never_make_a_probe() {
    let settings = SizingSettings::default();
    let basis = Basis {
        estimate: Estimate::Unknown {
            why: UnknownWhy::NoRows,
        },
        mode: WarmMode::Warm,
        predicted: Predicted::Cold,
        unit_mib: None,
        has_jobs: false,
        oom_jobs: None,
        evictions: settings.evict_max,
        settings,
    };
    let m = machine(Profile::Workstation);
    let limits = Limits::for_profile(Profile::Workstation, m.mem_total_mib, 8);
    let b = budget(&m, &limits);
    let mut s = spec("small");
    s.mem_mib = Range { min: 256, max: 512 };
    let sized = size_for(Some(&basis), "small", &s, &m, &limits, &b, 0).unwrap();
    assert!(!sized.probe, "{sized:?}");
    assert_eq!(sized.why, SizeWhy::Light);
}
