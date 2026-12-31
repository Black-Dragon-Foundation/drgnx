//! Seatbelt (Task 9; docs/develop/gleipnir.md, "macOS: Seatbelt"): the profile from [`crate::sbpl::profile`], run as
//! `/usr/bin/sandbox-exec -f FILE CMD…` or `-p TEXT CMD…` from a root-owned `sandbox-exec`.
//!
//! The profile is never written where the program can write, and never into its `tmp` (review S8). With a `run` (a
//! session dir: the sandbox reads it and cannot write it) it goes to a new `<run.source>/profile-RANDOM.sb` for each
//! run, so two runs started at once in one session never read each other's (gate review S7); without one (the check,
//! short steps) it travels in argv (`-p`, CI3-SB-1). There is no status fd on macOS: Task 13 reports the layers as
//! `seatbelt: true` once `sandbox-exec` is spawned, and a profile `sandbox-exec` refuses ends the run with its error
//! before the command starts.

use crate::sbpl::{self, MacContext};
use crate::spec::{Mode, Spec, ValidSpec};
use crate::validate::{Refusal, Rule};
use eitri::TrustedProgram;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// The only `sandbox-exec` gleipnir runs: never one found through `PATH`.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The start of a profile's name in the session dir: `profile-` and 16 random hex digits, then `.sb`.
pub const PROFILE_PREFIX: &str = "profile-";

/// The largest profile passed with `-p`. argv and the environment share `ARG_MAX` (1 MiB on macOS); a larger profile
/// is refused here with a reason instead of failing the exec with `E2BIG`.
pub const MAX_INLINE: usize = 256 * 1024;

/// Whether a profile of `len` bytes may travel in argv (exactly [`MAX_INLINE`] still does).
fn inline_fits(len: usize) -> bool {
    len <= MAX_INLINE
}

/// What to spawn: `program` with `args`, exactly `env`, in `cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
    /// Where the profile was written (with a `run`), or `None` when it travels in `args` (`-p`).
    pub profile_file: Option<PathBuf>,
}

/// `/usr/bin/sandbox-exec`, when only root can change it (`eitri::trusted_program`).
pub fn find(b: &saman::Blocking) -> Result<TrustedProgram, Refusal> {
    eitri::trusted_program(b, &[Path::new(SANDBOX_EXEC)]).map_err(|e| Refusal {
        rule: Rule::Missing,
        path: Some(PathBuf::from(SANDBOX_EXEC)),
        message: format!("seatbelt: {e}"),
    })
}

/// The invocation of `command` under `spec`'s profile, through `sandbox_exec` (from [`find`]). With a `run`, the
/// profile is written to a file of its own, `<run.source>/profile-RANDOM.sb` (0600, `O_EXCL`, no link followed, never
/// replacing a file: another run's profile stays its own); without one it is passed with `-p`. The files go with the
/// session dir. Refused: an empty command or one whose program starts with `-` (`sandbox-exec` would read it as an
/// option), a session dir under a writable root or `tmp`, a profile `sbpl::profile` refuses, and a `-p` profile over
/// [`MAX_INLINE`].
pub fn prepare(
    b: &saman::Blocking,
    spec: &ValidSpec,
    mac: &MacContext,
    sandbox_exec: &TrustedProgram,
    command: &[String],
) -> Result<Run, Refusal> {
    match command.first() {
        None => return Err(malformed("seatbelt: no command".into(), None)),
        Some(p) if p.is_empty() || p.starts_with('-') => {
            let msg =
                format!("seatbelt: the program {p:?} would be read as an option of sandbox-exec");
            return Err(malformed(msg, None));
        }
        Some(_) => {}
    }
    let s = spec.spec();
    let text = sbpl::profile(spec, mac)?;
    let (mode, profile, file) = match &s.run {
        Some(run) => {
            let dir = run.source.as_path();
            if let Some(root) = writable_roots(s).find(|r| within(dir, r)) {
                let msg = format!(
                    "seatbelt: the profile would lie in {}, under {}, which the sandbox can write",
                    dir.display(),
                    root.display()
                );
                return Err(malformed(msg, Some(dir)));
            }
            let file = write_profile(b, dir, &text).map_err(|e| {
                let msg = format!(
                    "seatbelt: cannot write the profile in {}: {e}",
                    dir.display()
                );
                malformed(msg, Some(dir))
            })?;
            ("-f", file.clone().into_os_string(), Some(file))
        }
        None if !inline_fits(text.len()) => {
            let msg = format!(
                "seatbelt: the profile is {} bytes, more than {MAX_INLINE} can pass in argv without a session dir",
                text.len()
            );
            return Err(malformed(msg, None));
        }
        None => ("-p", OsString::from(text), None),
    };
    let args = [OsString::from(mode), profile]
        .into_iter()
        .chain(command.iter().map(OsString::from))
        .collect();
    Ok(Run {
        program: sandbox_exec.path.clone(),
        args,
        env: s
            .env
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect(),
        cwd: s.chdir.clone(),
        profile_file: file,
    })
}

