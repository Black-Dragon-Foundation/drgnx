//! The reservation files: how two schedulers on one machine (jobq and a runner, two hubs) see each other's jobs.
//!
//! Each running job of each scheduler is one file in `$XDG_RUNTIME_DIR/forseti/reservations/`, a JSON
//! [`Reservation`] written by rename. An admission runs under `flock` on `forseti/admit.lock`
//! ([`Reservations::with_admit_lock`]): it reads the others, decides, and writes its own file before it lets go, so
//! two admissions in one second can't both fit. Counting is `forseti::reserve::count_others`; a file whose process is
//! gone ([`alive`]) or whose boot id differs counts for nothing.

pub use forseti::reserve::Reservation;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// The reservation directory of one machine (one user's runtime dir).
#[derive(Clone, Debug)]
pub struct Reservations {
    dir: PathBuf,
}

/// A scheduler or job name that can be part of a file name: letters, digits, `-` and `_`, not empty.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

impl Reservations {
    /// The files under RUNTIME_DIR (`$XDG_RUNTIME_DIR`): `forseti/admit.lock` and `forseti/reservations/`.
    pub fn at(runtime_dir: &Path) -> Reservations {
        Reservations {
            dir: runtime_dir.join("forseti"),
        }
    }

    fn files(&self) -> PathBuf {
        self.dir.join("reservations")
    }

    fn file(&self, scheduler: &str, job: &str) -> io::Result<PathBuf> {
        if !plain(scheduler) || !plain(job) {
            return Err(invalid(format!(
                "a reservation's scheduler and job are plain names: {scheduler:?} {job:?}"
            )));
        }
        Ok(self.files().join(format!("{scheduler}.{job}.json")))
    }

