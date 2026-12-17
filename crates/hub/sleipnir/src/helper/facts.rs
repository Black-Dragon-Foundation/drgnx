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

/// The first `model name` of `/proc/cpuinfo`.
pub fn cpu_model(cpuinfo: &str) -> Option<String> {
    cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, m)| m.trim().to_string())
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
            Fact::Gpu => gpus(b).map(|g| ("gpu", g)),
        };
        if let Some((k, v)) = got {
            out.insert(k.to_string(), v);
        }
    }
    out
}

/// Each `/sys/class/drm/card*/device/{vendor,device}`, sorted, as `vendor:device` joined by commas.
fn gpus(b: &saman::Blocking) -> Option<String> {
    let mut found = vec![];
    for e in eitri::fs::read_dir(b, "/sys/class/drm").ok()?.flatten() {
        let name = e.file_name();
        let name = name.to_str()?;
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = e.path().join("device");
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
}