/// Every path the sandbox can write: `write`, `tmp`, a `rw` home and the `rw` binds.
fn writable_roots(s: &Spec) -> impl Iterator<Item = &Path> {
    let home = s.home.iter().filter(|h| h.mode == Mode::Rw);
    let binds = s.binds.iter().filter(|b| b.mode == Mode::Rw);
    s.write
        .iter()
        .map(PathBuf::as_path)
        .chain(s.tmp.as_deref())
        .chain(home.chain(binds).map(|b| b.source.as_path()))
}

/// Is `p` `dir` or inside it, ignoring case (macOS)?
fn within(p: &Path, dir: &Path) -> bool {
    let low = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    low(p).starts_with(low(dir))
}

/// `text` to a new file `dir/profile-RANDOM.sb`, 0600, `O_EXCL` and no link followed: nothing there is replaced or
/// followed, and a name that exists is never reused (another random suffix is tried). Returns its path.
fn write_profile(b: &saman::Blocking, dir: &Path, text: &str) -> io::Result<PathBuf> {
    for _ in 0..8 {
        let mut bytes = [0u8; 8];
        io::Read::read_exact(&mut eitri::fs::open(b, "/dev/urandom")?, &mut bytes)?;
        let file = dir.join(format!(
            "{PROFILE_PREFIX}{:016x}.sb",
            u64::from_ne_bytes(bytes)
        ));
        // made exclusively (a name taken is tried again), then written where it stands
        if eitri::create_new(b, &file, 0o600)? {
            eitri::write_in_place(b, &file, text.as_bytes())?;
            return Ok(file);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no fresh name for a profile after 8 tries",
    ))
}