    fn ensure(&self) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.files())
    }

    /// Runs F holding the machine's admission lock (blocking until it is free). F reads the others, decides and puts
    /// its own reservation; nobody else admits meanwhile.
    pub fn with_admit_lock<T>(&self, b: &saman::Blocking, f: impl FnOnce() -> T) -> io::Result<T> {
        self.ensure()?;
        let lock = eitri::open_lock(b, std::path::Path::new(&self.dir.join("admit.lock")), 0o600)?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)?;
        let out = f();
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::Unlock)?;
        Ok(out)
    }

    /// Writes R (replacing that scheduler's file for that job), by rename: a reader sees the old file or the new one.
    pub fn put(&self, b: &saman::Blocking, r: &Reservation) -> io::Result<()> {
        self.ensure()?;
        let path = self.file(&r.scheduler, &r.job)?;
        let body = serde_json::to_vec(r).map_err(io::Error::other)?;
        eitri::replace_file(b, std::path::Path::new(&path), AsRef::<[u8]>::as_ref(&body))
            .map_err(io::Error::from)
    }

    /// SCHEDULER's reservation for JOB.
    pub fn read(&self, b: &saman::Blocking, scheduler: &str, job: &str) -> io::Result<Reservation> {
        serde_json::from_slice(&eitri::fs::read(b, self.file(scheduler, job)?)?)
            .map_err(io::Error::other)
    }

    /// Removes SCHEDULER's reservation for JOB; one that is not there is no error.
    pub fn remove(&self, b: &saman::Blocking, scheduler: &str, job: &str) -> io::Result<()> {
        match eitri::fs::remove_file(b, self.file(scheduler, job)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Every reservation not written by OWN. A file that does not parse is skipped; liveness and the boot id are the
    /// counting rule's to judge.
    pub fn read_others(&self, b2: &saman::Blocking, own: &str) -> Vec<Reservation> {
        self.read_where(b2, |r| r.scheduler != own)
    }

    /// Every reservation written by OWN.
    pub fn read_own(&self, b2: &saman::Blocking, own: &str) -> Vec<Reservation> {
        self.read_where(b2, |r| r.scheduler == own)
    }

    fn read_where(
        &self,
        b2: &saman::Blocking,
        keep: impl Fn(&Reservation) -> bool,
    ) -> Vec<Reservation> {
        let Ok(dir) = eitri::fs::read_dir(b2, self.files()) else {
            return vec![];
        };
        let mut out: Vec<Reservation> = dir
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .filter_map(|e| {
                serde_json::from_slice::<Reservation>(&eitri::fs::read(b2, e.path()).ok()?).ok()
            })
            .filter(|r| keep(r))
            .collect();
        out.sort_by(|a, b| (&a.scheduler, &a.job).cmp(&(&b.scheduler, &b.job)));
        out
    }
}

/// Whether process PID is still the one that started at START_TIME ([`start_time`]): a reused pid is not alive.
pub fn alive(b: &saman::Blocking, pid: u32, start_time: u64) -> bool {
    self::start_time(b, pid).is_ok_and(|t| t == start_time)
}

/// [`alive`] under the proc root PROC.
pub fn alive_in(b: &saman::Blocking, proc_root: &Path, pid: u32, start_time: u64) -> bool {
    start_time_in(b, proc_root, pid).is_ok_and(|t| t == start_time)
}

/// The start time of process PID, as [`alive`] compares it: `/proc/<pid>/stat` field 22 (clock ticks since boot).
#[cfg(target_os = "linux")]
pub fn start_time(b: &saman::Blocking, pid: u32) -> io::Result<u64> {
    start_time_in(b, Path::new("/proc"), pid)
}

/// The start time of process PID, as [`alive`] compares it: `proc_pidinfo`'s start, in microseconds since the epoch.
#[cfg(target_os = "macos")]
pub fn start_time(pid: u32) -> io::Result<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a buffer of SIZE bytes for one proc_bsdinfo
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n != size {
        return Err(io::Error::last_os_error());
    }
    Ok(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

fn start_time_in(b: &saman::Blocking, proc_root: &Path, pid: u32) -> io::Result<u64> {
    let stat = eitri::read_string(
        b,
        std::path::Path::new(&proc_root.join(pid.to_string()).join("stat")),
        eitri::SMALL_FILE,
    )?;
    parse_start_time(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "an unreadable /proc stat"))
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) is in parentheses and may hold spaces and
/// parentheses itself, so the fields are counted after the last `)`.
pub fn parse_start_time(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // after the name: field 3 (state) is the first, so field 22 is the 20th
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(scheduler: &str, job: &str, pid: u32, start_time: u64) -> Reservation {
        Reservation {
            scheduler: scheduler.into(),
            pid,
            boot_id: "b1".into(),
            start_time,
            job: job.into(),
            reserve_mib: 2048,
            current_mib: 512,
            expires: 1_000_300,
        }
    }

    /// [D] A reservation written by one scheduler reads back whole for another, and never for itself; removing it
    /// leaves nothing; names that would leave the directory are refused.
    #[test]
    fn a_reservation_round_trips() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let rs = Reservations::at(d.path());
            let r = res("jobq", "a3f", 4242, 777);
            rs.put(b, &r).unwrap();
            assert_eq!(rs.read_others(b, "drgnx-hub"), vec![r.clone()]);
            assert!(rs.read_others(b, "jobq").is_empty());
            // a second put replaces it
            let r2 = Reservation {
                current_mib: 1024,
                ..r.clone()
            };
            rs.put(b, &r2).unwrap();
            assert_eq!(rs.read_others(b, "drgnx-hub"), vec![r2]);
            // under the lock, too; and junk next to it is skipped
            eitri::replace_file(b, std::path::Path::new(&rs.files().join("junk.json")), b"{")
                .unwrap();
            let seen = rs
                .with_admit_lock(b, || rs.read_others(b, "drgnx-hub").len())
                .unwrap();
            assert_eq!(seen, 1);
            rs.remove(b, "jobq", "a3f").unwrap();
            rs.remove(b, "jobq", "a3f").unwrap();
            assert!(rs.read_others(b, "drgnx-hub").is_empty());
            for (s, j) in [("../x", "a"), ("jobq", "a/b"), ("", "a"), ("jobq", "a.b")] {
                assert!(rs.put(b, &res(s, j, 1, 1)).is_err(), "{s:?} {j:?}");
            }
            assert_eq!(
                eitri::fs::metadata(b, rs.files())
                    .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777)
                    .unwrap(),
                0o700
            );
        })
        .unwrap();
    }

    /// [D] `/proc/<pid>/stat` with a command name holding spaces and parentheses.
    #[test]
    fn the_start_time_is_field_22() {
        saman::entry(|b| {
        let stat = "4242 (a (b) c) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 0\n";
        assert_eq!(parse_start_time(stat), Some(987654));
        assert_eq!(parse_start_time("garbage"), None);
        // this process, read twice, is alive; with another start time it is not
        let me = std::process::id();
        let t = start_time(b, me).unwrap();
        assert!(alive(b, me, t));
        assert!(!alive(b, me, t + 1));
    }).unwrap();
    }

    /// [D] The facts name another scheduler only while its reservation is live: this boot, its process alive.
    #[cfg(target_os = "linux")]
    #[test]
    fn facts_report_another_scheduler() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let proc_root = d.path().join("proc");
            eitri::fs::create_dir_all(b, proc_root.join("sys/kernel/random")).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&proc_root.join("sys/kernel/random/boot_id")),
                "b1\n".as_bytes(),
            )
            .unwrap();
            let stat = |pid: u32, start: u64| {
                let p = proc_root.join(pid.to_string());
                eitri::fs::create_dir_all(b, &p).unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&p.join("stat")),
                    format!("{pid} (jobq) S {} {start} 0\n", "0 ".repeat(18)).as_bytes(),
                )
                .unwrap();
            };
            stat(100, 5000);
            stat(200, 6000);
            let probe = super::super::probe::Probe {
                name: "m".into(),
                proc_root: proc_root.clone(),
                sys_root: d.path().join("sys"),
                manager: d.path().join("mgr"),
                runtime_dir: d.path().join("run"),
                folder: d.path().to_path_buf(),
                slice_root: "t".into(),
                scheduler: "drgnx-hub".into(),
                profile: forseti::Profile::Dedicated,
            };
            let rs = probe.reservations();
            assert!(probe.others_present(b).is_empty());
            rs.put(b, &res("jobq", "a1", 100, 5000)).unwrap();
            rs.put(b, &res("jobq", "a2", 200, 6000)).unwrap();
            rs.put(b, &res("drgnx-hub", "x1", 100, 5000)).unwrap(); // our own
            assert_eq!(probe.others_present(b), ["jobq"]);
            // its process gone (another start time at that pid), another boot: nobody else is here
            rs.put(b, &res("jobq", "a1", 100, 4999)).unwrap();
            rs.put(
                b,
                &Reservation {
                    boot_id: "b0".into(),
                    ..res("jobq", "a2", 200, 6000)
                },
            )
            .unwrap();
            rs.put(b, &res("other-hub", "q", 300, 1)).unwrap();
            assert!(
                probe.others_present(b).is_empty(),
                "{:?}",
                probe.others_present(b)
            );
        })
        .unwrap();
    }
}
