//! `cargo xtask measure`: PSS and idle wakeups of a running process (or one we spawn), written as a JSON report and
//! compared to an earlier report. Exits 1 on a regression beyond 5 %.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use annall::{err_line, out_line};
use stofn::proc::{Command, Io};
use vag::{Report, pss_kib, wakeups};

/// How long a spawned command gets to start up and go idle before it is measured.
const SETTLE: Duration = Duration::from_secs(1);
/// How long the wakeups are counted.
const WINDOW: Duration = Duration::from_secs(2);
/// A metric that grows by more than this fraction against `--base` is a regression.
const TOLERANCE: f64 = 0.05;

struct Args {
    scenario: String,
    target: Target,
    out: PathBuf,
    base: Option<PathBuf>,
}

enum Target {
    Pid(u32),
    Spawn(Vec<String>),
}

fn invalid(what: &str) -> villa::Error {
    villa::Error::invalid(what)
}

fn parse(args: Vec<String>) -> villa::Result<Args> {
    let mut it = args.into_iter();
    let scenario = it
        .next()
        .filter(|s| !s.starts_with("--"))
        .ok_or_else(|| invalid("missing <scenario>"))?;
    let (mut pid, mut spawn, mut out, mut base) = (None, None, None, None);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--pid" => {
                pid = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| invalid("--pid needs a number"))?,
                )
            }
            // the command and its arguments are everything after --spawn, so it goes last
            "--spawn" => spawn = Some(it.by_ref().collect::<Vec<_>>()),
            "--out" => {
                out = Some(PathBuf::from(
                    it.next().ok_or_else(|| invalid("--out needs a path"))?,
                ))
            }
            "--base" => {
                base = Some(PathBuf::from(
                    it.next().ok_or_else(|| invalid("--base needs a path"))?,
                ))
            }
            other => return Err(villa::Error::invalid(format!("unknown flag `{other}`"))),
        }
    }
    let target = match (pid, spawn) {
        (Some(p), None) => Target::Pid(p),
        (None, Some(cmd)) if !cmd.is_empty() => Target::Spawn(cmd),
        _ => return Err(invalid("give exactly one of --pid PID or --spawn CMD")),
    };
    Ok(Args {
        scenario,
        target,
        out: out.ok_or_else(|| invalid("missing --out FILE"))?,
        base,
    })
}

/// The records scene's report, unless `--out` names another.
const RECORDS_BASELINE: &str = "crates/std/vag/baselines/records_org_scale.json";

