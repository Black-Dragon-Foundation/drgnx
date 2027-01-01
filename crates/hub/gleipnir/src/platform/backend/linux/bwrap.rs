//! The full tier: bwrap ≥ 0.12.0 from a root-owned path, its version floor, the sources opened and passed by fd
//! (Task 7; docs/develop/gleipnir.md, "The bubblewrap argv"). The argv itself is the pure [`crate::bwrap`].

use crate::backend::Probed;
use crate::bwrap::{
    Hidden, HostLayout, InnerCommand, Mount, Opened, PrivateRoot, RootEntry, SYSTEM_READS,
    USR_MERGED, planned, resolver_bindable, version_at_floor,
};
use crate::spec::{HELPER_INSIDE, Mode, Target, ValidSpec};
use crate::validate::{Refusal, Rule};
use eitri::{FsError, Kind, TrustedProgram, open_path, trusted_program};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where bwrap is looked for, in order. `PATH` is never consulted (review S12).
pub const CANDIDATES: &[&str] = &["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"];

/// How long `bwrap --version` may take.
pub const VERSION_DEADLINE: Duration = Duration::from_secs(2);

/// bwrap from [`CANDIDATES`]: the first root-owned one, at or above [`crate::bwrap::FLOOR`].
pub fn find(b: &saman::Blocking) -> Result<(TrustedProgram, (u32, u32, u32)), Refusal> {
    let candidates: Vec<&Path> = CANDIDATES.iter().map(Path::new).collect();
    find_in(b, &candidates)
}

/// The bwrap the check reports: the first root-owned candidate (or `only`) and the version it prints, whatever the
/// version is (the floor is [`find`]'s to enforce). [`Probed::Absent`] when none is root-owned or its version is
/// unreadable; [`Probed::Late`] when its `--version` did not finish in time (nothing is known of the bwrap then).
pub(crate) fn probe(b: &saman::Blocking, only: Option<&Path>) -> Probed {
    let all: Vec<&Path> = match only {
        Some(p) => vec![p],
        None => CANDIDATES.iter().map(Path::new).collect(),
    };
    let Ok(prog) = trusted_program(b, &all) else {
        return Probed::Absent;
    };
    let out = match version_output(b, &prog.path, VERSION_DEADLINE) {
        Ok(out) => out,
        Err(no) if no.late => return Probed::Late,
        Err(_) => return Probed::Absent,
    };
    match crate::bwrap::parse_version(&out) {
        Ok(version) => Probed::Found(prog.path, version),
        Err(_) => Probed::Absent,
    }
}

/// The first of `candidates` that only root can change (`eitri::trusted_program`), run with `--version` within
/// [`VERSION_DEADLINE`] and accepted only at or above the floor.
pub fn find_in(
    b: &saman::Blocking,
    candidates: &[&Path],
) -> Result<(TrustedProgram, (u32, u32, u32)), Refusal> {
    find_with(b, candidates, VERSION_DEADLINE)
}

fn find_with(
    b: &saman::Blocking,
    candidates: &[&Path],
    deadline: Duration,
) -> Result<(TrustedProgram, (u32, u32, u32)), Refusal> {
    let names: Vec<String> = candidates.iter().map(|c| c.display().to_string()).collect();
    let prog = trusted_program(b, candidates).map_err(|e| {
        malformed(format!(
            "no bubblewrap only root can change among {}: {e}",
            names.join(", ")
        ))
    })?;
    let out = version_output(b, &prog.path, deadline).map_err(|no| no.refusal)?;
    let version = version_at_floor(&out)?;
    Ok((prog, version))
}

/// Why `--version` gave no text: the refusal (a bwrap that is not shown to work is not used, so a run that ran out
/// refuses too), and whether the time ran out before anything was known.
#[derive(Debug)]
struct NoVersion {
    refusal: Refusal,
    late: bool,
}

