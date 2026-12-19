//! test-pattern: pure (D). The one memory ceiling of a machine (the allocator design, 5.3.7) and the reserve of each role
//! in each mode (5.5): numbers in, numbers out; the machine's free memory is no input.

use forseti::MachineRole as Role;
use forseti::ceiling::{Mode, Reserve, largest_reserve_mib, machine, reserve};
use forseti::sizing::SizingSettings;

fn shared_with(reserve_mib: u64) -> SizingSettings {
    SizingSettings {
        reserve_mib: Some(reserve_mib),
        ..SizingSettings::default()
    }
}

/// [D] (audit F5) The ceiling is one function of the machine's size, its floor and its role's largest reserve: a shared
/// machine keeps the larger of its present reserve and its away reserve; a dedicated one keeps its own; `max-job-mib` caps
/// both.
#[test]
fn the_ceiling_is_one_function() {
    assert_eq!(
        machine(31_744, 1536, Role::Shared, &shared_with(4096)),
        26_112
    );
    assert_eq!(
        machine(31_744, 1536, Role::Shared, &shared_with(512)),
        29_184,
        "the away reserve (1024) is the larger"
    );
    assert_eq!(
        machine(31_744, 2048, Role::Dedicated, &SizingSettings::default()),
        29_696
    );
    let capped = SizingSettings {
        max_job_mib: Some(12_288),
        ..shared_with(4096)
    };
    for role in [Role::Shared, Role::Dedicated] {
        assert_eq!(machine(31_744, 1536, role, &capped), 12_288, "{role:?}");
    }
}

/// [D] The mode never enters the ceiling: `machine` takes none, and the away reserve that grows with the user's working set
/// (3000 MiB) is a reserve, not a ceiling.
#[test]
fn the_mode_never_enters_the_ceiling() {
    let s = SizingSettings::default();
    let r = reserve(Role::Shared, Mode::Away, 3000, &s);
    assert_eq!(
        r.mib, 3000,
        "the user's working set is larger than the away reserve"
    );
    let ceiling = machine(31_744, 1536, Role::Shared, &s);
    // the largest reserve of the role, not the reserve of any mode, is taken off
    assert_eq!(
        ceiling,
        31_744 - 1536 - largest_reserve_mib(Role::Shared, &s)
    );
    assert_eq!(largest_reserve_mib(Role::Shared, &s), 4096);
}

/// [D] Each role and mode has its reserve: shared and present, the `reserve-*` keys; shared and away, the larger of the away
/// reserve and the user's need, no threads; dedicated, its own keys in both modes (the user can reserve on both roles).
#[test]
fn reserve_per_role_and_mode() {
    let s = SizingSettings {
        reserve_mib: Some(4096),
        reserve_threads: Some(4),
        ..SizingSettings::default()
    };
    assert_eq!(
        reserve(Role::Shared, Mode::Present, 0, &s),
        Reserve {
            mib: 4096,
            threads: 4
        }
    );
    assert_eq!(
        reserve(Role::Shared, Mode::Away, 0, &s),
        Reserve {
            mib: 1024,
            threads: 0
        }
    );
    assert_eq!(
        reserve(Role::Dedicated, Mode::Away, 0, &s),
        Reserve { mib: 0, threads: 0 },
        "a dedicated machine keeps nothing by default"
    );
    let own = SizingSettings {
        dedicated_reserve_mib: 2048,
        dedicated_reserve_threads: 2,
        ..s
    };
    for mode in [Mode::Present, Mode::Away] {
        assert_eq!(
            reserve(Role::Dedicated, mode, 0, &own),
            Reserve {
                mib: 2048,
                threads: 2
            },
            "{mode:?}"
        );
    }
    assert_eq!(largest_reserve_mib(Role::Dedicated, &own), 2048);
}