fn malformed(message: String, path: Option<&Path>) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: path.map(Path::to_path_buf),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Bind, Layers, Net, Target};
    use std::os::unix::fs::PermissionsExt;

    fn bind(mode: Mode, p: &Path) -> Bind {
        Bind {
            mode,
            source: p.into(),
            dest: p.into(),
        }
    }

    /// A Mac spec over a fixture `/tmp/glp-XXXXXX/{task,home,tmp,run/s/S1}`.
    fn fixture(b: &saman::Blocking) -> (tempfile::TempDir, Spec) {
        let top = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = eitri::fs::canonicalize(b, top.path()).unwrap();
        for d in ["task", "home", "tmp", "objects", "run/s/S1"] {
            eitri::fs::create_dir_all(b, root.join(d)).unwrap();
        }
        let spec = Spec {
            read: vec![],
            write: vec![root.join("task")],
            hide: vec![],
            sockets: vec![root.join("run/s/S1/gw.sock")],
            binds: vec![bind(Mode::Rw, &root.join("objects"))],
            home: Some(bind(Mode::Rw, &root.join("home"))),
            run: Some(bind(Mode::Ro, &root.join("run/s/S1"))),
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("CANARY".into(), "x y".into()),
            ],
            chdir: root.join("task"),
            net: Net::Shared,
            tmp: Some(root.join("tmp")),
            layers: Layers::for_target(Target::Macos),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        (top, spec)
    }

    fn fake_sandbox_exec() -> TrustedProgram {
        TrustedProgram {
            path: SANDBOX_EXEC.into(),
            dev: 1,
            ino: 2,
        }
    }

    fn entries(b: &saman::Blocking, d: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = eitri::fs::read_dir(b, d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn profile_goes_to_the_session_dir_or_argv() {
        saman::entry(|b| {
            let (_top, s) = fixture(b);
            let run_dir = s.run.as_ref().unwrap().source.clone();
            let writable: Vec<PathBuf> = [
                s.write[0].clone(),
                s.tmp.clone().unwrap(),
                s.binds[0].source.clone(),
            ]
            .into_iter()
            .chain(s.home.iter().map(|h| h.source.clone()))
            .collect();
            let cmd = vec!["/bin/ls".to_owned(), "-l".to_owned()];
            let mac = MacContext::default();

            // With a run: a new file in the session dir, 0600, the profile's own text; a link planted there is neither
            // followed nor replaced, and its target is untouched.
            let target = s.write[0].join("victim");
            eitri::replace_file(b, &target, b"keep").unwrap();
            let planted = run_dir.join("profile-0000000000000000.sb");
            eitri::fs::symlink(b, &target, &planted).unwrap();
            let valid = ValidSpec::assume_valid(s.clone(), Target::Macos);
            let r = prepare(b, &valid, &mac, &fake_sandbox_exec(), &cmd).unwrap();
            let file = r.profile_file.clone().unwrap();
            assert_eq!(file.parent(), Some(run_dir.as_path()));
            let name = file.file_name().unwrap().to_str().unwrap();
            let hex = name
                .strip_prefix(PROFILE_PREFIX)
                .and_then(|n| n.strip_suffix(".sb"))
                .unwrap();
            assert!(
                hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
                "{name}"
            );
            assert_eq!(r.program, Path::new(SANDBOX_EXEC));
            assert_eq!(
                r.args,
                [
                    OsString::from("-f"),
                    file.clone().into_os_string(),
                    "/bin/ls".into(),
                    "-l".into()
                ]
            );
            assert_eq!(r.cwd, s.chdir);
            assert_eq!(
                r.env,
                [
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("CANARY".into(), "x y".into())
                ]
            );
            let meta = eitri::fs::symlink_metadata(b, &file).unwrap();
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
            assert_eq!(
                eitri::read_string(b, &file, 1 << 20).unwrap(),
                sbpl::profile(&valid, &mac).unwrap()
            );
            assert_eq!(eitri::read_string(b, &target, 1 << 20).unwrap(), "keep");
            assert!(
                eitri::fs::symlink_metadata(b, &planted)
                    .unwrap()
                    .is_symlink()
            );
            // A second run in the same session (a wider spec, started at once) gets a file of its own: the first run's
            // file still holds the first profile (gate review S7: two starts never swap policies).
            let mut wider = s.clone();
            wider.write.push(s.tmp.clone().unwrap().join("more"));
            eitri::fs::create_dir(b, &wider.write[1]).unwrap();
            let wider = ValidSpec::assume_valid(wider, Target::Macos);
            let r2 = prepare(b, &wider, &mac, &fake_sandbox_exec(), &cmd).unwrap();
            let file2 = r2.profile_file.clone().unwrap();
            assert_ne!(file2, file);
            let mut want = vec![file.clone(), file2.clone(), planted.clone()];
            want.sort();
            assert_eq!(entries(b, &run_dir), want);
            assert_eq!(
                eitri::read_string(b, &file, 1 << 20).unwrap(),
                sbpl::profile(&valid, &mac).unwrap()
            );
            assert_eq!(
                eitri::read_string(b, &file2, 1 << 20).unwrap(),
                sbpl::profile(&wider, &mac).unwrap()
            );
            for w in &writable {
                assert!(!file.starts_with(w) && !file2.starts_with(w));
            }

            // Without a run: `-p`, and no file anywhere the program can write.
            let mut norun = s.clone();
            norun.run = None;
            norun.sockets = vec![];
            let before: Vec<Vec<PathBuf>> = writable.iter().map(|w| entries(b, w)).collect();
            let v2 = ValidSpec::assume_valid(norun, Target::Macos);
            let r = prepare(b, &v2, &mac, &fake_sandbox_exec(), &cmd).unwrap();
            assert_eq!(r.profile_file, None);
            let text = sbpl::profile(&v2, &mac).unwrap();
            assert_eq!(
                r.args,
                [
                    OsString::from("-p"),
                    text.into(),
                    "/bin/ls".into(),
                    "-l".into()
                ]
            );
            let after: Vec<Vec<PathBuf>> = writable.iter().map(|w| entries(b, w)).collect();
            assert_eq!(before, after);

            // A session dir under a writable root (validation refuses it; refused here too) is never written to.
            let mut under = s.clone();
            let inside = s.write[0].join("run");
            eitri::fs::create_dir(b, &inside).unwrap();
            under.run = Some(bind(Mode::Ro, &inside));
            under.sockets = vec![];
            let v3 = ValidSpec::assume_valid(under, Target::Macos);
            assert!(prepare(b, &v3, &mac, &fake_sandbox_exec(), &cmd).is_err());
            assert!(entries(b, &inside).is_empty());
            let mut in_tmp = s.clone();
            let t = s.tmp.clone().unwrap().join("S1");
            eitri::fs::create_dir(b, &t).unwrap();
            in_tmp.run = Some(bind(Mode::Ro, &t));
            in_tmp.sockets = vec![];
            let v4 = ValidSpec::assume_valid(in_tmp, Target::Macos);
            assert!(prepare(b, &v4, &mac, &fake_sandbox_exec(), &cmd).is_err());
            assert!(entries(b, &t).is_empty());
            // Under the rw home or the rw bind: refused. Under the same dirs read-only: they are no write roots.
            for (home_mode, bind_mode) in [
                (Mode::Rw, Mode::Ro),
                (Mode::Ro, Mode::Rw),
                (Mode::Ro, Mode::Ro),
            ] {
                for dir in [
                    s.home.as_ref().unwrap().source.clone(),
                    s.binds[0].source.clone(),
                ] {
                    let sub = dir.join(format!("run-{home_mode:?}-{bind_mode:?}"));
                    eitri::fs::create_dir(b, &sub).unwrap();
                    let mut x = s.clone();
                    x.home.as_mut().unwrap().mode = home_mode;
                    x.binds[0].mode = bind_mode;
                    x.run = Some(bind(Mode::Ro, &sub));
                    x.sockets = vec![];
                    let rw = (dir == s.binds[0].source && bind_mode == Mode::Rw)
                        || (dir != s.binds[0].source && home_mode == Mode::Rw);
                    let v = ValidSpec::assume_valid(x, Target::Macos);
                    let r = prepare(b, &v, &mac, &fake_sandbox_exec(), &cmd);
                    assert_eq!(
                        r.is_ok(),
                        !rw,
                        "{} {home_mode:?} {bind_mode:?}",
                        sub.display()
                    );
                    assert_eq!(entries(b, &sub).is_empty(), rw);
                }
            }
        })
        .unwrap();
    }

    /// Only a name that exists is retried: any other error (a session dir that is gone) is reported as it is.
    #[test]
    fn a_profile_write_error_is_reported_not_retried() {
        saman::entry(|b| {
            let (top, _s) = fixture(b);
            let gone = top.path().join("no-such-session");
            let e = write_profile(b, &gone, "(version 1)").unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
        })
        .unwrap();
    }

    #[test]
    fn commands_sandbox_exec_would_misread_are_refused() {
        saman::entry(|b| {
            let (_top, s) = fixture(b);
            let valid = ValidSpec::assume_valid(s, Target::Macos);
            let mac = MacContext::default();
            for cmd in [
                vec![],
                vec!["".to_owned()],
                vec!["-p".to_owned(), "(allow default)".to_owned()],
            ] {
                let e = prepare(b, &valid, &mac, &fake_sandbox_exec(), &cmd).unwrap_err();
                assert_eq!(e.rule, Rule::Malformed, "{cmd:?}");
            }
            prepare(b, &valid, &mac, &fake_sandbox_exec(), &["true".to_owned()]).unwrap();
        })
        .unwrap();
    }

    #[test]
    fn the_inline_limit_is_exact() {
        assert!(inline_fits(0));
        assert!(inline_fits(MAX_INLINE));
        assert!(!inline_fits(MAX_INLINE + 1));
    }

    #[test]
    fn a_huge_inline_profile_is_refused() {
        saman::entry(|b| {
            let (_top, mut s) = fixture(b);
            s.run = None;
            s.sockets = vec![];
            // Many reads of 900-byte paths: well over MAX_INLINE. The control: a few of them pass.
            s.read = (0..400)
                .map(|i| PathBuf::from(format!("/w/{i}/{}", "r".repeat(900))))
                .collect();
            let mut few = s.clone();
            few.read.truncate(10);
            let valid = ValidSpec::assume_valid(few, Target::Macos);
            prepare(
                b,
                &valid,
                &MacContext::default(),
                &fake_sandbox_exec(),
                &["/bin/true".into()],
            )
            .unwrap();
            let valid = ValidSpec::assume_valid(s, Target::Macos);
            let e = prepare(
                b,
                &valid,
                &MacContext::default(),
                &fake_sandbox_exec(),
                &["/bin/true".into()],
            )
            .unwrap_err();
            assert_eq!(e.rule, Rule::Malformed);
        })
        .unwrap();
    }

    #[test]
    fn sandbox_exec_is_never_looked_up_through_path() {
        saman::entry(|b| {
            // Off macOS there is none at the fixed path (or it is not root's): refused, never searched for elsewhere.
            if cfg!(target_os = "macos") {
                assert_eq!(find(b).unwrap().path, Path::new(SANDBOX_EXEC));
            } else {
                let e = find(b).unwrap_err();
                assert_eq!(e.path.as_deref(), Some(Path::new(SANDBOX_EXEC)));
            }
        })
        .unwrap();
    }
}
