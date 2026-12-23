//! The hardware facts of a recording (`facts = [...]` in the stage's trace spec): what the host is, as text, so that a key
//! can say "the same read contents on the same kind of machine". Each fact is read from the kernel's files when the
//! recording ends; a fact that cannot be read is left out (a missing fact is never a made-up one).

use std::collections::BTreeMap;
use std::path::Path;

use forseti::recorded::Fact;

const CAP: u64 = 4 << 20;

fn read(b: &saman::Blocking, p: &str) -> Option<String> {
    eitri::read_string(b, Path::new(p), CAP).ok()
}

/// `MemTotal` of `/proc/meminfo` in whole GiB, rounded down.
pub fn mem_gib(meminfo: &str) -> Option<u64> {
    let kib: u64 = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kib / (1024 * 1024))
}

/// The count of CPUs in a list such as `0-15` or `0-3,8-11`.
pub fn online_cpus(list: &str) -> Option<u32> {
    let mut n = 0u32;
    for part in list.trim().split(',') {
        n += match part.split_once('-') {
            Some((a, b)) => b.parse::<u32>().ok()?.checked_sub(a.parse::<u32>().ok()?)? + 1,
            None => {
                part.parse::<u32>().ok()?;
                1
            }
        };
    }
    Some(n)
}

/// The first `model name` of `/proc/cpuinfo`; on arm64, which has none, the implementer, architecture, variant, part and
/// revision of the first core (the numbers that name the core's design).
pub fn cpu_model(cpuinfo: &str) -> Option<String> {
    let named = cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, m)| m.trim().to_string());
    if named.is_some() {
        return named;
    }
    let first = cpuinfo.split("\n\n").next()?;
    let field = |name: &str| {
        first.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == name).then(|| v.trim().to_string())
        })
    };
    let (implementer, part) = (field("CPU implementer")?, field("CPU part")?);
    let rest = ["CPU architecture", "CPU variant", "CPU revision"]
        .map(|n| format!("{n}={}", field(n).unwrap_or_default()))
        .join(" ");
    Some(format!("arm implementer={implementer} part={part} {rest}"))
}

/// The key under which the recorder's version travels with the facts.
pub const RECORDER_KEY: &str = "recorder";

