//! Memory peaks per process (Task 32; replaces a script that polled rustc's `VmHWM` and knew only rustc): a job's
//! processes are sampled from its cgroup every [`EVERY`], each one's `VmHWM` read at every sample, and what a process
//! last read stands for its exit. A process is named by its command (`comm`) and its unit: what the preset's
//! `unit-from-argv` pattern captures from its argv, else its first path argument. Nothing here names a tool.
//!
//! [`Sampler`] is pure (it takes what a scan read); [`scan`] reads `/proc`.

use std::collections::BTreeMap;
use std::time::Duration;

/// How often a job's processes are sampled.
pub const EVERY: Duration = Duration::from_millis(50);
/// The most records a result keeps: the biggest.
pub const KEEP: usize = 20;

/// One process as a scan read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub comm: String,
    pub argv: Vec<String>,
    /// `VmHWM`, KiB: the process's peak resident size so far.
    pub hwm_kib: u64,
}

pub use crate::jobs::result::Peak;

/// The unit of a process with ARGV: the captures of PATTERN joined with `:` (an optional group that did not match is
/// left out); without a pattern, or when it does not match, the first argument that is a path (it has a `/`, and is
/// not an option); empty when there is none.
pub fn unit_of(argv: &[String], pattern: Option<&regex::Regex>) -> String {
    if let Some(re) = pattern
        && let Some(c) = re.captures(&argv.join(" "))
    {
        let parts: Vec<&str> = c
            .iter()
            .skip(1)
            .flatten()
            .map(|m| m.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts.join(":");
        }
    }
    argv.iter()
        .skip(1)
        .find(|a| !a.starts_with('-') && a.contains('/'))
        .cloned()
        .unwrap_or_default()
}

/// What a job's samples add up to.
#[derive(Debug)]
pub struct Sampler {
    pattern: Option<regex::Regex>,
    /// The processes seen at the last sample, with the biggest reading of each.
    live: BTreeMap<u32, Proc>,
    /// The finished ones' peaks by `(comm, unit)`, KiB.
    done: BTreeMap<(String, String), u64>,
}

impl Sampler {
    /// A sampler with the preset's `unit-from-argv` PATTERN (none: the plain rule); the pattern's error when it does
    /// not compile.
    pub fn new(pattern: Option<&str>) -> Result<Sampler, regex::Error> {
        Ok(Sampler {
            pattern: pattern.map(regex::Regex::new).transpose()?,
            live: BTreeMap::new(),
            done: BTreeMap::new(),
        })
    }

    /// One sample: NOW is every process in the job's cgroup at this moment. A process in the last sample and not in
    /// this one has exited; its last reading is its peak (the exit-time read).
    pub fn sample(&mut self, now: Vec<Proc>) {
        let gone: Vec<u32> = self
            .live
            .keys()
            .filter(|p| !now.iter().any(|n| n.pid == **p))
            .copied()
            .collect();
        for pid in gone {
            if let Some(p) = self.live.remove(&pid) {
                self.keep(&p);
            }
        }
        for mut p in now {
            if let Some(before) = self.live.get(&p.pid) {
                p.hwm_kib = p.hwm_kib.max(before.hwm_kib);
            }
            self.live.insert(p.pid, p);
        }
    }

    fn keep(&mut self, p: &Proc) {
        let key = (p.comm.clone(), unit_of(&p.argv, self.pattern.as_ref()));
        let peak = self.done.entry(key).or_insert(0);
        *peak = (*peak).max(p.hwm_kib);
    }

    /// The peaks once the job is over, the biggest first, at most [`KEEP`]; what still lives counts as exited.
    pub fn finish(mut self) -> Vec<Peak> {
        for p in std::mem::take(&mut self.live).into_values() {
            self.keep(&p);
        }
        let mut v: Vec<Peak> = self
            .done
            .into_iter()
            .map(|((comm, unit), kib)| Peak {
                comm,
                unit,
                peak_mib: kib.div_ceil(1024),
            })
            .collect();
        v.sort_by(|a, b| {
            b.peak_mib
                .cmp(&a.peak_mib)
                .then_with(|| (&a.comm, &a.unit).cmp(&(&b.comm, &b.unit)))
        });
        v.truncate(KEEP);
        v
    }
}

/// The processes of the cgroup at SLICE (its own `cgroup.procs` and every folder below), read from `/proc`. A process
/// that exits while it is read is left out.
#[cfg(target_os = "linux")]
pub fn scan(b2: &saman::Blocking, slice: &std::path::Path) -> Vec<Proc> {
    fn pids(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<u32>) {
        if let Ok(t) = eitri::read_string(
            b,
            std::path::Path::new(&dir.join("cgroup.procs")),
            eitri::SMALL_FILE,
        ) {
            out.extend(t.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
        }
        if let Ok(rd) = eitri::fs::read_dir(b, dir) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    pids(b, &e.path(), out);
                }
            }
        }
    }
    let mut all = vec![];
    pids(b2, slice, &mut all);
    all.into_iter()
        .filter_map(|pid| read_proc(b2, pid))
        .collect()
}

/// A running sample of one job's cgroup, on its own thread.
#[cfg(target_os = "linux")]
pub struct Watch {
    stop: saman::Cancel,
    thread: std::thread::JoinHandle<Vec<Peak>>,
}

