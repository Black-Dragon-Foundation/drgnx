//! A job attempt as a transient user service in its job slice (`systemd-run --user`). The service outlives whoever
//! started it (the runner's `serve`, a link that dropped), writes its output to the attempt's log
//! itself, and is collected when it ends.

use super::run;
use std::collections::BTreeSet;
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

/// How long after a job's time box something else than the box's owner ends the job, seconds: the owner ends it first and
/// writes the verdict.
pub const UNIT_SLACK_S: u64 = 60;

/// One attempt to start. It has no time limit here: job-exec alone owns the job's time, because only it knows how long the job
/// was paused. systemd counts that time as run time, and a reload of its manager forgets a limit that was made longer (the
/// desktop, 2026-12-28: a paused build was ended so).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitReq {
    /// The unit's name without `.service` (`drgnx-run-<id>-<attempt>`).
    pub unit: String,
    pub id: String,
    pub attempt: u32,
    /// The job's slice ([`super::slices::job_slice`]).
    pub slice: String,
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
            if is_up(s.trim()) {
                UnitState::Up
            } else {
                UnitState::Down
            }
        }
        Err(_) => UnitState::Unknown,
    }
}

/// Which of UNITS run, by one question for all of them: a `systemctl` for each unit is a process for each. None: the look
/// failed, and says nothing of any unit.
pub fn up_of(b: &saman::Blocking, units: &[&str]) -> Option<BTreeSet<String>> {
    if units.is_empty() {
        return Some(BTreeSet::new());
    }
    let mut args = vec!["is-active", "--"];
    args.extend(units);
    let out = run::systemctl(b, &args).ok()?;
    parse_active(units, &String::from_utf8_lossy(&out.stdout))
}

/// The answer TEXT of `systemctl is-active UNITS`: a line for each unit, in their order. Any other number of lines is no
/// answer (no user manager to ask).
fn parse_active(units: &[&str], text: &str) -> Option<BTreeSet<String>> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    (lines.len() == units.len()).then(|| {
        units
            .iter()
            .zip(lines)
            .filter(|(_, line)| is_up(line))
            .map(|(unit, _)| (*unit).to_string())
            .collect()
    })
}

/// Whether systemd's word for a unit's state is that it runs (or starts).
fn is_up(word: &str) -> bool {
    matches!(word, "active" | "activating" | "reloading")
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

    /// [D] One answer for many units: a line for each, in their order; another number of lines says nothing.
    #[test]
    fn one_answer_says_which_of_many_units_run() {
        let units = ["a.service", "b.service", "c.service", "d.service"];
        let up = parse_active(&units, "active\ninactive\nactivating\nfailed\n").unwrap();
        assert_eq!(
            up.into_iter().collect::<Vec<_>>(),
            ["a.service", "c.service"]
        );
        assert_eq!(parse_active(&units, ""), None, "no manager answered");
        assert_eq!(parse_active(&units, "active\n"), None);
    }

    /// [D] The unit's properties: its slice, job-exec's OOM score, the kill policy, no swap for a keyed job, the log and no
    /// time limit; the command after `--`. A job with no keys may swap (approved by the user 2026-12-21).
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
            "StandardOutput=append:/r/jobs/a3f.1/a3f.1.log",
            "StandardError=append:/r/jobs/a3f.1/a3f.1.log",
            "--setenv=DRGNX_JOB=a3f",
        ] {
            assert!(a.iter().any(|s| s == want), "{want}: {a:?}");
        }
        // systemd counts the time that a job is paused, and forgets a longer limit at its reload: it gets none
        for no in ["RuntimeMaxSec", "NotifyAccess"] {
            assert!(!a.iter().any(|s| s.starts_with(no)), "{no}: {a:?}");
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
