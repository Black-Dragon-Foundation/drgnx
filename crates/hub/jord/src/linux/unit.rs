//! A job attempt as a transient user service in its job slice (`systemd-run --user`). The service outlives whoever
//! started it (the runner's `serve`, a link that dropped), writes its output to the attempt's log
//! itself, and is collected when it ends.

use super::run;
use std::path::PathBuf;

/// What a look at an attempt's unit found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitState {
    /// The unit runs (or starts).
    Up,
    /// The machine said the unit is not up.
    Down,
    /// The look failed (the tool did not start or did not answer in time): no word of the unit. Never "not up".
    Unknown,
}

/// job-exec's OOM score: still above every process of the user's, below the containers (1000), so in a job that runs
/// out of memory the kernel takes a container first and job-exec lives to write the verdict (at an equal score the kernel picks by size, and has taken job-exec first).
pub const JOB_EXEC_OOM_SCORE: u32 = 900;

/// A unit's `RuntimeMaxSec` past the job's timeout: job-exec's own timeout writes the verdict first.
pub const UNIT_SLACK_S: u64 = 60;

/// Tells systemd that this process's own unit may run FOR more, past its `RuntimeMaxSec` (`EXTEND_TIMEOUT_USEC`,
/// sd_notify(3)): frozen time is not run time. The unit has `NotifyAccess=main`, so only job-exec's word counts, and the
/// job never sees the socket (its environment is a list of names, `tool::tool_env`). With no socket nothing is sent.
pub fn extend(more: std::time::Duration) {
    let Some(at) = stig::var("NOTIFY_SOCKET").filter(|s| s.starts_with('/')) else {
        return;
    };
    let msg = extend_msg(more);
    let sent = std::os::unix::net::UnixDatagram::unbound()
        .and_then(|s| s.send_to(msg.as_bytes(), std::path::Path::new(&at)));
    if let Err(e) = sent {
        annall::eline!("sleipnir job-exec: systemd did not get {msg}: {e}");
    }
}

fn extend_msg(more: std::time::Duration) -> String {
    format!("EXTEND_TIMEOUT_USEC={}", more.as_micros())
}

/// One attempt to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitReq {
    /// The unit's name without `.service` (`drgnx-run-<id>-<attempt>`).
    pub unit: String,
    pub id: String,
    pub attempt: u32,
    /// The job's slice ([`super::slices::job_slice`]).
    pub slice: String,
    /// `RuntimeMaxSec`: systemd stops the attempt past it, whatever became of its starter.
    pub runtime_max_s: u64,
    /// The attempt's log: stdout and stderr appended.
    pub log: PathBuf,
    pub env: Vec<(String, String)>,
    pub argv: Vec<String>,
    /// A unit this one lives no longer than (`BindsTo=` and `After=`).
    pub binds_to: Option<String>,
    /// The job holds keys: its unit never swaps (`MemorySwapMax=0`), so its secrets never reach swap. Any other job may
    /// swap (approved by the user 2026-12-21).
    pub keyed: bool,
}

/// A unit or env name systemd reads as one word.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
}

