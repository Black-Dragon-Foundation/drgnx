//! Whether the machine runs on battery (the battery gate, proposed O-2: tier 2 waits for AC, a query uses the CPU
//! path, and the device is never measured on battery).
//!
//! Linux and Android read `<root>/class/power_supply/*/{type,online}` (`root` is `/sys`): on battery means a mains
//! supply exists and none is online. A machine with no mains supply (a desktop, a container) counts as on AC. macOS
//! reads `pmset -g ps`.

use std::path::Path;

/// The sysfs root the hub reads.
pub const SYS: &str = "/sys";

/// The root the hub reads for the battery, the load and the disk floor: [`SYS`], and with `test-hooks` the stand-in
/// `DRGNX_TEST_POWER_ROOT` names, so a test hub never depends on the build machine (its disk filling past the floor
/// paused tier 2 in five tests, 2026-11-24).
pub fn root() -> std::path::PathBuf {
    #[cfg(feature = "test-hooks")]
    if let Some(r) = std::env::var_os("DRGNX_TEST_POWER_ROOT") {
        return std::path::PathBuf::from(r);
    }
    std::path::PathBuf::from(SYS)
}

/// On battery, by this platform's rule. ROOT is the sysfs root. On macOS only [`SYS`] means the machine (`pmset`):
/// any other ROOT is a test's stand-in sysfs (`--test-power-root`), read by the sysfs rule there too, so the battery
/// rows hold on a Mac as on Linux. Both rules read files or run `pmset`, so the caller shows the token.
pub fn on_battery(b: &saman::Blocking, root: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        if root != Path::new(SYS) {
            return sysfs_on_battery(b, root);
        }
        crate::proc::Command::new("pmset")
            .args(["-g", "ps"])
            .output(b)
            .is_ok_and(|o| pmset_on_battery(&String::from_utf8_lossy(&o.stdout)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        // the sysfs rule reads files: the token is shown for it, though its reads take none yet
        _ = b;
        sysfs_on_battery(b, root)
    }
}

/// The sysfs rule: a `Mains` supply exists and none of them is online.
pub fn sysfs_on_battery(b: &saman::Blocking, root: &Path) -> bool {
    let Ok(entries) = eitri::fs::read_dir(b, root.join("class/power_supply")) else {
        return false;
    };
    // `class/power_supply/NAME` is a link into the device tree
    let read = |p: &Path| eitri::fs::read_sys_to_string(b, root, p).unwrap_or_default();
    let (mut mains, mut online) = (false, false);
    for e in entries.flatten() {
        let dir = e.path();
        if read(&dir.join("type")).trim() == "Mains" {
            mains = true;
            online |= read(&dir.join("online")).trim() == "1";
        }
    }
    mains && !online
}

/// `pmset -g ps`'s first line names the source: `Now drawing from 'Battery Power'` or `'AC Power'`.
pub fn pmset_on_battery(text: &str) -> bool {
    text.lines()
        .next()
        .is_some_and(|l| l.contains("'Battery Power'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(b: &saman::Blocking, root: &Path, name: &str, ty: &str, online: Option<&str>) {
        let d = root.join("class/power_supply").join(name);
        eitri::fs::create_dir_all(b, &d).unwrap();
        eitri::fs::write(b, d.join("type"), format!("{ty}\n")).unwrap();
        if let Some(o) = online {
            eitri::fs::write(b, d.join("online"), format!("{o}\n")).unwrap();
        }
    }

    /// Pattern D.
    #[test]
    fn reads_mains_online() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            supply(b, root.path(), "BAT0", "Battery", None);
            supply(b, root.path(), "AC", "Mains", Some("0"));
            assert!(sysfs_on_battery(b, root.path()));
            supply(b, root.path(), "AC", "Mains", Some("1"));
            assert!(!sysfs_on_battery(b, root.path()));
            // two mains supplies: one online is enough
            supply(b, root.path(), "AC", "Mains", Some("0"));
            supply(b, root.path(), "ADP1", "Mains", Some("1"));
            assert!(!sysfs_on_battery(b, root.path()));
        })
        .unwrap();
    }

    /// Pattern D. The kernel's `class/power_supply/NAME` entries are links into the device tree.
    #[test]
    fn supplies_are_read_through_the_kernels_links() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let real = root.path().join("devices/ACPI:00/AC");
            eitri::fs::create_dir_all(b, &real).unwrap();
            eitri::fs::write(b, real.join("type"), "Mains\n").unwrap();
            eitri::fs::write(b, real.join("online"), "0\n").unwrap();
            eitri::fs::create_dir_all(b, root.path().join("class/power_supply")).unwrap();
            eitri::fs::symlink(b, &real, root.path().join("class/power_supply/AC")).unwrap();
            assert!(sysfs_on_battery(b, root.path()));
        })
        .unwrap();
    }

    /// Pattern D.
    #[test]
    fn no_mains_supply_counts_as_ac() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            assert!(!sysfs_on_battery(b, root.path()), "no power_supply at all");
            supply(b, root.path(), "BAT0", "Battery", None);
            supply(b, root.path(), "hidpp_battery_0", "Battery", None);
            assert!(!sysfs_on_battery(b, root.path()), "batteries but no mains");
            assert!(!sysfs_on_battery(b, Path::new("/nonexistent")));
        })
        .unwrap();
    }

    /// Pattern D.
    #[test]
    fn pmset_output_parsed() {
        let battery = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t84%; discharging; 5:12 remaining present: true\n";
        let ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=4653155)\t100%; charged; 0:00 remaining present: true\n";
        assert!(pmset_on_battery(battery));
        assert!(!pmset_on_battery(ac));
        assert!(!pmset_on_battery(""));
        assert!(!pmset_on_battery("Now drawing from 'UPS Power'\n"));
    }
}