/// This machine's name, as the kernel gives it.
fn hostname(b: &saman::Blocking) -> String {
    eitri::fs::read_to_string(b, "/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// `cargo xtask measure records_org_scale [--reps N] [--out FILE]`: ratatoskr's `records_org_scale` example (release)
/// on a generated tree shaped like the org folder, under `target/`; its medians become a report (a baseline the
/// bars are set from, not a bar).
fn records_org_scale(b: &saman::Blocking, args: &[String]) -> villa::Result<ExitCode> {
    let (mut reps, mut out) = ("5".to_string(), PathBuf::from(RECORDS_BASELINE));
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--reps" => {
                reps = it
                    .next()
                    .ok_or_else(|| invalid("--reps needs a number"))?
                    .clone()
            }
            "--out" => out = PathBuf::from(it.next().ok_or_else(|| invalid("--out needs a path"))?),
            other => return Err(villa::Error::invalid(format!("unknown flag `{other}`"))),
        }
    }
    let tree = PathBuf::from("target/records_org_scale");
    let json = PathBuf::from("target/records_org_scale.json");
    let cargo = stig::var("CARGO").unwrap_or_else(|| "cargo".to_string());
    let run = Command::new(cargo)
        .args([
            "run",
            "--release",
            "--locked",
            "-p",
            "ratatoskr",
            "--example",
            "records_org_scale",
            "--",
        ])
        .arg(&tree)
        .arg(&json)
        .arg(&reps)
        .output(b)
        .map_err(|e| villa::Error::io(format!("cannot start cargo: {e}")))?;
    if !run.status.success() {
        return Err(villa::Error::internal(format!(
            "records_org_scale: {}\n{}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        )));
    }
    let text = eitri::fs::read_to_string(b, &json)?;
    let metrics: BTreeMap<String, f64> = serde_json::from_str(&text)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", json.display())))?;
    let report = Report {
        name: "records_org_scale".to_string(),
        commit: git_commit(b),
        machine: hostname(b),
        metrics,
    };
    report
        .write_json(b, &out)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    out_line(&format!("{}: {:?}", report.name, report.metrics));
    Ok(ExitCode::SUCCESS)
}

/// A timing run's cores: when `DRGNX_PERF_ISLAND` names the island the hub gave it (the `Cpus_allowed_list` text of its
/// cores, such as `8-15`), the process must run on exactly those cores, else the numbers are another job's noise.
fn on_island(island: Option<&str>, allowed: &str) -> Result<(), String> {
    match island.map(str::trim).filter(|i| !i.is_empty()) {
        Some(i) if i != allowed.trim() => Err(format!(
            "DRGNX_PERF_ISLAND is {i} but this process may run on {}: a timing run takes the island's cores and no others",
            allowed.trim()
        )),
        _ => Ok(()),
    }
}

/// The cores this process may run on, as `Cpus_allowed_list` in `/proc/self/status` says.
fn cpus_allowed(b: &saman::Blocking) -> String {
    eitri::fs::read_sys_to_string(b, "/proc", "/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

pub fn run(b: &saman::Blocking, args: Vec<String>) -> villa::Result<ExitCode> {
    let (island, cpus) = (stig::var("DRGNX_PERF_ISLAND"), cpus_allowed(b));
    on_island(island.as_deref(), &cpus).map_err(villa::Error::refused)?;
    // which cores the numbers are from: a report with no island is another job's noise
    out_line(&format!(
        "cores {cpus}, island {}",
        island.as_deref().unwrap_or("none")
    ));
    if args.first().map(String::as_str) == Some("records_org_scale") {
        return records_org_scale(b, &args[1..]);
    }
    let args = parse(args)?;
    let mut child: Option<stofn::proc::Child> = None;
    let pid = match &args.target {
        Target::Pid(pid) => *pid,
        Target::Spawn(cmd) => {
            let spawned = Command::new(&cmd[0])
                .args(&cmd[1..])
                .spawn(b, Io::Null, Io::Null, Io::Null)
                .map_err(|e| villa::Error::io(format!("cannot start `{}`: {e}", cmd[0])))?;
            let pid = spawned.id();
            child = Some(spawned);
            stund::sleep_blocking(SETTLE);
            pid
        }
    };
    let measured = measure(b, pid);
    if let Some(mut c) = child {
        // the measured child is ours to end; one that already exited is no failure of the measurement
        annall::done(c.kill(), "end the measured child");
        annall::done(c.wait(), "reap the measured child");
    }
    let (pss, w) = measured?;

    let report = Report {
        name: args.scenario,
        commit: git_commit(b),
        machine: hostname(b),
        metrics: BTreeMap::from([
            ("pss_kib".to_string(), pss as f64),
            (
                "wakeups_per_s".to_string(),
                w.total as f64 / WINDOW.as_secs_f64(),
            ),
        ]),
    };
    report
        .write_json(b, &args.out)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    out_line(&format!("{}: {:?}", report.name, report.metrics));
    for (comm, n) in w.per_thread.iter().filter(|(_, n)| *n > 0) {
        out_line(&format!("  {n:>6} switches  {comm}"));
    }

    let Some(base_path) = args.base else {
        return Ok(ExitCode::SUCCESS);
    };
    let base =
        Report::read_json(b, &base_path).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let regressions = report.compare(&base, TOLERANCE);
    for r in &regressions {
        err_line(&format!("regression: {r}"));
    }
    Ok(if regressions.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn measure(b: &saman::Blocking, pid: u32) -> villa::Result<(u64, vag::ThreadWakeups)> {
    let pss = pss_kib(b, pid).map_err(|e| villa::Error::io(e.to_string()))?;
    let w = wakeups(b, pid, WINDOW).map_err(|e| villa::Error::io(e.to_string()))?;
    Ok((pss, w))
}

fn git_commit(b: &saman::Blocking) -> String {
    Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output(b)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::on_island;

    /// [D] pure
    #[test]
    fn measure_refuses_off_the_island() {
        // on the island's cores, or no island named: it runs
        assert!(on_island(Some("8-15"), "8-15").is_ok());
        assert!(on_island(Some("8-15"), "8-15\n").is_ok());
        assert!(on_island(None, "0-15").is_ok());
        assert!(on_island(Some(""), "0-15").is_ok());
        // any other cores: refused, saying both
        let e = on_island(Some("8-15"), "0-15").unwrap_err();
        assert!(e.contains("8-15") && e.contains("0-15"), "{e}");
        assert!(on_island(Some("8-15"), "").is_err());
    }
}