/// The `systemd-run` arguments for R (without the program).
pub fn run_args(r: &UnitReq) -> villa::Result<Vec<String>> {
    if !plain(&r.unit) || !plain(&r.slice) || !r.slice.ends_with(".slice") {
        return Err(villa::Error::invalid(format!(
            "a unit and its slice are plain names: {:?} {:?}",
            r.unit, r.slice
        )));
    }
    let log = r
        .log
        .to_str()
        .filter(|l| r.log.is_absolute() && !l.contains(['\n', '\0', ' ']))
        .ok_or_else(|| {
            villa::Error::invalid(format!(
                "the attempt's log must be an absolute path without spaces: {}",
                r.log.display()
            ))
        })?;
    if r.argv.is_empty() {
        return Err(villa::Error::invalid("a unit needs a command"));
    }
    let mut a: Vec<String> = [
        "--user",
        "--no-ask-password",
        "--quiet",
        "--collect",
        &format!("--unit={}.service", r.unit),
        &format!("--slice={}", r.slice),
        "--property",
        &format!("OOMScoreAdjust={JOB_EXEC_OOM_SCORE}"),
        "--property",
        "OOMPolicy=kill",
        "--property",
        &format!("RuntimeMaxSec={}", r.runtime_max_s.max(1)),
        // job-exec moves that limit when its job was frozen ([`extend`])
        "--property",
        "NotifyAccess=main",
        "--property",
        &format!("StandardOutput=append:{log}"),
        "--property",
        &format!("StandardError=append:{log}"),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // a keyed job never swaps: its secrets never reach swap (job-exec checks it before the first key)
    if r.keyed {
        a.extend(["--property".into(), "MemorySwapMax=0".into()]);
    }
    if let Some(b) = &r.binds_to {
        if !plain(b) {
            return Err(villa::Error::invalid(format!(
                "BindsTo names a plain unit: {b:?}"
            )));
        }
        a.extend([
            "--property".into(),
            format!("BindsTo={b}"),
            "--property".into(),
            format!("After={b}"),
        ]);
    }
    for (k, v) in &r.env {
        if !plain(k) || k.contains(['.', '@', '-']) || v.contains(['\n', '\0']) {
            return Err(villa::Error::invalid(format!(
                "an environment entry systemd can't carry: {k:?}"
            )));
        }
        a.push(format!("--setenv={k}={v}"));
    }
    a.push("--".into());
    a.extend(r.argv.iter().cloned());
    Ok(a)
}

/// Starts R; the unit's name.
pub fn start(b: &saman::Blocking, r: &UnitReq) -> villa::Result<String> {
    let args = run_args(r)?;
    let out = run::limited(
        b,
        std::path::Path::new("systemd-run"),
        &args,
        &[],
        run::SYSTEMCTL_LIMIT,
    )?;
    if !out.status.success() {
        return Err(villa::Error::io(format!(
            "systemd-run {}: {}",
            r.unit,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(format!("{}.service", r.unit))
}

/// Stops UNIT (and with it the processes in it), without waiting.
pub fn stop(b: &saman::Blocking, unit: &str) -> villa::Result<()> {
    run::systemctl_ok(b, &["stop", "--no-block", unit]).map(|_| ())
}

/// Freezes UNIT (FROZEN) or lets it go on (the cgroup freezer: its processes stop, the unit and its memory stay). Asking
/// for the state it is in is no error.
pub fn freeze(b: &saman::Blocking, unit: &str, frozen: bool) -> villa::Result<()> {
    run::systemctl_ok(b, &[if frozen { "freeze" } else { "thaw" }, unit]).map(|_| ())
}

/// Whether UNIT is running (`active` or still starting).
pub fn active(b: &saman::Blocking, unit: &str) -> bool {
    state(b, unit) == UnitState::Up
}

/// What a look at UNIT found: its state, or that the look itself failed (never "not running" for a failed look).
pub fn state(b: &saman::Blocking, unit: &str) -> UnitState {
    match run::systemctl(b, &["is-active", unit]) {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout);
            if matches!(s.trim(), "active" | "activating" | "reloading") {
                UnitState::Up
            } else {
                UnitState::Down
            }
        }
        Err(_) => UnitState::Unknown,
    }
}

/// One unit as `systemctl list-units` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitStatus {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
}

/// Our units whose names start with PREFIX, loaded or not.
pub fn list(b: &saman::Blocking, prefix: &str) -> Vec<UnitStatus> {
    if !plain(prefix) {
        return vec![];
    }
    let pattern = format!("{prefix}*");
    let Ok(out) = run::systemctl(
        b,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--full",
            &pattern,
        ],
    ) else {
        return vec![];
    };
    parse_list(&String::from_utf8_lossy(&out.stdout))
}

/// `list-units --plain --no-legend` lines: UNIT LOAD ACTIVE SUB DESCRIPTION.
pub fn parse_list(text: &str) -> Vec<UnitStatus> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some(UnitStatus {
                unit: w.next()?.to_string(),
                load: w.next()?.to_string(),
                active: w.next()?.to_string(),
                sub: w.next()?.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> UnitReq {
        UnitReq {
            unit: "drgnx-run-a3f-1".into(),
            id: "a3f".into(),
            attempt: 1,
            slice: "drgnx-runner-work-a3f.slice".into(),
            runtime_max_s: 660,
            log: "/r/jobs/a3f.1/a3f.1.log".into(),
            env: vec![("DRGNX_JOB".into(), "a3f".into())],
            argv: vec![
                "/r/bin/sleipnir".into(),
                "job-exec".into(),
                "/r/jobs/a3f.1".into(),
            ],
            binds_to: None,
            keyed: true,
        }
    }

    /// [D] The unit's properties: its slice, job-exec's OOM score, the kill policy, no swap for a keyed job, the time
    /// limit and the log; the command after `--`. A job with no keys may swap (approved by the user 2026-12-21).
    #[test]
    fn a_unit_has_the_jobs_properties() {
        let free = run_args(&UnitReq {
            keyed: false,
            ..req()
        })
        .unwrap();
        assert!(
            !free.iter().any(|s| s.starts_with("MemorySwapMax")),
            "{free:?}"
        );
        let a = run_args(&req()).unwrap();
        for want in [
            "--unit=drgnx-run-a3f-1.service",
            "--slice=drgnx-runner-work-a3f.slice",
            "--collect",
            "OOMScoreAdjust=900",
            "OOMPolicy=kill",
            "MemorySwapMax=0",
            "RuntimeMaxSec=660",
            "NotifyAccess=main",
            "StandardOutput=append:/r/jobs/a3f.1/a3f.1.log",
            "StandardError=append:/r/jobs/a3f.1/a3f.1.log",
            "--setenv=DRGNX_JOB=a3f",
        ] {
            assert!(a.iter().any(|s| s == want), "{want}: {a:?}");
        }
        let dash = a.iter().position(|s| s == "--").unwrap();
        assert_eq!(
            a[dash + 1..],
            ["/r/bin/sleipnir", "job-exec", "/r/jobs/a3f.1"]
        );
        let b = run_args(&UnitReq {
            binds_to: Some("drgnx-run-a3f-1.service".into()),
            ..req()
        })
        .unwrap();
        assert!(
            b.windows(2)
                .any(|w| w == ["--property", "BindsTo=drgnx-run-a3f-1.service"])
        );
        for bad in [
            UnitReq {
                unit: "a b".into(),
                ..req()
            },
            UnitReq {
                slice: "x".into(),
                ..req()
            },
            UnitReq {
                log: "rel/log".into(),
                ..req()
            },
            UnitReq {
                argv: vec![],
                ..req()
            },
            UnitReq {
                env: vec![("A B".into(), "1".into())],
                ..req()
            },
            UnitReq {
                env: vec![("A".into(), "1\n2".into())],
                ..req()
            },
        ] {
            assert!(run_args(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_list(
                "drgnx-run-a3f-1.service loaded active running job a3f\nx.service not-found inactive dead x\n"
            ),
            [
                UnitStatus {
                    unit: "drgnx-run-a3f-1.service".into(),
                    load: "loaded".into(),
                    active: "active".into(),
                    sub: "running".into()
                },
                UnitStatus {
                    unit: "x.service".into(),
                    load: "not-found".into(),
                    active: "inactive".into(),
                    sub: "dead".into()
                },
            ]
        );
    }
}