/// What `PROGRAM --version` prints, run with an empty environment and no stdin. Past `deadline` it is killed and
/// refused (as late: only that we stopped waiting); a failing exit or output that is not UTF-8 is refused too.
fn version_output(
    b2: &saman::Blocking,
    program: &Path,
    deadline: Duration,
) -> Result<String, NoVersion> {
    let what = format!("{} --version", program.display());
    let failed = |why: String| NoVersion {
        refusal: malformed(format!("{what}: {why}")),
        late: false,
    };
    let spec = draugr::Spec {
        program: program.to_path_buf(),
        args: vec!["--version".into()],
        env: Vec::new(),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    // on a thread of its own with its own pool: the caller may be on a runtime's thread
    let answer = saman::join(
        b2,
        saman::spawn_thread("bwrap-version", move |_b| version_run(spec, deadline))
            .map_err(|e| failed(format!("cannot run it ({e})")))?,
    )
    .map_err(|_| failed("cannot run it (its thread panicked)".into()))?
    .map_err(|run| match run {
        Run::Failed(why) => failed(why),
        Run::Late(waited) => NoVersion {
            refusal: malformed(format!(
                "{what}: no answer within {} ms",
                waited.as_millis()
            )),
            late: true,
        },
    })?;
    String::from_utf8(answer).map_err(|_| failed("its output is not UTF-8".into()))
}

/// Why a `--version` probe gave no text.
enum Run {
    /// It did not finish within the time (it was ended).
    Late(Duration),
    Failed(String),
}

impl From<String> for Run {
    fn from(why: String) -> Run {
        Run::Failed(why)
    }
}

/// Runs SPEC, a `--version` probe: its first 4096 bytes of stdout when it exits successfully within DEADLINE, else why
/// not. Its whole process group is ended when the deadline passes.
fn version_run(spec: draugr::Spec, deadline: Duration) -> Result<Vec<u8>, Run> {
    let pool = saman::Executor::new(1).map_err(|e| format!("cannot run it ({e})"))?;
    pool.block_on(async {
        let mut child = draugr::spawn(spec)
            .await
            .map_err(|e| format!("cannot run it ({e})"))?;
        let stdout = child.take_stdout();
        let waited = match stund::timeout(deadline, child.wait()).await {
            Ok(waited) => waited,
            Err(stund::Elapsed) => {
                // the group is ended and reaped
                child
                    .wait_deadline(Duration::ZERO)
                    .await
                    .map_err(|e| format!("cannot wait for it ({e})"))?;
                return Err(Run::Late(deadline));
            }
        };
        let status = waited
            .map_err(|e| format!("cannot wait for it ({e})"))?
            .ok_or_else(|| "cannot wait for it (already waited for)".to_string())?;
        if !status.success() {
            return Err(format!("exited with {status}").into());
        }
        // It has exited: what it wrote is in the pipe already. Read that and no more, without waiting for an end a child
        // of its own may hold open: a pipe with nothing more to read right now is the end.
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_ref() {
            drain_now(out, &mut buf, 4096).map_err(|e| format!("cannot read its output ({e})"))?;
        }
        Ok(buf)
    })
}

/// Reads from OUT what is there now, at most MAX bytes: a `poll` with no wait says whether a read would answer at once.
fn drain_now(out: &tokio::process::ChildStdout, buf: &mut Vec<u8>, max: usize) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let fd = out.as_raw_fd();
    let mut chunk = [0u8; 1024];
    while buf.len() < max {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll(2) on one pollfd, with a zero timeout, on a descriptor the caller holds open
        match unsafe { libc::poll(&mut p, 1, 0) } {
            0 => return Ok(()),
            n if n < 0 => {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            _ => {}
        }
        let want = chunk.len().min(max - buf.len());
        // SAFETY: read(2) into a buffer of at least `want` bytes
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), want) };
        match n {
            0 => return Ok(()),
            n if n < 0 => {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            n => buf.extend_from_slice(&chunk[..n as usize]),
        }
    }
    Ok(())
}

/// Opens every source of `spec` (home, reads, writes, run, binds) and the helper with `eitri::open_path`, which
/// follows no link, checks each one's kind, and lstats each `hide` entry the same way. Only a spec validated for
/// `Target::LinuxBwrap` is accepted.
pub fn open_sources(
    b: &saman::Blocking,
    spec: &ValidSpec,
    helper: &InnerCommand,
) -> Result<Opened, Refusal> {
    if spec.target() != Target::LinuxBwrap {
        return Err(malformed(format!(
            "a spec validated for {:?} cannot run under bwrap",
            spec.target()
        )));
    }
    let s = spec.spec();
    let mounts = planned(s)
        .into_iter()
        .map(|p| pin(b, &p.key, p.source, p.kind, p.mode, p.dest))
        .collect::<Result<Vec<_>, _>>()?;
    let hides = s
        .hide
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let pinned =
                open_path(b, p, Kind::Any).map_err(|e| refused(&format!("hide[{i}]"), p, e))?;
            Ok(Hidden {
                path: p.clone(),
                is_dir: pinned.is_dir,
            })
        })
        .collect::<Result<Vec<_>, Refusal>>()?;
    let helper_mount = pin(
        b,
        "helper",
        &helper.source,
        Kind::File,
        Mode::Ro,
        Path::new(HELPER_INSIDE),
    )?;
    let private_roots = {
        let dests: Vec<&Path> = mounts.iter().map(|m| m.dest.as_path()).collect();
        private_roots(b, &dests)?
    };
    // the resolver's file is opened and checked once here, and bound by that fd: not trusted, not bound
    let layout = host_layout(b);
    let (resolver, resolver_fd) = match layout
        .resolver
        .as_deref()
        .map(|r| eitri::pin_system_owned_file(b, r, sys_uid_max(b)).map(|pinned| pinned.fd))
    {
        Some(Ok(fd)) => (layout.resolver.clone(), Some(fd)),
        _ => (None, None),
    };
    Ok(Opened {
        mounts,
        hides,
        helper: helper_mount,
        inner_args: helper.inner_args.clone(),
        host: HostLayout {
            private_roots,
            resolver,
            ..layout
        },
        resolver: resolver_fd,
    })
}

/// The system roots ([`SYSTEM_READS`]) that must be private to this session: those a bind lands under at a path the
/// host does not have (Codex's lock file at `/etc/codex/requirements.toml`). bwrap cannot make the missing parents
/// inside a read-only bind of the host's directory, and the host is never written, so such a root becomes an empty
/// tmpfs with each top-level host entry put back (a link as the same link, never followed; a file or directory bound
/// read-only). An entry that cannot be put back is a refusal: never a partial root. A root the host does not have,
/// and a spec whose binds all land on existing paths, change nothing.
pub(crate) fn private_roots(
    b: &saman::Blocking,
    dests: &[&Path],
) -> Result<Vec<PrivateRoot>, Refusal> {
    let mut out = Vec::new();
    for root in SYSTEM_READS {
        let root = Path::new(root);
        let missing: Vec<&Path> = dests
            .iter()
            .copied()
            .filter(|d| d.starts_with(root) && *d != root)
            .filter(|d| {
                eitri::fs::symlink_metadata(b, d)
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            })
            .collect();
        if missing.is_empty() || !eitri::fs::symlink_metadata(b, root).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        out.push(PrivateRoot {
            root: root.to_path_buf(),
            entries: root_entries(b, root, &missing)?,
        });
    }
    Ok(out)
}