/// The recorder's version: a hash of the sources that decide what a recording means (njosn's call table, filter, reader
/// and resolution, and the reducer, the tables and the recorder here). A fix of any of them is a new version, so every
/// manifest that the old one made is a miss: no one has to remember to bump a number (audit F4).
pub fn recorder_version() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for src in njosn::SOURCES.iter().copied().chain([
        include_str!("reduce.rs"),
        include_str!("tables.rs"),
        include_str!("recorder.rs"),
        include_str!("record.rs"),
        include_str!("facts.rs"),
    ]) {
        h.update((src.len() as u64).to_le_bytes());
        h.update(src.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Every fact of this host, and the recorder's version.
pub fn host(b: &saman::Blocking) -> BTreeMap<String, String> {
    let mut out = collect(b, &[Fact::Kernel, Fact::Cpu, Fact::Memory, Fact::Gpu]);
    out.insert(RECORDER_KEY.to_string(), recorder_version());
    out
}

/// The facts that WANT names, by their pack words (`kernel`, `cpu`, `memory`, `gpu`).
pub fn collect(b: &saman::Blocking, want: &[Fact]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for f in want {
        let got = match f {
            Fact::Kernel => {
                read(b, "/proc/sys/kernel/osrelease").map(|s| ("kernel", s.trim().to_string()))
            }
            Fact::Cpu => {
                let model = read(b, "/proc/cpuinfo").and_then(|t| cpu_model(&t));
                let n = read(b, "/sys/devices/system/cpu/online").and_then(|t| online_cpus(&t));
                match (model, n) {
                    (Some(m), Some(n)) => Some(("cpu", format!("{m} x{n}"))),
                    _ => None,
                }
            }
            Fact::Memory => read(b, "/proc/meminfo")
                .and_then(|t| mem_gib(&t))
                .map(|g| ("memory", format!("{g} GiB"))),
            Fact::Gpu => gpus(b, Path::new("/sys/class/drm")).map(|g| ("gpu", g)),
        };
        if let Some((k, v)) = got {
            out.insert(k.to_string(), v);
        }
    }
    out
}

/// Each `card*/device/{vendor,device}` of the class folder DRM (`/sys/class/drm`), sorted, as `vendor:device` joined by
/// commas. A machine with no such folder has no card: that is the fact, and it is the empty text. A card whose files do not
/// read is no fact.
fn gpus(b: &saman::Blocking, drm: &Path) -> Option<String> {
    let cards = match eitri::fs::read_dir(b, drm) {
        Ok(cards) => cards,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(String::new()),
        Err(_) => return None,
    };
    let mut found = vec![];
    for e in cards.flatten() {
        let name = e.file_name();
        let name = name.to_str()?;
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        // the card and its `device` are links in sysfs, and a file is read through no link
        let dev = eitri::fs::canonicalize(b, e.path().join("device")).ok()?;
        let vendor = read(b, dev.join("vendor").to_str()?)?;
        let device = read(b, dev.join("device").to_str()?)?;
        found.push(format!("{}:{}", vendor.trim(), device.trim()));
    }
    found.sort();
    Some(found.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_rounded_down_to_whole_gib() {
        assert_eq!(
            mem_gib("MemTotal:       16318464 kB\nMemFree: 1 kB\n"),
            Some(15)
        );
        assert_eq!(mem_gib("MemFree: 1 kB\n"), None);
    }

    #[test]
    fn the_online_list_counts_its_cpus() {
        assert_eq!(online_cpus("0-15\n"), Some(16));
        assert_eq!(online_cpus("0-3,8-11"), Some(8));
        assert_eq!(online_cpus("0"), Some(1));
        assert_eq!(online_cpus("x"), None);
    }

    #[test]
    fn the_cpu_model_is_the_first_model_name() {
        let t = "processor\t: 0\nmodel name\t: Some CPU @ 3.00GHz\nmodel name\t: other\n";
        assert_eq!(cpu_model(t).as_deref(), Some("Some CPU @ 3.00GHz"));
    }

    /// The cards are links in sysfs, as their `device` folders are: the fact reads through both. No class folder is no
    /// card; a card that does not read is no fact.
    #[test]
    fn the_gpu_fact_reads_a_card_behind_its_links() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            let drm = root.join("class/drm");
            assert_eq!(gpus(b, &drm).as_deref(), Some(""), "no card");
            let pci = root.join("devices/pci0/0000:01:00.0");
            let card = pci.join("drm/card1");
            for dir in [&drm, &card, &drm.join("card1-DP-1")] {
                eitri::fs::create_dir_all(b, dir).unwrap();
            }
            eitri::replace_file(b, &pci.join("vendor"), b"0x10de\n").unwrap();
            eitri::fs::symlink(b, &pci, card.join("device")).unwrap();
            eitri::fs::symlink(b, &card, drm.join("card1")).unwrap();
            assert_eq!(gpus(b, &drm), None, "a card with no device id");
            eitri::replace_file(b, &pci.join("device"), b"0x2204\n").unwrap();
            assert_eq!(gpus(b, &drm).as_deref(), Some("0x10de:0x2204"));
        })
        .unwrap();
    }

    /// F4: the host's facts carry the recorder's version, a hash of what decides what a recording means.
    #[test]
    fn the_hosts_facts_carry_the_recorder_version() {
        saman::entry(|b| {
            let facts = host(b);
            let v = facts.get(RECORDER_KEY).expect("the recorder's version");
            assert_eq!(v.len(), 64, "{v}");
            assert!(v.bytes().all(|c| c.is_ascii_hexdigit()));
            assert_eq!(*v, recorder_version());
        })
        .unwrap();
    }

    /// R6: an arm64 `/proc/cpuinfo` has no `model name`; the implementer, part and revision of the first core name the
    /// model, and two different cores are two different facts.
    #[test]
    fn an_arm64_cpuinfo_names_its_cpu_by_implementer_and_part() {
        let a = "processor\t: 0\nBogoMIPS\t: 50.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x3\nCPU part\t: 0xd0c\nCPU revision\t: 1\n\nprocessor\t: 1\nCPU implementer\t: 0x41\nCPU part\t: 0xd0c\n";
        let b = a.replace("0xd0c", "0xd40");
        let (ma, mb) = (cpu_model(a), cpu_model(&b));
        assert!(ma.is_some(), "no model for an arm64 cpuinfo");
        assert_ne!(ma, mb);
        assert_eq!(cpu_model("processor\t: 0\nBogoMIPS\t: 1\n"), None);
    }
}
