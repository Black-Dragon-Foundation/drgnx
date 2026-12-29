//! Running a tool a runner asks (systemctl, podman, git, loginctl, id): stdin closed, output captured, a time limit,
//! and an environment of its own, through `draugr`.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::Duration;

/// What a tool printed and how it ended: draugr's, the one `Output`.
pub use draugr::Output;

/// The variables a tool is given from the runner's own environment: where to find programs and the user's session
/// bus and runtime folder (`systemctl --user`, rootless podman), and the locale.
const PASSED: [&str; 8] = [
    "PATH",
    stig::HOME_VAR,
    stig::SYSTEM_RUNTIME_VAR,
    "DBUS_SESSION_BUS_ADDRESS",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
];

/// The environment of a tool: [`PASSED`] and the locale from this process's, then ENV.
pub fn tool_env(b: &saman::Blocking, env: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let set: Vec<(&str, &OsStr)> = env.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
    tool_env_os(b, &set)
}

/// [`tool_env`] with values that are not text (paths). A runner started over a link with no PAM session (Tailscale's
/// SSH) has no runtime folder or bus: the user's systemd ones are given where they exist ([`stig::Env::user_session`]),
/// so `systemctl --user` and rootless podman reach the user's manager; ENV still wins.
pub fn tool_env_os(b: &saman::Blocking, env: &[(&str, &OsStr)]) -> Vec<(OsString, OsString)> {
    let session = stig::Env::process().user_session(|p| eitri::fs::present(b, p));
    let mut all: Vec<(&str, &OsStr)> = session
        .iter()
        .map(|(k, v)| (*k, OsStr::new(v.as_str())))
        .collect();
    all.extend_from_slice(env);
    draugr::env::build(&PASSED, &["LC_"], &all)
}