/// The top-level entries of `root`, sorted, as [`RootEntry`]s. An entry that holds a path of `missing` is left out
/// (its host contents are replaced by what the session binds there). Anything but a link, a file or a directory is
/// refused, and so is an entry or a listing that cannot be read.
fn root_entries(
    b: &saman::Blocking,
    root: &Path,
    missing: &[&Path],
) -> Result<Vec<RootEntry>, Refusal> {
    let cannot = |at: &Path, why: String| {
        malformed(format!(
            "{}: cannot be put back into the session's private {}: {why}",
            at.display(),
            root.display()
        ))
    };
    let mut names: Vec<std::ffi::OsString> = eitri::fs::read_dir(b, root)
        .map_err(|e| cannot(root, e.to_string()))?
        .map(|e| {
            e.map(|e| e.file_name())
                .map_err(|e| cannot(root, e.to_string()))
        })
        .collect::<Result<_, _>>()?;
    names.sort();
    let mut entries = Vec::new();
    for name in names {
        let at: PathBuf = root.join(&name);
        if missing.iter().any(|d| d.starts_with(&at)) {
            continue;
        }
        let meta = eitri::fs::symlink_metadata(b, &at).map_err(|e| cannot(&at, e.to_string()))?;
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = eitri::fs::read_link(b, &at).map_err(|e| cannot(&at, e.to_string()))?;
            entries.push(RootEntry::Link { name, target });
        } else if kind.is_dir() || kind.is_file() {
            entries.push(RootEntry::Bind { name });
        } else {
            return Err(cannot(&at, "neither a file, a directory nor a link".into()));
        }
    }
    Ok(entries)
}

/// Opens `source` following no link, as `kind`, to be bound at `dest` with `mode`.
fn pin(
    b: &saman::Blocking,
    key: &str,
    source: &Path,
    kind: Kind,
    mode: Mode,
    dest: &Path,
) -> Result<Mount, Refusal> {
    let p = open_path(b, source, kind).map_err(|e| refused(key, source, e))?;
    Ok(Mount {
        source: source.to_path_buf(),
        dest: dest.to_path_buf(),
        mode,
        dev: p.dev,
        ino: p.ino,
        fd: p.fd,
    })
}

/// A source that could not be opened: a link is `NotCanonical` (rule 1, met after validation), a missing one
/// `Missing`, a kind mismatch or anything else `Malformed`.
fn refused(key: &str, path: &Path, e: FsError) -> Refusal {
    let rule = match &e {
        FsError::Link { .. } => Rule::NotCanonical,
        FsError::Io(io) if io.kind() == io::ErrorKind::NotFound => Rule::Missing,
        _ => Rule::Malformed,
    };
    Refusal {
        rule,
        path: Some(path.to_path_buf()),
        message: format!("{key}: {} cannot be bound: {e}", path.display()),
    }
}

/// The most of `/etc/login.defs` that is read.
const LOGIN_DEFS_CAP: u64 = 1 << 20;

/// The highest uid of a system account on this host: from `/etc/login.defs` (`parse_uid_boundary`); root alone (0)
/// when the file does not read.
fn sys_uid_max(b: &saman::Blocking) -> u32 {
    parse_uid_boundary(
        eitri::read_string(b, Path::new("/etc/login.defs"), LOGIN_DEFS_CAP)
            .ok()
            .as_deref(),
    )
}

/// The value of the last line of a `login.defs` text that begins with `key`; None when there is none, or that last line
/// has no value that is a uid (a later line decides, so an earlier valid one never stands in for a broken one).
fn login_defs_uid(text: &str, key: &str) -> Option<u32> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split('#').next()?.split_whitespace();
            (w.next()? == key).then(|| w.next().and_then(|v| v.parse::<u32>().ok()))
        })
        .next_back()
        .flatten()
}

/// The system-uid boundary of a `login.defs` text (None: the file did not read), at most 999 always: `SYS_UID_MAX`;
/// without one that reads, `UID_MIN - 1` (every uid below the first login user); with neither, or no text, 0: root
/// alone. When both read, the lower of the two.
fn parse_uid_boundary(text: Option<&str>) -> u32 {
    let Some(text) = text else { return 0 };
    let sys = login_defs_uid(text, "SYS_UID_MAX").map(|n| n.min(999));
    let below_login = login_defs_uid(text, "UID_MIN").map(|n| n.saturating_sub(1).min(999));
    match (sys, below_login) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 0,
    }
}

