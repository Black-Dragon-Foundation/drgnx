//! A job's unit (Task 11): a `systemd-run --user` transient unit (MemoryMax from `agents-job-memory`, default 4G)
//! running the starter's Gleipnir spec on Linux, else its own session and process group; re-attached after a hub
//! restart by unit name, or pid and start time.
//!
//! The unit is a *scope* (`systemd-run --user --scope`): the command is exec'd in place, so it stays the hub's child
//! (the sandbox helper's status pipe reaches it) while systemd holds its memory cap.  A small shell wraps the
//! starter's command: it sends stdout and stderr to the job's log and writes the exit code to `exit` (through a rename,
//! so a half-written file is never read), which is what a hub that started later reads.

use draugr::Spec;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a job is, as the job store says (its `pending`, its process): built at each read ([`super::Inner::meta`]), kept
/// nowhere. Where it is, its priority and whether it waits are the store's too (`runners::job`).
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub id: String,
    pub session: Option<String>,
    pub kind: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub started: f64,
    /// The time box in seconds; none: the job has no time box (a user's server).
    pub timebox_s: Option<u64>,
    /// When the time box ends (seconds since the epoch); none: never.
    pub deadline: Option<f64>,
    pub unit: Option<String>,
    pub pid: Option<i32>,
    pub start_time: Option<u64>,
    /// The graph entity (`exec:…`), once recorded.
    pub entity: Option<String>,
    /// A container job's image name (`agents-container-images`).
    pub image: Option<String>,
    /// A user's job's name.
    pub name: Option<String>,
    /// A networked job's sidecar (its container name), written before the job starts: a restarted hub ends such a job
    /// rather than adopting it (it can't keep its relay).
    pub relay: Option<String>,
    /// A keyed job here: its key socket and its log's redactor are this hub's, so a restarted hub ends it rather than
    /// adopting it.
    pub keyed: bool,
}

/// The shell that wraps the command: `sh -c SCRIPT sh DIR PROGRAM ARGS…`.  It waits for the hub's line first ([`go`]);
/// the end of its input means that the hub is gone or gave the start up: it exits, and nothing of the job has run. With
/// the line, and before the command, it empties `held` ([`hold`]).
const SCRIPT: &str = r#"read -r p || exit 125; exec </dev/null; d=$1; shift; if [ -e "$d/held" ]; then : >"$d/held" || exit 125; fi; exec >"$d/log" 2>&1; "$@"; c=$?; echo "$c $p" > "$d/exit.tmp"; mv "$d/exit.tmp" "$d/exit"; exit "$c""#;

/// [`SCRIPT`] for a keyed job: its output stays on the stdout pipe the hub reads, redacted into the log by the hub
/// (`exec::keys`), never written by the shell.
const SCRIPT_TO_HUB: &str = r#"read -r p || exit 125; exec </dev/null; d=$1; shift; if [ -e "$d/held" ]; then : >"$d/held" || exit 125; fi; exec 2>&1; "$@"; c=$?; echo "$c $p" > "$d/exit.tmp"; mv "$d/exit.tmp" "$d/exit"; exit "$c""#;

/// Whether a user systemd answers here: its runtime dir exists and `systemd-run` is on the PATH.
pub fn systemd_user(b: &saman::Blocking) -> bool {
    let rt = stig::var_os(stig::SYSTEM_RUNTIME_VAR).map(PathBuf::from);
    rt.is_some_and(|d| eitri::fs::is_dir(b, d.join("systemd"))) && on_path(b, "systemd-run")
}

fn on_path(b: &saman::Blocking, program: &str) -> bool {
    find_on_path(b, program).is_some()
}

/// PROGRAM's file on the PATH.
pub fn find_on_path(b: &saman::Blocking, program: &str) -> Option<PathBuf> {
    stig::Env::process().find_program(b, program)
}

/// The unit's name for job ID.
pub fn unit_name(id: &str) -> String {
    format!("drgnx-exec-{id}")
}

/// The slice of job ID on this machine, `drgnx-job-<id>.slice` (its letters and digits): its scope and its containers
/// run in it, so its `memory.current` is the job's true use (design §0.3 R2).
pub fn job_slice_name(id: &str) -> String {
    let plain: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("drgnx-job-{plain}.slice")
}

