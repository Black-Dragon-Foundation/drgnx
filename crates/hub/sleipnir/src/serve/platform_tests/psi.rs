//! The disk policy's notice for a machine without PSI.

use super::*;

/// [D] (C22 7c, the user, 2026-12-12) A machine without PSI (`/proc/pressure/io` missing) reads no IO stall, so the guard's
/// wait for a quiet disk never waits. The policy says so in one notice (`disk.psi`) that names the file; a machine with PSI
/// has none.
#[test]
fn a_machine_without_psi_says_so_in_the_policys_notices() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).no_psi = true;
        let p = s.ctx().disk_policy(b);
        let n = p
            .notices
            .iter()
            .find(|n| n.key == "disk.psi")
            .unwrap_or_else(|| panic!("no notice for a missing PSI: {:?}", p.notices));
        assert!(
            n.text.contains("/proc/pressure/io") && n.text.contains("never waits"),
            "{}",
            n.text
        );
        assert_eq!(
            p.notices.iter().filter(|n| n.key == "disk.psi").count(),
            1,
            "said once"
        );
        saman::lock(&calls).no_psi = false;
        assert!(
            s.ctx()
                .disk_policy(b)
                .notices
                .iter()
                .all(|n| n.key != "disk.psi")
        );
    })
    .unwrap();
}