/// Which of the host's `/bin`, `/lib`, `/lib64`, `/sbin` are links, and the resolver's file when bindable: under
/// `/run`, a regular file only root or a system account can change (systemd-resolved's stub is its own), in
/// directories of root or system accounts, none group- or world-writable and no link on the path (a file a user could
/// swap is never bound, GL-T7-4).
pub fn host_layout(b: &saman::Blocking) -> HostLayout {
    let usr_links = USR_MERGED
        .iter()
        .copied()
        .filter(|x| {
            eitri::fs::symlink_metadata(b, format!("/{x}"))
                .is_ok_and(|m| m.file_type().is_symlink())
        })
        .collect();
    let resolver = eitri::fs::canonicalize(b, "/etc/resolv.conf")
        .ok()
        .filter(|r| resolver_bindable(r) && eitri::system_owned_file(b, r, sys_uid_max(b)).is_ok());
    HostLayout {
        usr_links,
        resolver,
        private_roots: Vec::new(),
    }
}

/// How many fds the host's resolver file adds to an invocation (the first of the binds, so the sources' and the helper's
/// numbers move up by it): one when this host's `/etc/resolv.conf`
/// is a bindable, system-owned file (a runner whose resolver is systemd-resolved's stub), else none.  The tests that
/// count an invocation's fds add it, so they hold on every host.
#[cfg(test)]
pub(crate) fn host_resolver_fds(b: &saman::Blocking) -> usize {
    usize::from(
        host_layout(b)
            .resolver
            .is_some_and(|r| eitri::pin_system_owned_file(b, &r, sys_uid_max(b)).is_ok()),
    )
}