/// The transient scope a job runs in.
#[derive(Clone, Copy, Debug)]
pub struct Scope<'a> {
    /// [`unit_name`].
    pub name: &'a str,
    /// Its `MemoryMax`.
    pub memory: &'a str,
    /// [`job_slice_name`].
    pub slice: &'a str,
    /// The job's time box; none: it has none.
    pub time_box: Option<Duration>,
}

/// How long after a job's time box what outlives the hub ends the job (its scope, its container): the hub's own timer
/// ends it first and writes the verdict.
pub const BOX_SLACK_S: u64 = jord::linux::unit::UNIT_SLACK_S;

/// The seconds after its start at which what outlives the hub ends a job with TIME_BOX ([`BOX_SLACK_S`]).
pub fn box_limit_s(time_box: Duration) -> u64 {
    time_box.as_secs_f64().ceil() as u64 + BOX_SLACK_S
}

/// Tells the wrapper of CHILD, which [`wrap`] made, to start its command. The hub does it when the job store holds the
/// process, so a job whose process no store holds has never run, on every system. The line is TOKEN ([`token`]), which
/// the wrapper writes beside the exit code: the exit file says whose it is ([`left_exit`]).
pub async fn go(child: &mut draugr::Child, token: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut line = child
        .take_stdin()
        .ok_or_else(|| std::io::Error::other("the job's wrapper has no input"))?;
    line.write_all(format!("{token}\n").as_bytes()).await
}

/// Says in DIR that the wrapper named by TOKEN ([`token`]) waits for its word: it empties the file when the word is
/// there, so a hub that did not see the start knows which of the two it was ([`never_went`]).
pub fn hold(b: &saman::Blocking, dir: &Path, token: &str) -> std::io::Result<()> {
    eitri::fs::write(b, dir.join("held"), token)
}

/// Whether the wrapper with the pid PID of START_TIME never had its word. No file, another wrapper's, or an older hub's
/// job (it wrote none) says no.
pub fn never_went(b: &saman::Blocking, dir: &Path, pid: i32, start_time: u64) -> bool {
    eitri::fs::read_to_string(b, dir.join("held")).is_ok_and(|t| t == token(pid, start_time))
}

/// The process PID that started at START_TIME, as its exit file names it.
pub fn token(pid: i32, start_time: u64) -> String {
    format!("{pid}.{start_time}")
}

/// Wrap INNER (the starter's launch, or the bare command) in the logging shell and, with `unit`, in that transient
/// scope.  The child leads a session of its own either way, and starts the command when it is told to ([`go`]).
/// NICE runs the command under `nice -n` (a scope takes no `Nice=`; the same line works with and without a unit).
pub fn wrap(
    inner: Spec,
    dir: &Path,
    unit: Option<Scope<'_>>,
    nice: Option<i8>,
    shell: &crate::shell_env::ShellEnv,
) -> Spec {
    wrap_with(SCRIPT, inner, dir, unit, nice, shell)
}

/// [`wrap`] for a keyed job: the command's output (stderr joined to stdout) goes to the child's stdout, for the hub to
/// redact into the log; the exit file is written as [`wrap`]'s is.
pub fn wrap_to_hub(
    inner: Spec,
    dir: &Path,
    unit: Option<Scope<'_>>,
    nice: Option<i8>,
    shell: &crate::shell_env::ShellEnv,
) -> Spec {
    wrap_with(SCRIPT_TO_HUB, inner, dir, unit, nice, shell)
}

