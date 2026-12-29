//! The one reader of the kernel's pressure stall information (PSI) in the runner (docs/develop/standards/control-loops.md
//! "One signal source"): the only module that names a pressure file (`/proc/pressure/*`, a cgroup's `*.pressure`) and
//! the only parser of their format. The scanner's rule `one-signal-reader` holds it so (`[[signal]] psi` in
//! standards.toml).
//!
//! Two kinds of caller use it, and only one of them decides:
//! - **the look** (`Probe::pressure_read`, through `serve`'s one look in `control_link`): the counters that feed the
//!   controller, the merge scheduler and the disk pass's pace. Every decision on pressure comes from this one look.
//! - **a view** (the telemetry sampler, `serve/telemetry.rs`): names the files here to show their averages on the wire.
//!   A view never feeds a loop: no `[[control_loop]]` step or owner names the telemetry module (the same rule).

use std::io;
use std::path::{Path, PathBuf};

/// The system's pressure files, under the proc root: `pressure/WHAT`.
pub const SYSTEM_DIR: &str = "pressure";
/// The system's files, relative to the proc root (the telemetry sampler holds them open).
pub const SYSTEM_CPU: &str = "pressure/cpu";
pub const SYSTEM_MEMORY: &str = "pressure/memory";
pub const SYSTEM_IO: &str = "pressure/io";
/// A cgroup's files, in its directory.
pub const CGROUP_CPU: &str = "cpu.pressure";
pub const CGROUP_MEMORY: &str = "memory.pressure";
pub const CGROUP_IO: &str = "io.pressure";

/// What a pressure file measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cpu,
    Memory,
    Io,
}

impl Kind {
    /// The system file's name under [`SYSTEM_DIR`].
    pub fn system_name(self) -> &'static str {
        match self {
            Kind::Cpu => "cpu",
            Kind::Memory => "memory",
            Kind::Io => "io",
        }
    }

    /// The file's name in a cgroup's directory.
    pub fn cgroup_name(self) -> &'static str {
        match self {
            Kind::Cpu => CGROUP_CPU,
            Kind::Memory => CGROUP_MEMORY,
            Kind::Io => CGROUP_IO,
        }
    }
}

/// The system's file of KIND under PROC_ROOT (`/proc` on a real host).
pub fn system(proc_root: &Path, kind: Kind) -> PathBuf {
    proc_root.join(SYSTEM_DIR).join(kind.system_name())
}

/// The file of KIND in the cgroup directory DIR.
pub fn cgroup(dir: &Path, kind: Kind) -> PathBuf {
    dir.join(kind.cgroup_name())
}

/// `true` when PROC_ROOT has no IO pressure file: the kernel gives no PSI, or not for IO.
pub fn io_missing(b: &saman::Blocking, proc_root: &Path) -> bool {
    !eitri::fs::present(b, system(proc_root, Kind::Io))
}

/// One line of a pressure file.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PsiLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    /// Microseconds stalled, in all.
    pub total: u64,
}

/// A pressure file (`/proc/pressure/*`, a cgroup's `*.pressure`): `some`, and `full` where the kernel has it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pressure {
    pub some: PsiLine,
    pub full: Option<PsiLine>,
}

/// The pressure file at PATH, read and parsed.
pub fn read(b: &saman::Blocking, path: &Path) -> io::Result<Pressure> {
    parse(&eitri::read_string(b, path, eitri::SMALL_FILE)?)
}

/// The stalled microseconds of the file at PATH: `full`'s total when FULL (0 where the file has no `full`), else
/// `some`'s. 0 when the file cannot be read: a missing cgroup stalls nothing.
pub fn total(b: &saman::Blocking, path: &Path, full: bool) -> u64 {
    read(b, path).map_or(0, |p| {
        if full {
            p.full.map_or(0, |f| f.total)
        } else {
            p.some.total
        }
    })
}

/// Reads the kernel's format: `some avg10=0.00 avg60=0.00 avg300=0.00 total=0`, then `full …`.
pub fn parse(text: &str) -> io::Result<Pressure> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("not a pressure file: {text:?}"),
        )
    };
    let line = |l: &str| -> Option<PsiLine> {
        let mut p = PsiLine::default();
        for kv in l.split_whitespace().skip(1) {
            let (k, v) = kv.split_once('=')?;
            match k {
                "avg10" => p.avg10 = v.parse().ok()?,
                "avg60" => p.avg60 = v.parse().ok()?,
                "avg300" => p.avg300 = v.parse().ok()?,
                "total" => p.total = v.parse().ok()?,
                _ => {}
            }
        }
        Some(p)
    };
    let mut out = Pressure::default();
    let mut some = false;
    for l in text.lines() {
        if l.starts_with("some ") {
            out.some = line(l).ok_or_else(bad)?;
            some = true;
        } else if l.starts_with("full ") {
            out.full = Some(line(l).ok_or_else(bad)?);
        }
    }
    if some { Ok(out) } else { Err(bad()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the paths the one reader gives are the kernel's
    #[test]
    fn the_files_are_the_kernels_names() {
        assert_eq!(
            system(Path::new("/proc"), Kind::Io),
            Path::new("/proc/pressure/io")
        );
        assert_eq!(
            cgroup(Path::new("/c/w.slice"), Kind::Memory),
            Path::new("/c/w.slice/memory.pressure")
        );
        for k in [Kind::Cpu, Kind::Memory, Kind::Io] {
            assert_eq!(
                format!("{SYSTEM_DIR}/{}", k.system_name()),
                match k {
                    Kind::Cpu => SYSTEM_CPU,
                    Kind::Memory => SYSTEM_MEMORY,
                    Kind::Io => SYSTEM_IO,
                }
            );
        }
    }

    // [D] a temp folder: a missing file stalls nothing; FULL picks the full line
    #[test]
    fn a_total_of_a_missing_file_is_zero_and_full_picks_the_full_line() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let f = cgroup(t.path(), Kind::Io);
            assert_eq!(total(b, &f, true), 0);
            eitri::fs::write(
                b,
                &f,
                "some avg10=1.00 avg60=0.00 avg300=0.00 total=7\nfull avg10=0.50 avg60=0.00 avg300=0.00 total=3\n",
            )
            .unwrap();
            assert_eq!(total(b, &f, true), 3);
            assert_eq!(total(b, &f, false), 7);
            assert!(io_missing(b, t.path()));
        })
        .unwrap();
    }
}