fn malformed(message: String) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: None,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bwrap::{SYSTEM_READS, USR_MERGED, argv};
    use crate::spec::{Bind, HELPER_INSIDE, Layers, Mode, Net, Spec, Target};
    use crate::validate::{Context, Rule, validate};
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn is_root() -> bool {
        rustix::process::geteuid().is_root()
    }

    /// A root with a file, a directory, a dangling link, a link to a sibling directory and a directory that holds a
    /// missing bind's parent: files and directories are bound, links stay links with their targets as they are (the
    /// link to a directory is not followed), and the directory the bind lands in is left out.
    #[test]
    fn a_private_root_puts_each_entry_back_and_never_follows_a_link() {
        saman::entry(|b| {
            let (dir, _) = script(b, "true");
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            eitri::replace_file(b, &root.join("a"), b"x").unwrap();
            eitri::fs::create_dir(b, root.join("d")).unwrap();
            eitri::fs::create_dir(b, root.join("codex")).unwrap();
            eitri::replace_file(b, &root.join("codex/own.toml"), b"x").unwrap();
            eitri::fs::symlink(b, "../nowhere", root.join("l")).unwrap();
            eitri::fs::symlink(b, "d", root.join("ld")).unwrap();
            let missing = root.join("codex/requirements.toml");
            let got = root_entries(b, &root, &[&missing]).unwrap();
            let os = std::ffi::OsString::from;
            assert_eq!(
                got,
                vec![
                    RootEntry::Bind { name: os("a") },
                    RootEntry::Bind { name: os("d") },
                    RootEntry::Link {
                        name: os("l"),
                        target: "../nowhere".into()
                    },
                    RootEntry::Link {
                        name: os("ld"),
                        target: "d".into()
                    },
                    RootEntry::Bind { name: os("prog") },
                ]
            );
        })
        .unwrap();
    }

    /// The fail-closed case: an entry that is not a file, a directory or a link (a FIFO, a socket) refuses the whole
    /// root, naming the entry; there is no partial `/etc`.
    #[test]
    fn a_private_root_with_an_entry_that_cannot_be_put_back_is_refused() {
        saman::entry(|b| {
            let (dir, _) = script(b, "true");
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let fifo = std::ffi::CString::new(root.join("pipe").to_str().unwrap()).unwrap();
            // SAFETY: a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            let missing = root.join("x/y");
            let e = root_entries(b, &root, &[&missing]).unwrap_err();
            assert!(
                e.message.contains("pipe") && e.message.contains("cannot be put back"),
                "{}",
                e.message
            );
            let _sock = eitri::socket::listen_unix(b, root.join("sock")).unwrap();
            eitri::fs::remove_file(b, root.join("pipe")).unwrap();
            let e = root_entries(b, &root, &[&missing]).unwrap_err();
            assert!(e.message.contains("sock"), "{}", e.message);
            // an unreadable root is refused too
            let e = root_entries(b, &root.join("nope"), &[&missing]).unwrap_err();
            assert!(e.message.contains("cannot be put back"), "{}", e.message);
        })
        .unwrap();
    }

    /// Only a bind at a path the host lacks makes a root private; the host's real `/etc` is listed as it is.
    #[test]
    fn only_a_missing_bind_path_makes_a_system_root_private() {
        saman::entry(|b| {
            let etc = Path::new("/etc");
            let missing = Path::new("/etc/glp-no-such-dir/requirements.toml");
            assert!(
                private_roots(
                    b,
                    &[
                        Path::new("/etc/passwd"),
                        Path::new("/usr/x"),
                        Path::new("/tmp/y")
                    ]
                )
                .unwrap()
                .is_empty()
            );
            let got = private_roots(b, &[missing]).unwrap();
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(got[0].root, etc);
            let mut listed: Vec<std::ffi::OsString> = eitri::fs::read_dir(b, etc)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            listed.sort();
            let names: Vec<_> = got[0]
                .entries
                .iter()
                .map(|e| match e {
                    RootEntry::Link { name, .. } | RootEntry::Bind { name } => name.clone(),
                })
                .collect();
            assert_eq!(
                names, listed,
                "every top-level entry of the host's /etc, none followed"
            );
            for e in &got[0].entries {
                if let RootEntry::Link { name, target } = e {
                    assert_eq!(&eitri::fs::read_link(b, etc.join(name)).unwrap(), target);
                }
            }
        })
        .unwrap();
    }

    /// An executable shell script `body` in a fresh dir (kept alive by the returned guard).
    fn script(b: &saman::Blocking, body: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new().prefix("glp-").tempdir().unwrap();
        let p = dir.path().join("prog");
        eitri::replace_file(b, &p, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
        eitri::fs::set_permissions(b, &p, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, p)
    }

    /// GL-T7-3: a program that exits while a child of its own still holds its stdout open reads as empty output (the
    /// pipe is read without blocking), never as a hang or a read error; ordinary output and a hang are as before.
    #[test]
    fn version_output_never_blocks_on_a_pipe_a_child_holds() {
        saman::entry(|b| {
            let (_d, p) = script(b, "sleep 5 &\nexit 0");
            let out = version_output(b, &p, Duration::from_secs(10))
                .expect("an empty answer, not an error");
            assert_eq!(out, "");
            let (_d, p) = script(b, "echo bubblewrap 0.12.0");
            assert_eq!(
                version_output(b, &p, Duration::from_secs(10)).unwrap(),
                "bubblewrap 0.12.0\n"
            );
            let (_d, p) = script(b, "exec sleep 5");
            assert!(version_output(b, &p, Duration::from_millis(200)).is_err());
        })
        .unwrap();
    }

    /// A tree under /tmp/glp-XXXXXX: `home/u` (the user's home) with `proj` (the task folder: `.env`, `cache/`) and
    /// `tools`; `state` (closed) with `J1` (this job's, open) holding `home-1` and `out`; `rt/s/S1` (the session
    /// dir); `bin/ratatoskr` (the helper).
    struct Fx {
        _dir: tempfile::TempDir,
        b: PathBuf,
    }

    impl Fx {
        fn new(b2: &saman::Blocking) -> Fx {
            let dir = tempfile::Builder::new().prefix("glp-").tempdir().unwrap();
            let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
            for d in [
                "home/u/proj/cache",
                "home/u/tools",
                "state/J1/home-1",
                "state/J1/out",
                "rt/s/S1",
                "bin",
                "canary",
            ] {
                eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
            }
            for f in ["home/u/proj/.env", "rt/s/S1/proxy.sock", "bin/drgnx"] {
                eitri::replace_file(b2, &b.join(f), b"x").unwrap();
            }
            Fx { _dir: dir, b }
        }

        fn p(&self, rel: &str) -> PathBuf {
            self.b.join(rel)
        }

        fn ctx(&self) -> Context {
            Context {
                home: self.p("home/u"),
                closed: vec![self.p("state"), self.p("rt")],
                open_inside_closed: vec![self.p("state/J1")],
                run_parents: vec![self.p("rt/s")],
                program_dirs: vec!["/usr/bin".into()],
                ..Context::default()
            }
        }

        fn spec(&self) -> Spec {
            Spec {
                read: vec![self.p("home/u/tools")],
                write: vec![self.p("home/u/proj")],
                hide: vec![self.p("home/u/proj/.env"), self.p("home/u/proj/cache")],
                sockets: vec![self.p("rt/s/S1/proxy.sock")],
                binds: vec![Bind {
                    mode: Mode::Rw,
                    source: self.p("state/J1/out"),
                    dest: "/mnt/out".into(),
                }],
                home: Some(Bind {
                    mode: Mode::Rw,
                    source: self.p("state/J1/home-1"),
                    dest: "/home/agent".into(),
                }),
                run: Some(Bind {
                    mode: Mode::Ro,
                    source: self.p("rt/s/S1"),
                    dest: "/run/drgnx".into(),
                }),
                env: vec![("PATH".into(), "/usr/bin".into())],
                chdir: self.p("home/u/proj"),
                net: Net::Shared,
                tmp: None,
                layers: Layers::for_target(Target::LinuxBwrap),
                extra_tcp_ports: vec![],
                rlimits: None,
                private: None,
                trace: Default::default(),
                browser: None,
            }
        }

        fn helper(&self) -> InnerCommand {
            InnerCommand {
                source: self.p("bin/drgnx"),
                inner_args: vec!["sandbox-inner".into()],
                relay_args: vec![],
                browser_host_args: vec![],
            }
        }

        fn valid(&self, b: &saman::Blocking) -> ValidSpec {
            validate(b, self.spec(), &self.ctx(), Target::LinuxBwrap)
                .expect("the fixture validates")
        }
    }

    fn strings(argv: &[std::ffi::OsString]) -> Vec<String> {
        argv.iter()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect()
    }

    fn options(argv: &[String]) -> &[String] {
        &argv[..argv.iter().position(|a| a == "--").unwrap()]
    }

    fn id(b: &saman::Blocking, p: &Path) -> (u64, u64) {
        let m = eitri::fs::symlink_metadata(b, p).unwrap();
        (m.dev(), m.ino())
    }

    fn fd_id(fd: &std::os::fd::OwnedFd) -> (u64, u64) {
        let st = rustix::fs::fstat(fd).unwrap();
        (st.st_dev, st.st_ino)
    }

    /// No source of the spec is bound by its path: after a path bind comes only a root-owned system path, after an
    /// fd bind a number, and each source is one fd, opened once. A link swapped in after the open does not change
    /// what that fd is (review focus 3).
    #[test]
    fn sources_are_opened_once_and_passed_by_fd() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let valid = fx.valid(b);
            let opened = open_sources(b, &valid, &fx.helper()).expect("opens");
            let want = [
                ("home/u/tools", "read"),
                ("home/u/proj", "write"),
                ("state/J1/out", "bind"),
                ("state/J1/home-1", "home"),
                ("rt/s/S1", "run"),
            ];
            assert_eq!(opened.mounts().len(), want.len());
            for (rel, what) in want {
                let m = opened
                    .mounts()
                    .iter()
                    .find(|m| m.source == fx.p(rel))
                    .unwrap_or_else(|| panic!("{what} is opened"));
                assert_eq!((m.dev, m.ino), id(b, &fx.p(rel)), "{what}");
                assert_eq!(
                    fd_id(&m.fd),
                    id(b, &fx.p(rel)),
                    "{what}: the fd is the source"
                );
            }
            assert_eq!(fd_id(&opened.helper().fd), id(b, &fx.p("bin/drgnx")));

            // The write is swapped for a link to the canary after the open: the fd still holds the original.
            let task = fx.p("home/u/proj");
            let before = id(b, &task);
            eitri::rename_dir(b, &task, &fx.p("home/u/proj.old")).unwrap();
            eitri::fs::symlink(b, fx.p("canary"), &task).unwrap();
            let w = opened.mounts().iter().find(|m| m.source == task).unwrap();
            assert_eq!(fd_id(&w.fd), before);
            assert_ne!(fd_id(&w.fd), id(b, &fx.p("canary")));

            let n = opened.mounts().len() + 1 + usize::from(opened.resolver.is_some());
            let (argv, fds) = argv(&valid, opened, &["/bin/true".into()]);
            let argv = strings(&argv);
            let opts = options(&argv);
            let mut allowed: Vec<String> = SYSTEM_READS.iter().map(|s| s.to_string()).collect();
            allowed.extend(USR_MERGED.iter().map(|x| format!("/{x}")));
            allowed.extend(["/usr".into(), "/dev/null".into()]);
            allowed.extend(
                host_layout(b)
                    .resolver
                    .map(|r| r.to_str().unwrap().to_owned()),
            );
            let mut numbers = Vec::new();
            for (i, a) in opts.iter().enumerate() {
                match a.as_str() {
                    "--bind" | "--ro-bind" | "--bind-try" | "--ro-bind-try" | "--dev-bind"
                    | "--dev-bind-try" => {
                        assert!(allowed.contains(&opts[i + 1]), "{a} {}", opts[i + 1]);
                    }
                    "--bind-fd" | "--ro-bind-fd" => {
                        numbers.push(opts[i + 1].parse::<i32>().unwrap())
                    }
                    _ => {}
                }
            }
            let mut passed: Vec<i32> = fds.iter().map(|(_, n)| *n).collect();
            assert_eq!(numbers, passed, "each fd bind has its fd");
            passed.dedup();
            assert_eq!(passed.len(), n, "one fd per source and the helper");
            // The fixture's paths appear only as places inside (a write, a read or a hide is seen at its own path).
            let base = fx.b.to_str().unwrap();
            for (i, a) in opts.iter().enumerate().filter(|(_, a)| a.starts_with(base)) {
                let flag = opts[i - 1].as_str();
                let ok = matches!(flag, "--tmpfs" | "--chdir")
                    || (opts[i - 2] == "--ro-bind" && opts[i - 1] == "/dev/null")
                    || matches!(opts[i - 2].as_str(), "--bind-fd" | "--ro-bind-fd");
                assert!(ok, "{a} after {flag}");
            }
        })
        .unwrap();
    }

    /// A link swapped in between validation and the open is refused, never followed.
    #[test]
    fn a_link_swapped_in_before_the_open_is_refused() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let valid = fx.valid(b);
            let task = fx.p("home/u/proj");
            eitri::rename_dir(b, &task, &fx.p("home/u/proj.old")).unwrap();
            eitri::fs::symlink(b, fx.p("canary"), &task).unwrap();
            let r = open_sources(b, &valid, &fx.helper()).expect_err("a link");
            assert_eq!(r.rule, Rule::NotCanonical, "{}", r.message);
            assert!(r.message.contains("write[0]"), "{}", r.message);
        })
        .unwrap();
    }

    /// Task 2 refuses the home, a parent of it and the user's runtime dir in every source key; asserted again here,
    /// and no fd of a valid spec is the home, `/` or `/run/user`.
    #[test]
    fn never_binds_run_user_or_home() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let home = fx.p("home/u");
            for bad in [home.clone(), fx.p("home"), PathBuf::from("/run/user")] {
                let mut s = fx.spec();
                s.read.push(bad.clone());
                let r = validate(b, s, &fx.ctx(), Target::LinuxBwrap).expect_err("refused");
                assert!(
                    matches!(r.rule, Rule::ExposesUser | Rule::Closed),
                    "{bad:?}: {r:?}"
                );
            }
            let opened = open_sources(b, &fx.valid(b), &fx.helper()).unwrap();
            let mut never = vec![id(b, &home), id(b, Path::new("/"))];
            if eitri::fs::present(b, Path::new("/run/user")) {
                never.push(id(b, Path::new("/run/user")));
            }
            for m in opened.mounts().iter().chain([opened.helper()]) {
                assert!(!never.contains(&fd_id(&m.fd)), "{:?}", m.source);
            }
            let (argv, _) = argv(&fx.valid(b), opened, &["/bin/true".into()]);
            let argv = strings(&argv);
            let opts = options(&argv);
            // Sources bound by path: none is the home, above it, or the user's runtime dir.
            for w in opts.windows(2) {
                if matches!(
                    w[0].as_str(),
                    "--bind"
                        | "--ro-bind"
                        | "--bind-try"
                        | "--ro-bind-try"
                        | "--dev-bind"
                        | "--dev-bind-try"
                ) {
                    let src = Path::new(&w[1]);
                    assert!(!home.starts_with(src), "{src:?} is the home or above it");
                    assert!(!src.starts_with("/run/user"), "{src:?}");
                    assert!(!Path::new("/run/user").starts_with(src), "{src:?}");
                }
            }
        })
        .unwrap();
    }

    /// A hide's kind comes from an lstat that follows no link: a directory → `--tmpfs`, a file → `/dev/null`, and a
    /// link swapped in after validation is refused.
    #[test]
    fn hide_kind_by_lstat() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let valid = fx.valid(b);
            let (argv, _) = argv(&valid, open_sources(b, &valid, &fx.helper()).unwrap(), &[]);
            let opts = options(&strings(&argv)).join(" ");
            let env = fx.p("home/u/proj/.env");
            let cache = fx.p("home/u/proj/cache");
            assert!(
                opts.contains(&format!("--ro-bind /dev/null {}", env.display())),
                "{opts}"
            );
            assert!(
                opts.contains(&format!("--tmpfs {}", cache.display())),
                "{opts}"
            );
            eitri::fs::remove_dir(b, &cache).unwrap();
            eitri::fs::symlink(b, fx.p("canary"), &cache).unwrap();
            let r = open_sources(b, &valid, &fx.helper()).expect_err("a link");
            assert_eq!(r.rule, Rule::NotCanonical, "{}", r.message);
            assert!(r.message.contains("hide[1]"), "{}", r.message);
        })
        .unwrap();
    }

    /// The home and run must be directories and the helper a regular file; a mismatch is `Malformed`. A spec for
    /// another target is refused.
    #[test]
    fn kinds_are_checked() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let mut s = fx.spec();
            s.home.as_mut().unwrap().source = fx.p("home/u/proj/.env");
            let r = open_sources(
                b,
                &ValidSpec::assume_valid(s, Target::LinuxBwrap),
                &fx.helper(),
            )
            .expect_err("home is a file");
            assert_eq!(r.rule, Rule::Malformed, "{}", r.message);
            let mut h = fx.helper();
            h.source = fx.p("bin");
            let r = open_sources(b, &fx.valid(b), &h).expect_err("the helper is a dir");
            assert_eq!(r.rule, Rule::Malformed, "{}", r.message);
            let reduced = ValidSpec::assume_valid(fx.spec(), Target::LinuxReduced);
            let r = open_sources(b, &reduced, &fx.helper()).expect_err("not a bwrap spec");
            assert_eq!(r.rule, Rule::Malformed, "{}", r.message);
            let mut gone = fx.spec();
            gone.write = vec![fx.p("home/u/nothing")];
            let r = open_sources(
                b,
                &ValidSpec::assume_valid(gone, Target::LinuxBwrap),
                &fx.helper(),
            )
            .expect_err("missing");
            assert_eq!(r.rule, Rule::Missing, "{}", r.message);
        })
        .unwrap();
    }

    /// A fake bwrap that would leave a marker if run; owned by a user, so it is never run.
    fn fake(b: &saman::Blocking, dir: &Path, name: &str, body: &str) -> PathBuf {
        let d = dir.join(name);
        eitri::fs::create_dir(b, &d).unwrap();
        let p = d.join("bwrap");
        eitri::replace_file(b, &p, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
        eitri::fs::set_permissions(b, &p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn find_refuses_a_user_owned_bwrap() {
        saman::entry(|b| {
            // As root, under root-owned /var/lib so only the file's owner is wrong; otherwise a temp dir of the user's.
            let base = if is_root() { "/var/lib" } else { "/tmp" };
            let dir = tempfile::Builder::new()
                .prefix("glp-")
                .tempdir_in(base)
                .unwrap();
            let marker = dir.path().join("ran");
            let p = fake(
                b,
                dir.path(),
                "u",
                &format!(
                    "/usr/bin/touch {}; echo bubblewrap 0.12.0",
                    marker.display()
                ),
            );
            if is_root() {
                std::os::unix::fs::chown(&p, Some(65534), Some(65534)).unwrap();
            }
            let r = find_in(b, &[p.as_path()]).expect_err("user-owned");
            assert_eq!(r.rule, Rule::Malformed, "{}", r.message);
            assert!(r.message.contains(p.to_str().unwrap()), "{}", r.message);
            if is_root() {
                assert!(r.message.contains("not owned by root"), "{}", r.message);
            }
            assert!(
                !eitri::fs::present(b, &marker),
                "the untrusted bwrap was run"
            );
        })
        .unwrap();
    }

    /// Root-owned fake bwraps (needs uid 0, as in the container): the floor, garbage output and a hang are each
    /// refused; 0.12.0 is accepted with its path.
    #[test]
    fn find_applies_the_floor_and_the_deadline() {
        saman::entry(|b| {
            if !is_root() {
                annall::cli_err("skipped: needs uid 0 for root-owned fixtures").unwrap();
                return;
            }
            let dir = tempfile::Builder::new()
                .prefix("glp-")
                .tempdir_in("/var/lib")
                .unwrap();
            let old = fake(b, dir.path(), "old", "echo bubblewrap 0.11.1");
            let new = fake(b, dir.path(), "new", "echo bubblewrap 0.12.0");
            let junk = fake(b, dir.path(), "junk", "echo bwrap version 12");
            let fails = fake(b, dir.path(), "fails", "echo bubblewrap 0.12.0; exit 1");
            let hang = fake(b, dir.path(), "hang", "exec /usr/bin/sleep 30");

            let r = find_in(b, &[old.as_path()]).expect_err("below the floor");
            assert!(r.message.contains("CVE-2026-87766"), "{}", r.message);
            let (prog, v) = find_in(b, &[Path::new("/nonexistent/bwrap"), new.as_path()]).unwrap();
            assert_eq!((prog.path, v), (new.clone(), (0, 12, 0)));
            assert_eq!(
                find_in(b, &[junk.as_path()]).unwrap_err().rule,
                Rule::Malformed
            );
            assert_eq!(
                find_in(b, &[fails.as_path()]).unwrap_err().rule,
                Rule::Malformed
            );
            let r = find_with(b, &[hang.as_path()], Duration::from_millis(300)).expect_err("hangs");
            assert!(r.message.contains("--version"), "{}", r.message);
        })
        .unwrap();
    }

    /// The layout is the host's: a merged-/usr dir is listed exactly when it is a link, and the resolver's file only
    /// when `/etc/resolv.conf` leads to a bindable file under `/run` that root or a system account owns, in directories
    /// of the same owners that nobody else can write (systemd-resolved's stub is `systemd-resolve`'s).
    #[test]
    fn host_layout_reads_the_host() {
        saman::entry(|b| {
            let layout = host_layout(b);
            for x in USR_MERGED {
                let link = eitri::fs::symlink_metadata(b, format!("/{x}"))
                    .is_ok_and(|m| m.file_type().is_symlink());
                assert_eq!(layout.usr_links.contains(x), link, "/{x}");
            }
            let real = eitri::fs::canonicalize(b, "/etc/resolv.conf").ok();
            let trusted = real.as_deref().is_some_and(|r| {
                resolver_bindable(r) && eitri::system_owned_file(b, r, sys_uid_max(b)).is_ok()
            });
            match &layout.resolver {
                Some(r) => {
                    assert_eq!(real.as_ref(), Some(r));
                    assert!(trusted, "{r:?}");
                    assert!(
                        r.starts_with("/run/") && !r.starts_with("/run/user"),
                        "{r:?}"
                    );
                    assert!(eitri::fs::metadata(b, r).unwrap().is_file(), "{r:?}");
                }
                None => assert!(!trusted, "{real:?} should have been bound"),
            }
        })
        .unwrap();
    }

    #[test]
    fn the_system_uid_boundary_reads_login_defs_and_fails_closed() {
        let b = |t: &str| parse_uid_boundary(Some(t));
        // readable, and capped at 999
        assert_eq!(b("UID_MIN 1000\nSYS_UID_MAX 499\n"), 499);
        assert_eq!(b("SYS_UID_MAX\t999 # the usual\n"), 999);
        assert_eq!(b("SYS_UID_MAX 60000\n"), 999);
        // the last SYS_UID_MAX line decides, even when it is the broken one: no earlier line stands in for it
        assert_eq!(b("SYS_UID_MAX 499\nSYS_UID_MAX lots\n"), 0);
        assert_eq!(b("SYS_UID_MAX 499\nSYS_UID_MAX 99999999999\n"), 0);
        assert_eq!(b("SYS_UID_MAX 499\nSYS_UID_MAX\n"), 0);
        assert_eq!(b("SYS_UID_MAX lots\nSYS_UID_MAX 300\n"), 300);
        // a commented line, or another key that ends alike, is not SYS_UID_MAX
        assert_eq!(b("# SYS_UID_MAX 200\n"), 0);
        assert_eq!(b("XSYS_UID_MAX 5\n"), 0);
        // no usable SYS_UID_MAX: the uids below the first login user, else root alone
        assert_eq!(b("UID_MIN 500\n"), 499);
        assert_eq!(b("UID_MIN 500\nSYS_UID_MAX lots\n"), 499);
        assert_eq!(b("UID_MIN 500\nUID_MIN junk\n"), 0);
        assert_eq!(b("UID_MIN 100000\n"), 999);
        assert_eq!(b("UID_MIN 0\n"), 0);
        assert_eq!(b(""), 0);
        // both read: the lower
        assert_eq!(b("UID_MIN 200\nSYS_UID_MAX 999\n"), 199);
        // the file did not read: root alone
        assert_eq!(parse_uid_boundary(None), 0);
    }

    /// The helper's bind: read-only at `HELPER_INSIDE`, whatever else the spec holds.
    #[test]
    fn helper_is_bound_read_only_inside() {
        saman::entry(|b| {
            let fx = Fx::new(b);
            let opened = open_sources(b, &fx.valid(b), &fx.helper()).unwrap();
            assert_eq!(opened.helper().mode, Mode::Ro);
            assert_eq!(opened.helper().dest, Path::new(HELPER_INSIDE));
        })
        .unwrap();
    }
}