fn wrap_with(
    script: &str,
    inner: Spec,
    dir: &Path,
    unit: Option<Scope<'_>>,
    nice: Option<i8>,
    shell: &crate::shell_env::ShellEnv,
) -> Spec {
    let mut args: Vec<OsString> = Vec::new();
    let program = match unit {
        Some(s) => {
            for a in [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--unit",
                s.name,
                &format!("--slice={}", s.slice),
                "-p",
                &format!("MemoryMax={}", s.memory),
            ] {
                args.push(a.into());
            }
            if let Some(t) = s.time_box {
                args.push("-p".into());
                args.push(format!("RuntimeMaxSec={}", box_limit_s(t)).into());
            }
            args.extend(["--", "sh"].map(OsString::from));
            PathBuf::from("systemd-run")
        }
        None => PathBuf::from("sh"),
    };
    args.push("-c".into());
    args.push(script.into());
    args.push("sh".into());
    args.push(dir.into());
    if let Some(n) = nice {
        args.push("nice".into());
        args.push("-n".into());
        args.push(n.to_string().into());
    }
    args.push(inner.program.into());
    args.extend(inner.args);
    let mut env = inner.env;
    if unit.is_some() {
        for k in [
            stig::SYSTEM_RUNTIME_VAR,
            "DBUS_SESSION_BUS_ADDRESS",
            "PATH",
            stig::HOME_VAR,
        ] {
            if !env.iter().any(|(n, _)| n == k)
                && let Some(v) = shell.var_os(k)
            {
                env.push((k.into(), v));
            }
        }
    }
    Spec {
        program,
        args,
        env,
        cwd: inner.cwd,
        // the pipe that the wrapper waits on ([`go`]); the command itself reads `/dev/null`
        stdin_null: false,
        pass_fds: inner.pass_fds,
        new_session: true,
    }
}

/// The most tasks a browser session's scope may hold: Chromium and a Node agent together pass 512 easily.
pub const SESSION_TASKS_MAX: u32 = 4096;

/// The scope's name for session SID.
pub fn session_unit_name(sid: &str) -> String {
    format!("drgnx-session-{sid}")
}

