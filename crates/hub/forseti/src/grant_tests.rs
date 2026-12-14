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

fn basis(evictions: u32) -> Basis {
    let settings = SizingSettings::default();
    Basis {
        estimate: Estimate::Unknown {
            why: UnknownWhy::NoRows,
        },
        mode: WarmMode::Warm,
        predicted: Predicted::Cold,
        unit_mib: None,
        has_jobs: false,
        oom_jobs: None,
        evictions,
        settings,
    }
}

/// [D] pure (design §5.5, "After an eviction"): after `evict-max` evictions the next attempt is a probe: it reserves its
/// whole cap, so no other program's load can leave it above its reservation. One eviction fewer, it is sized as before.
#[test]
fn the_evict_max_th_eviction_makes_the_next_attempt_a_probe() {
    let max = SizingSettings::default().evict_max;
    let m = machine(Profile::Workstation);
    let limits = Limits::for_profile(Profile::Workstation, m.mem_total_mib, 8);
    let b = budget(&m, &limits);
    let mut s = spec("small");
    s.mem_mib = Range { min: 256, max: 512 };
    let sized = size_for(Some(&basis(max)), "small", &s, &m, &limits, &b, 0).unwrap();
    assert!(sized.probe, "{sized:?}");
    assert_eq!(sized.why, SizeWhy::Probe);
    assert_eq!(
        (sized.grant.reserve_mib, sized.grant.mem_cap_mib),
        (512, 512)
    );
    let sized = size_for(Some(&basis(max - 1)), "small", &s, &m, &limits, &b, 0).unwrap();
    assert!(!sized.probe, "{sized:?}");
    assert_eq!(sized.why, SizeWhy::Light);
}

/// [D] pure: that probe waits for room for its whole cap; it never starts on less.
#[test]
fn a_probe_after_evictions_waits_for_room_for_its_whole_cap() {
    let max = SizingSettings::default().evict_max;
    let mut m = machine(Profile::Workstation);
    let limits = Limits::for_profile(Profile::Workstation, m.mem_total_mib, 8);
    m.mem_available_mib = 100;
    let b = budget(&m, &limits);
    let mut s = spec("small");
    s.mem_mib = Range { min: 64, max: 4096 };
    match size_for(Some(&basis(max)), "small", &s, &m, &limits, &b, 0) {
        Err(crate::model::WaitReason::NoRoom { need_mib, .. }) => assert_eq!(need_mib, 4096),
        other => panic!("{other:?}"),
    }
}