/// A [`draugr::Spec`] for PROGRAM ARGS with ENV added to [`tool_env`] and stdin closed.
pub fn spec<S: AsRef<OsStr>>(
    b: &saman::Blocking,
    program: &Path,
    args: &[S],
    env: &[(&str, &str)],
) -> draugr::Spec {
    draugr::Spec {
        program: program.to_path_buf(),
        args: args.iter().map(|a| a.as_ref().to_os_string()).collect(),
        env: tool_env(b, env),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

/// Runs PROGRAM ARGS with ENV added; kills it and says so when it makes no progress for LIMIT. The error names the
/// program. A call on a control-plane thread is said with the caller's line (`saman::plane::check`), here and in the
/// functions that only add arguments to it.
#[track_caller]
pub fn limited<S: AsRef<OsStr>>(
    b: &saman::Blocking,
    program: &Path,
    args: &[S],
    env: &[(&str, &str)],
    limit: Duration,
) -> villa::Result<Output> {
    limited_in(b, program, args, env, None, limit)
}

/// [`limited`] run in the folder CWD (none: the runner's own): the spawn's own folder, so the runner never changes its
/// process-wide one.
#[track_caller]
pub fn limited_in<S: AsRef<OsStr>>(
    b: &saman::Blocking,
    program: &Path,
    args: &[S],
    env: &[(&str, &str)],
    cwd: Option<&Path>,
    limit: Duration,
) -> villa::Result<Output> {
    let name = program.display().to_string();
    // the runner never raises privilege and never runs a balance: it tells the user the command instead
    let base = program.file_name().and_then(OsStr::to_str).unwrap_or("");
    let words = std::iter::once(base).chain(args.iter().filter_map(|a| a.as_ref().to_str()));
    if let Some(w) = words
        .into_iter()
        .find(|w| matches!(*w, "sudo" | "doas" | "pkexec" | "balance"))
    {
        return Err(villa::Error::new(
            villa::Kind::Refused,
            format!("{name}: `{w}` is never run by the runner"),
        ));
    }
    // LIMIT is how long the tool may make no progress (no CPU, no bytes read or written): a tool that works on a loaded
    // machine is never failed for being slow, one that hangs is killed in one window
    let mut spec = spec(b, program, args, env);
    spec.cwd = cwd.map(Path::to_path_buf);
    match draugr::run::run_supervised(b, spec, limit) {
        Ok(o) => Ok(o),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(villa::Error::timeout(format!(
            "{name} made no progress for {}s",
            limit.as_secs()
        ))
        .with_source(e)),
        Err(e) => Err(villa::Error::from(e).with_detail(format!("running {name}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(b: &saman::Blocking, extra: &[(&str, &str)]) -> String {
        let out = limited(
            b,
            Path::new("/usr/bin/env"),
            &[] as &[&str],
            extra,
            Duration::from_secs(30),
        )
        .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// [D] A tool is given the passed variables, the locale and what the caller sets; any other variable of the runner's
    /// (a key's, a token's) never reaches it.
    #[test]
    fn a_variable_outside_the_passed_list_never_reaches_a_tool() {
        // the runner's own variables are the environment of a child of this binary (a process never changes its own)
        if stig::var_os("OPENROUTER_API_KEY").is_none() {
            let run = raun::proc::rerun_test(
                "tool::tests::a_variable_outside_the_passed_list_never_reaches_a_tool",
                false,
                &[
                    ("OPENROUTER_API_KEY", std::ffi::OsStr::new("canary-secret")),
                    ("LC_ALL", std::ffi::OsStr::new("C.UTF-8")),
                ],
            )
            .unwrap();
            assert!(
                run.status.success(),
                "the test failed in its child:\n{}",
                run.output
            );
            return;
        }
        saman::entry(|b| {
            let seen = env_of(b, &[("SLEIPNIR_TOOL_SET", "set")]);
            assert!(!seen.contains("canary-secret"), "{seen}");
            assert!(seen.lines().any(|l| l.starts_with("PATH=")), "{seen}");
            assert!(seen.contains("LC_ALL=C.UTF-8"), "{seen}");
            assert!(seen.contains("SLEIPNIR_TOOL_SET=set"), "{seen}");
        })
        .unwrap();
    }

    /// [D] The runner never runs a root command: a tool run with `sudo`, `doas`, `pkexec` or a `balance` word anywhere
    /// in its argv is refused before it starts (a notice gives the user the command; the user runs it).
    #[test]
    fn no_argv_the_runner_builds_holds_sudo_or_balance() {
        saman::entry(|b| {
            let run = |program: &str, args: &[&str]| {
                limited(b, Path::new(program), args, &[], Duration::from_secs(5))
            };
            for (program, args) in [
                ("sudo", vec!["true"]),
                ("/usr/bin/sudo", vec!["-n", "true"]),
                ("doas", vec!["true"]),
                ("pkexec", vec!["true"]),
                ("btrfs", vec!["balance", "start", "-dusage=50", "/"]),
                ("true", vec!["sudo"]),
            ] {
                let e = run(program, &args).unwrap_err();
                assert_eq!(e.kind(), villa::Kind::Refused, "{program} {args:?}: {e:?}");
            }
            assert!(run("/usr/bin/true", &[]).unwrap().status.success());
        })
        .unwrap();
    }

    /// [D] (the proof run ipf11: a healthy podman took longer than the fixed 60 s under load and the attempt could not
    /// start) The limit of a tool is how long it may make no progress: a tool that works for many times its limit is not
    /// killed, one that stops is, in one window, and the error says it made no progress.
    #[test]
    fn a_slow_tool_that_works_outlives_its_limit_and_one_that_hangs_does_not() {
        saman::entry(|b| {
            // the work lasts three limits or more by the clock, and the limit is longer than a full machine keeps a
            // process off its cores
            let works = "end=$(($(date +%s)+4)); while [ $(date +%s) -lt $end ]; do i=0; \
                         while [ $i -lt 20000 ]; do i=$((i+1)); done; done; echo done";
            let out = limited(
                b,
                Path::new("/bin/sh"),
                &["-c", works],
                &[],
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
            let e = limited(
                b,
                Path::new("/bin/sh"),
                &["-c", "sleep 600"],
                &[],
                Duration::from_millis(300),
            )
            .unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
            assert!(e.to_string().contains("no progress"), "{e}");
        })
        .unwrap();
    }

    /// [D] A tool that outlives its limit is killed with everything it started, and the error says it timed out.
    #[test]
    fn a_tool_over_its_limit_is_killed_with_its_whole_group() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let pid_file = d.path().join("grandchild.pid");
            let script = format!("sleep 600 & echo $! > {}; wait", pid_file.display());
            let e = limited(
                b,
                Path::new("/bin/sh"),
                &["-c", script.as_str()],
                &[],
                Duration::from_millis(500),
            )
            .unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
            let pid: i32 =
                eitri::read_string(b, std::path::Path::new(&pid_file), eitri::SMALL_FILE)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
            skuld::wait_until("the grandchild is gone", 30, || {
                (!draugr::alive(pid)).then_some(())
            });
        })
        .unwrap();
    }
}