/// A browser session's launch SPEC (the sandbox's) in a transient scope of its own: `systemd-run --user --scope
/// --quiet --collect --unit drgnx-session-SID -p MemoryMax=MEMORY -p TasksMax=4096 -- PROGRAM ARGS…`, so the session
/// and its browser share one memory cap.  The scope runs the command in place: it stays the hub's child with the same
/// fds.  Its environment is the spec's with `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` (`systemd-run` reaches
/// the user manager through them; bwrap's `--clearenv` keeps them from the sandbox).  Use it only where
/// [`systemd_user`] holds.
pub fn session_scope(b: &saman::Blocking, spec: Spec, sid: &str, memory: &str) -> Spec {
    let unit = session_unit_name(sid);
    let mut args: Vec<OsString> = [
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--unit",
        unit.as_str(),
        "-p",
        &format!("MemoryMax={memory}"),
        "-p",
        &format!("TasksMax={SESSION_TASKS_MAX}"),
        "--",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(spec.program.into());
    args.extend(spec.args);
    let mut env = spec.env;
    for k in [stig::SYSTEM_RUNTIME_VAR, "DBUS_SESSION_BUS_ADDRESS"] {
        if !env.iter().any(|(n, _)| n == k)
            && let Some(v) = stig::var_os(k)
        {
            env.push((k.into(), v));
        }
    }
    Spec {
        program: find_on_path(b, "systemd-run").unwrap_or_else(|| PathBuf::from("systemd-run")),
        args,
        env,
        cwd: spec.cwd,
        stdin_null: spec.stdin_null,
        pass_fds: spec.pass_fds,
        new_session: spec.new_session,
    }
}

/// The process that leads job ID's scope, found by the scope's fixed name ([`unit_name`]) in the job's slice, with its
/// start time; none when the scope does not live (its cgroup goes with its last process) or no user systemd runs here.
#[cfg(target_os = "linux")]
pub fn scope_leader(b: &saman::Blocking, id: &str) -> Option<(i32, u64)> {
    if !systemd_user(b) {
        return None;
    }
    let scope =
        crate::runners::local::job_slice_dir(b, id).join(format!("{}.scope", unit_name(id)));
    leader_in(b, &scope)
}

/// See the Linux one: no scope elsewhere.
#[cfg(not(target_os = "linux"))]
pub fn scope_leader(_b: &saman::Blocking, _id: &str) -> Option<(i32, u64)> {
    None
}

/// The process of the cgroup folder DIR (its `cgroup.procs`) that started first, with its start time: a scope's
/// wrapper shell, which starts before everything it runs. None: no folder, or no process in it.
pub fn leader_in(b: &saman::Blocking, dir: &Path) -> Option<(i32, u64)> {
    let procs = eitri::read_string(b, &dir.join("cgroup.procs"), eitri::SMALL_FILE).ok()?;
    procs
        .split_whitespace()
        .filter_map(|p| p.parse::<i32>().ok())
        .filter_map(|p| draugr::start_time(b, p).ok().map(|t| (p, t)))
        .min_by_key(|&(_, t)| t)
}

/// Whether PID is still the process that started at START_TIME (a reused pid is not).
pub fn same_process(b: &saman::Blocking, pid: i32, start_time: u64) -> bool {
    draugr::alive(pid) && draugr::start_time(b, pid).is_ok_and(|t| t == start_time)
}

/// [`same_process`] from async code: the read runs on the FS class (a failed hand-off is "not the same").
pub async fn same_process_async(pid: i32, start_time: u64) -> bool {
    saman::blocking::FS
        .run("leidangr-same-process", move |b| {
            same_process(b, pid, start_time)
        })
        .await
        .unwrap_or(false)
}

/// Whether PID still runs as the process that started at START_TIME. A zombie does not run; [`same_process`] counts it,
/// for its group is still its own. A failed hand-off is "runs": nothing is taken as ended that may not be.
pub async fn runs_async(pid: i32, start_time: u64) -> bool {
    saman::blocking::FS
        .run("leidangr-runs", move |b| {
            draugr::running_start_time(b, pid) == Some(start_time)
        })
        .await
        .unwrap_or(true)
}

/// The exit code the wrapper wrote, if it got that far (`CODE TOKEN`; an older hub's wrapper wrote the code alone).
pub fn read_exit(b: &saman::Blocking, dir: &Path) -> Option<i32> {
    eitri::fs::read_to_string(b, dir.join("exit"))
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The exit code in DIR's exit file, when the file is whole and the wrapper with the pid PID of START_TIME wrote it: what
/// a hub that did not see the job end takes as its result. Any other file says nothing of the job.
pub fn left_exit(b: &saman::Blocking, dir: &Path, pid: i32, start_time: u64) -> Option<i32> {
    let text = eitri::fs::read_to_string(b, dir.join("exit")).ok()?;
    let (code, of) = text.strip_suffix('\n')?.split_once(' ')?;
    (of == token(pid, start_time))
        .then(|| code.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(args: &[&str]) -> Spec {
        Spec {
            program: "echo".into(),
            args: args.iter().map(OsString::from).collect(),
            env: vec![],
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        }
    }

    #[test]
    fn the_wrapper_keeps_the_command_and_names_the_scope() {
        let shell = crate::shell_env::ShellEnv::default();
        let s = wrap(bare(&["a"]), Path::new("/d"), None, None, &shell);
        assert_eq!(s.program, PathBuf::from("sh"));
        assert!(s.new_session);
        assert_eq!(s.args.last().unwrap(), "a");
        let s = wrap(
            bare(&["a"]),
            Path::new("/d"),
            Some(Scope {
                name: "drgnx-exec-x",
                memory: "4G",
                slice: "drgnx-job-x.slice",
                time_box: None,
            }),
            None,
            &shell,
        );
        assert_eq!(s.program, PathBuf::from("systemd-run"));
        let args: Vec<_> = s.args.iter().map(|a| a.to_string_lossy()).collect();
        assert!(args.contains(&"MemoryMax=4G".into()));
        assert!(args.contains(&"drgnx-exec-x".into()));
        // the scope runs in the job's slice, beside its containers (design §0.3 R2)
        assert!(
            args.contains(&"--slice=drgnx-job-x.slice".into()),
            "{args:?}"
        );
        assert_eq!(unit_name("x"), "drgnx-exec-x");
        assert_eq!(job_slice_name("x1a"), "drgnx-job-x1a.slice");
    }

    /// Nobody ends a job at its time box while no hub runs, so its scope does, a little later than the hub would; a job
    /// with no time box has no such end.
    #[test]
    fn a_scope_ends_by_itself_a_little_after_the_time_box() {
        let limits = |time_box: Option<Duration>| -> Vec<String> {
            let s = wrap(
                bare(&["a"]),
                Path::new("/d"),
                Some(Scope {
                    name: "drgnx-exec-x",
                    memory: "4G",
                    slice: "drgnx-job-x.slice",
                    time_box,
                }),
                None,
                &crate::shell_env::ShellEnv::default(),
            );
            let args: Vec<_> = s.args.iter().map(|a| a.to_string_lossy()).collect();
            // systemd-run's own words only
            let own = args.iter().position(|a| a == "--").unwrap();
            args[..own]
                .windows(2)
                .filter(|w| w[0] == "-p")
                .map(|w| w[1].to_string())
                .collect()
        };
        assert_eq!(
            limits(Some(Duration::from_secs(600))),
            ["MemoryMax=4G", "RuntimeMaxSec=660"]
        );
        assert_eq!(limits(None), ["MemoryMax=4G"]);
    }

    #[test]
    fn session_scope_argv() {
        saman::entry(|b| {
            let mut inner = bare(&["--die-with-parent", "x"]);
            inner.program = "/usr/bin/bwrap".into();
            inner.env = vec![("A".into(), "1".into())];
            inner.stdin_null = false;
            inner.pass_fds = vec![draugr::PassFd {
                fd: std::sync::Arc::new(std::os::fd::OwnedFd::from(
                    eitri::fs::open(b, "/dev/null").unwrap(),
                )),
                target: 5,
            }];
            let s = session_scope(b, inner, "S1", "4G");
            assert!(s.program.ends_with("systemd-run"), "{:?}", s.program);
            let args: Vec<String> = s
                .args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                args,
                [
                    "--user",
                    "--scope",
                    "--quiet",
                    "--collect",
                    "--unit",
                    "drgnx-session-S1",
                    "-p",
                    "MemoryMax=4G",
                    "-p",
                    "TasksMax=4096",
                    "--",
                    "/usr/bin/bwrap",
                    "--die-with-parent",
                    "x"
                ]
            );
            // the sandbox's own environment and fds, stdin as the session has it
            assert_eq!(s.env[0], ("A".into(), "1".into()));
            assert!(s.env.iter().all(|(k, _)| k == "A"
                || k == stig::SYSTEM_RUNTIME_VAR
                || k == "DBUS_SESSION_BUS_ADDRESS"));
            assert!(!s.stdin_null);
            assert_eq!(s.pass_fds.len(), 1);
            assert_eq!(s.pass_fds[0].target, 5);
        })
        .unwrap();
    }

    #[test]
    fn no_exit_file_is_no_exit() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert_eq!(read_exit(b, d.path()), None);
            eitri::fs::write(b, d.path().join("exit"), "3\n").unwrap();
            assert_eq!(read_exit(b, d.path()), Some(3));
        })
        .unwrap();
    }

    /// The wrapper had its word or not: only its own file that still holds its name says that it had not.
    #[test]
    fn a_held_wrapper_never_went() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert!(!never_went(b, d.path(), 7, 9), "an older hub's job");
            hold(b, d.path(), &token(7, 9)).unwrap();
            assert!(never_went(b, d.path(), 7, 9));
            assert!(!never_went(b, d.path(), 7, 10), "another wrapper's");
            eitri::fs::write(b, d.path().join("held"), "").unwrap();
            assert!(!never_went(b, d.path(), 7, 9), "it had its word");
        })
        .unwrap();
    }

    /// A hub that was not there when a job ended takes the job's own exit only: a file with no process in it (cut off,
    /// or an older wrapper's), with another one, or with no code is no exit.
    #[test]
    fn a_left_exit_is_its_own_process_s() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let of = |text: &str| {
                eitri::fs::write(b, d.path().join("exit"), text).unwrap();
                left_exit(b, d.path(), 42, 7)
            };
            let own = token(42, 7);
            assert_eq!(of(&format!("0 {own}\n")), Some(0));
            assert_eq!(of(&format!("3 {own}\n")), Some(3));
            for not in [
                String::new(),
                "0".into(),
                "0\n".into(),
                "0 42".into(),
                "0 42.\n".into(),
                format!("0 {}\n", token(42, 8)),
                format!("0 {}\n", token(41, 7)),
                format!(" {own}\n"),
            ] {
                assert_eq!(of(&not), None, "{not:?}");
            }
            // cut off inside the process: the whole line only
            let long = token(42, 77);
            assert_eq!(of(&format!("0 {}", &long[..long.len() - 1])), None);
            // the live hub reads the code of the same file
            assert_eq!(of(&format!("3 {own}\n")), Some(3));
            assert_eq!(read_exit(b, d.path()), Some(3));
        })
        .unwrap();
    }
}