/// Starts sampling the cgroup at SLICE every [`EVERY`]; PATTERN is the preset's `unit-from-argv` (one that does not
/// compile is reported and the plain rule used). None when no thread starts: the job runs without peaks.
#[cfg(target_os = "linux")]
pub fn watch(slice: std::path::PathBuf, pattern: Option<&str>) -> Option<Watch> {
    let mut sampler = match Sampler::new(pattern) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "the unit-from-argv pattern does not compile; peaks use the plain rule");
            Sampler::new(None).ok()?
        }
    };
    let stop = saman::Cancel::new();
    let flag = stop.clone();
    match saman::spawn_thread("sleipnir-peaks", move |b| {
        while !flag.is_cancelled() {
            sampler.sample(scan(b, &slice));
            stund::sleep_blocking(EVERY);
        }
        sampler.finish()
    }) {
        Ok(thread) => Some(Watch { stop, thread }),
        Err(e) => {
            tracing::warn!(error = %e, "the peaks sampler did not start");
            None
        }
    }
}

#[cfg(target_os = "linux")]
impl Watch {
    /// Stops the sampling: the peaks it saw.
    pub fn end(self, b: &saman::Blocking) -> Vec<Peak> {
        self.stop.cancel();
        saman::join(b, self.thread).unwrap_or_default()
    }
}

/// Process PID as `/proc` has it now.
#[cfg(target_os = "linux")]
pub fn read_proc(b2: &saman::Blocking, pid: u32) -> Option<Proc> {
    let status = eitri::read_string(
        b2,
        std::path::Path::new(&format!("/proc/{pid}/status")),
        eitri::SMALL_FILE,
    )
    .ok()?;
    let hwm_kib = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())?;
    let comm = eitri::read_string(
        b2,
        std::path::Path::new(&format!("/proc/{pid}/comm")),
        eitri::SMALL_FILE,
    )
    .ok()?
    .trim()
    .to_string();
    let argv = eitri::fs::read(b2, format!("/proc/{pid}/cmdline"))
        .ok()?
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    Some(Proc {
        pid,
        comm,
        argv,
        hwm_kib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, comm: &str, argv: &[&str], hwm_kib: u64) -> Proc {
        Proc {
            pid,
            comm: comm.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            hwm_kib,
        }
    }

    /// [D] A process is named by its command and a unit: the preset's pattern captures, else the first path argument;
    /// the same unit under two commands is two records.
    #[test]
    fn the_top_processes_are_named_by_unit() {
        let re = regex::Regex::new(r"--crate-name (\S+)(?:.* --crate-type (\S+))?").unwrap();
        let rustc: Vec<String> =
            "rustc --crate-name hrafn --edition=2024 src/lib.rs --crate-type lib"
                .split(' ')
                .map(String::from)
                .collect();
        assert_eq!(unit_of(&rustc, Some(&re)), "hrafn:lib");
        assert_eq!(unit_of(&rustc, None), "src/lib.rs");
        let cc: Vec<String> = ["cc1plus", "-O2", "/src/a/b.cpp", "-o", "b.o"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            unit_of(&cc, Some(&re)),
            "/src/a/b.cpp",
            "no match: the plain rule"
        );
        assert_eq!(unit_of(&["sleep".to_string(), "5".into()], None), "");

        let mut s = Sampler::new(Some(r"--crate-name (\S+)")).unwrap();
        s.sample(vec![
            p(1, "rustc", &["rustc", "--crate-name", "big"], 300 * 1024),
            p(2, "rustc", &["rustc", "--crate-name", "small"], 50 * 1024),
            p(3, "ld", &["ld", "/out/x"], 10 * 1024),
        ]);
        let peaks = s.finish();
        let got: Vec<(&str, &str, u64)> = peaks
            .iter()
            .map(|k| (k.comm.as_str(), k.unit.as_str(), k.peak_mib))
            .collect();
        assert_eq!(
            got,
            [
                ("rustc", "big", 300),
                ("rustc", "small", 50),
                ("ld", "/out/x", 10)
            ]
        );
    }

    /// [D] A process that is gone by the next sample keeps its last reading as its peak (the exit-time read); the
    /// biggest reading of a pid across samples counts, and the biggest of a kind's processes.
    #[test]
    fn a_short_lived_process_peak_is_read_at_exit() {
        let mut s = Sampler::new(None).unwrap();
        s.sample(vec![p(7, "cc1", &["cc1", "/src/x.c"], 400 * 1024)]);
        s.sample(vec![p(8, "sh", &["sh"], 1024)]);
        s.sample(vec![p(8, "sh", &["sh"], 2048)]);
        // pid 9 is the same kind as 7, smaller
        s.sample(vec![p(9, "cc1", &["cc1", "/src/x.c"], 100 * 1024)]);
        let peaks = s.finish();
        assert_eq!(
            peaks[0],
            Peak {
                comm: "cc1".into(),
                unit: "/src/x.c".into(),
                peak_mib: 400
            }
        );
        assert_eq!(peaks[1].peak_mib, 2);
    }

    /// [D] The records are the biggest [`KEEP`], biggest first.
    #[test]
    fn only_the_biggest_are_kept() {
        let mut s = Sampler::new(None).unwrap();
        s.sample(
            (0..30)
                .map(|i| p(i, "w", &["w", &format!("/u/{i}")], u64::from(i) * 1024))
                .collect(),
        );
        let v = s.finish();
        assert_eq!(v.len(), KEEP);
        assert_eq!(v[0].peak_mib, 29);
        assert!(v.windows(2).all(|w| w[0].peak_mib >= w[1].peak_mib));
    }

    /// [D] `/proc` as the scan reads it: this process, with 64 MiB touched, shows its command, its argv and a peak of
    /// at least that.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_proc_read_gives_the_command_argv_and_resident_peak() {
        saman::entry(|b| {
            let held = vec![1u8; 64 << 20];
            let me = read_proc(b, std::process::id()).expect("own /proc entry");
            assert!(held.iter().all(|b| *b == 1));
            assert!(!me.comm.is_empty() && !me.argv.is_empty(), "{me:?}");
            assert!(me.hwm_kib >= 64 * 1024, "{me:?}");
        })
        .unwrap();
    }
}
