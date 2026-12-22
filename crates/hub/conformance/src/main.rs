//! domr: runs scenario files (docs/develop/runtime.md) against a hub binary, each in fresh temporary roots.
//!
//! `domr --hub-bin PATH --scenarios DIR [--only GLOB] [--only-tag TAG] [--require-all] [--perf OUT.json]`, and the helper
//! `domr connect-as --socket PATH` (the connection of another uid, relayed over stdio).

mod container_escape;
mod evidence;
mod exec;
mod http;
mod hub;
mod matcher;
mod report;
mod scenario;
mod shard;
mod wait;
mod watchdog;

use annall::{err_line, out_line};
use report::{Outcome, Report};
use scenario::{Gate, Host};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use stofn::proc::Command;

const USAGE: &str = "usage: domr --hub-bin PATH --scenarios DIR [--only GLOB] [--only-tag TAG] [--require-all]\n\
    \x20      [--perf OUT.json] [--shard K/N] [--timings FILE.json]\n\
    \x20      domr connect-as --socket PATH";

struct Args {
    hub_bin: PathBuf,
    scenarios: PathBuf,
    /// Every `--only GLOB` (or `--only=GLOB`): a row runs when any of them matches its name.
    only: Vec<String>,
    only_tag: Option<String>,
    require_all: bool,
    perf: Option<PathBuf>,
    /// `--shard K/N`: of the rows the other filters select, in path order, the Kth of every N (1-based K).
    shard: Option<(usize, usize)>,
    /// `--timings FILE`: a `--perf` file of an earlier run; with `--shard` the shards are balanced by its row times.
    timings: Option<PathBuf>,
}

/// `K/N` with 1 <= K <= N.
fn parse_shard(v: &str) -> Result<(usize, usize), String> {
    let bad = || format!("--shard {v}: K/N with 1 <= K <= N");
    let (k, n) = v.split_once('/').ok_or_else(bad)?;
    let (k, n): (usize, usize) = (k.parse().map_err(|_| bad())?, n.parse().map_err(|_| bad())?);
    if k == 0 || k > n {
        return Err(bad());
    }
    Ok((k, n))
}

fn parse_args(b: &saman::Blocking, argv: &[String]) -> Result<Args, String> {
    let (mut hub_bin, mut scenarios, mut only_tag, mut perf) = (None, None, None, None);
    let mut only: Vec<String> = Vec::new();
    let mut require_all = false;
    let mut shard = None;
    let mut timings = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--hub-bin" => hub_bin = Some(PathBuf::from(value("--hub-bin")?)),
            "--scenarios" => scenarios = Some(PathBuf::from(value("--scenarios")?)),
            "--only" => only.push(value("--only")?),
            "--only-tag" => only_tag = Some(value("--only-tag")?),
            "--perf" => perf = Some(PathBuf::from(value("--perf")?)),
            "--require-all" => require_all = true,
            "--shard" => shard = Some(parse_shard(&value("--shard")?)?),
            "--timings" => timings = Some(PathBuf::from(value("--timings")?)),
            other => match other.strip_prefix("--only=") {
                Some(glob) => only.push(glob.to_owned()),
                None => return Err(format!("unknown argument {other}")),
            },
        }
    }
    // hubs run with their root as the working directory: paths must not be relative to this one
    let absolute = |p: PathBuf| eitri::fs::canonicalize(b, &p).unwrap_or(p);
    Ok(Args {
        hub_bin: absolute(hub_bin.ok_or("--hub-bin is required")?),
        scenarios: scenarios.ok_or("--scenarios is required")?,
        only,
        only_tag,
        require_all,
        perf,
        shard,
        timings,
    })
}

/// Does the binary say `"test_hooks": true` in `version --json`?
fn test_hooks(b: &saman::Blocking, bin: &std::path::Path) -> bool {
    Command::new(bin)
        .args(["version", "--json"])
        .output(b)
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .is_some_and(|v| v["test_hooks"] == true)
}

/// Why a `real-sandbox` row cannot run against `bin`: a test-hooks hub starts its sessions unsandboxed, and a hub
/// whose `sandbox check --json` does not say `ok` has no sandbox here.  `None`: it can.
fn no_real_sandbox(b: &saman::Blocking, bin: &std::path::Path) -> Option<String> {
    if test_hooks(b, bin) {
        return Some("the hub binary has test-hooks: its sessions start unsandboxed".into());
    }
    let out = Command::new(bin)
        .args(["sandbox", "check", "--json"])
        .output(b);
    let check = out
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok());
    match check {
        Some(c) if c["ok"] == true => None,
        Some(c) => Some(format!(
            "no sandbox here: {}",
            c["reason"].as_str().unwrap_or("the check failed")
        )),
        None => Some("no sandbox here: `sandbox check --json` gave no answer".into()),
    }
}

/// The JSON `bin ARGS` prints, run in a fresh root (nothing of `~` is read).
fn hub_json(
    b: &saman::Blocking,
    bin: &std::path::Path,
    args: &[&str],
) -> Option<serde_json::Value> {
    let root = hub::Root::new(b).ok()?;
    let out = Command::new(bin)
        .args(args)
        .env_clear()
        .envs(root.base_env(b, vec![]))
        .output(b)
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

/// Why the hub `bin` gives sessions no browser here, for a `chromium` row: its kernel's Landlock ABI (from its
/// `sandbox check`) is below the browser's 9, or it resolves no Chromium (`browser list`).  `None`: it does.
fn no_browser(b: &saman::Blocking, bin: &std::path::Path) -> Option<String> {
    let abi = hub_json(b, bin, &["sandbox", "check", "--json"])
        .and_then(|c| c["landlock_abi"].as_u64())
        .unwrap_or(0);
    if abi < 9 {
        return Some(format!(
            "Landlock ABI {abi} is below 9: the hub gives sessions no browser here"
        ));
    }
    match hub_json(b, bin, &["browser", "list", "--json"]) {
        Some(l) if !l["browser"].is_null() => None,
        Some(l) => Some(format!(
            "no Chromium for sessions here: {}",
            l["fix"].as_str().unwrap_or("`browser list` found none")
        )),
        None => Some("no Chromium for sessions here: `browser list --json` gave no answer".into()),
    }
}

/// Why `ratatoskr-mock cdp-drive` cannot run Playwright MCP here: no `node` on the PATH, or no Playwright MCP in
/// `/opt/pw-mcp` (the browser test image's).  `None`: it can.
fn no_playwright(b: &saman::Blocking) -> Option<String> {
    let node = stig::Env::process().find_program(b, "node").is_some();
    let cli = std::path::Path::new("/opt/pw-mcp/node_modules/@playwright/mcp/cli.js");
    match (node, eitri::fs::is_file(b, cli)) {
        (false, _) => Some("needs node on the PATH (the browser test image)".into()),
        (_, false) => Some(format!(
            "needs Playwright MCP at {} (the browser test image)",
            cli.display()
        )),
        _ => None,
    }
}

fn connect_as(b2: &saman::Blocking, argv: &[String]) -> Result<(), String> {
    let path = match argv {
        [flag, p] if flag == "--socket" => p,
        _ => return Err("connect-as --socket PATH".into()),
    };
    let sock = eitri::socket::connect_unix(b2, path)
        .map_err(|e| format!("cannot connect to {path}: {e}"))?;
    let mut to_hub = sock.try_clone().map_err(|e| e.to_string())?;
    // detached: it ends with stdin
    saman::spawn_thread("domr-relay", move |_b| {
        let mut buf = [0u8; 8192];
        let mut stdin = std::io::stdin();
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || to_hub.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        // the hub may have closed first
        annall::done(
            to_hub.shutdown(std::net::Shutdown::Write),
            "close the relay's write side",
        );
    })
    .map_err(|e| e.to_string())?;
    let mut from_hub = sock;
    let mut out = annall::raw_out();
    let mut buf = [0u8; 8192];
    while let Ok(n) = from_hub.read(&mut buf) {
        if n == 0 || out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
            break;
        }
    }
    Ok(())
}

/// A row runs when no `--only` was given, or any of the globs matches its name.
fn selected_by(only: &[String], name: &str) -> bool {
    only.is_empty() || only.iter().any(|g| scenario::glob(g, name))
}

/// A run that selected no row.
#[derive(Debug, PartialEq, Eq)]
enum Empty {
    /// A selector was given and no row matches it: a note and exit 0. A check gives the same selector to every shard, and
    /// most shards own no row of it; the check judges the sum over its shards (a selector that no shard matches fails
    /// there, with "no row matches GLOB"), never one shard (proof ipf13, F14).
    NoMatch(String),
    /// No selector, and no row at all: refused, exit 2. A gate that ran 0 rows proves nothing (2026-12-08).
    Refused(String),
}

/// What a run that selected `selected` rows is when that is none (None: it selected a row).
fn empty_selection(only: &[String], only_tag: Option<&str>, selected: usize) -> Option<Empty> {
    if selected > 0 {
        return None;
    }
    if only.is_empty() && only_tag.is_none() {
        return Some(Empty::Refused(
            "no scenario found: a run of 0 rows proves nothing (check the scenarios folder)".into(),
        ));
    }
    let mut filters: Vec<String> = only.iter().map(|g| format!("--only {g}")).collect();
    filters.extend(only_tag.map(|t| format!("--only-tag {t}")));
    Some(Empty::NoMatch(format!(
        "no row matches {}",
        filters.join(" ")
    )))
}

fn main() -> ExitCode {
    match saman::entry(run) {
        Ok(code) => code,
        Err(e) => {
            err_line(&format!("domr: {e}"));
            ExitCode::from(2)
        }
    }
}

/// The run, on the main thread's token.
fn run(b: &saman::Blocking) -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().is_some_and(|a| a == "connect-as") {
        return match connect_as(b, &argv[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                err_line(&format!("connect-as: {e}"));
                ExitCode::from(2)
            }
        };
    }
    // an outside agent's identity is its bridge's parent process, and an orphan's is refused (`sessions::outside`):
    // the harness plays the bridge, so straight under a container's init (`podman run --init … sh -c '… && domr …'`) its
    // parent is PID 1 and `mcp/an-outside-bridge-is-ext-and-unverified` is refused there only. Then it runs as its own
    // child, whose parent is this one, as under a desktop's or CI's shell.
    if std::os::unix::process::parent_id() == 1 {
        let status = std::env::current_exe().and_then(|me| Command::new(me).args(&argv).status(b));
        return match status {
            Ok(s) => ExitCode::from(s.code().map_or(1, |c| u8::try_from(c).unwrap_or(1))),
            Err(e) => {
                err_line(&format!("domr: cannot run as its own child: {e}"));
                ExitCode::from(2)
            }
        };
    }
    let args = match parse_args(b, &argv) {
        Ok(a) => a,
        Err(e) => {
            err_line(&format!("domr: {e}\n{USAGE}"));
            return ExitCode::from(2);
        }
    };
    let scenarios = match scenario::load_dir(b, &args.scenarios) {
        Ok(s) => s,
        Err(e) => {
            err_line(&format!("domr: {e}"));
            return ExitCode::from(2);
        }
    };
    let hooks_needed = scenarios
        .iter()
        .any(|s| s.requires.iter().any(|t| t == "test-hooks"));
    // a tag's probe runs only when a row this run selects needs it
    let selected_need = |tag: &str| {
        scenarios
            .iter()
            .filter(|s| selected_by(&args.only, &s.name))
            .any(|s| s.requires.iter().any(|t| t == tag))
    };
    let on = |name: &str| stig::var(name).as_deref() == Some("1");
    let host = Host {
        sudo: scenarios
            .iter()
            .any(|s| s.requires.iter().any(|t| t == "sudo"))
            && scenario::sudo_available(b),
        linux: cfg!(target_os = "linux"),
        macos: cfg!(target_os = "macos"),
        test_hooks: hooks_needed && test_hooks(b, &args.hub_bin),
        perf: args.perf.is_some(),
        podman: scenario::podman_available(b),
        no_rootless: selected_need("rootless")
            .then(|| scenario::no_rootless(b))
            .flatten(),
        user_t: scenario::selinux_user_t(b),
        ptrace_stays: scenario::ptrace_effective(b) && !scenario::setpriv_available(b),
        no_real_sandbox: selected_need("real-sandbox")
            .then(|| no_real_sandbox(b, &args.hub_bin))
            .flatten(),
        no_browser: selected_need("chromium")
            .then(|| no_browser(b, &args.hub_bin))
            .flatten(),
        no_playwright: selected_need("playwright-mcp")
            .then(|| no_playwright(b))
            .flatten(),
        browsers_required: on("DRGNX_TEST_REAL_BROWSER"),
        internet: on("DRGNX_TEST_INTERNET"),
    };
    let cfg = exec::Config {
        hub_bin: args.hub_bin.clone(),
        scenarios: eitri::fs::canonicalize(b, &args.scenarios)
            .unwrap_or_else(|_| args.scenarios.clone()),
        evidence: stig::var_os("DRGNX_CONFORMANCE_EVIDENCE").map_or_else(
            || PathBuf::from("target/conformance-evidence"),
            PathBuf::from,
        ),
        // a row past its bound is named and ends the run: the rows after it would run on a machine it still holds
        watch: match watchdog::spawn(|b, line| {
            out_line(&line);
            annall::end(b, 1)
        }) {
            Ok(w) => Some(w),
            Err(e) => {
                err_line(&format!("domr: no row watchdog: {e}"));
                return ExitCode::from(2);
            }
        },
    };
    let mut report = Report::default();
    let chosen: Vec<&scenario::Scenario> = scenarios
        .iter()
        .filter(|s| {
            selected_by(&args.only, &s.name)
                && !args
                    .only_tag
                    .as_deref()
                    .is_some_and(|t| !s.requires.iter().any(|r| r == t))
        })
        .collect();
    let selected = chosen.len();
    // a timings file is a balance hint: one that cannot be read gives no times, and the shards are the old ones
    let times = args
        .timings
        .as_ref()
        .and_then(|p| eitri::fs::read_to_string(b, p).ok())
        .map(|t| shard::parse_times(&t))
        .unwrap_or_default();
    let mine: Option<std::collections::BTreeSet<usize>> = args.shard.map(|(k, n)| {
        let names: Vec<&str> = chosen.iter().map(|s| s.name.as_str()).collect();
        shard::rows_of(&names, &times, k, n)
    });
    for (i, s) in chosen.iter().enumerate() {
        if mine.as_ref().is_some_and(|m| !m.contains(&i)) {
            continue;
        }
        let outcome = match scenario::gate(s, &host) {
            Gate::Skip { reason, excused } => Outcome::Skip { reason, excused },
            Gate::Run => {
                let began = stund::Instant::now();
                let tell = |note| {
                    if let Some(w) = &cfg.watch {
                        drop(w.send(note));
                    }
                };
                tell(watchdog::Note::Row {
                    name: s.name.clone(),
                    bound: std::time::Duration::from_secs(s.bound_s),
                });
                let ran = exec::run_scenario(b, &cfg, s, &mut report.perf);
                tell(watchdog::Note::Done);
                report
                    .timed
                    .push((s.name.clone(), began.elapsed().as_secs_f64() * 1000.0));
                report::judge(ran, s.pending.as_deref())
            }
        };
        report.add(&s.name, &outcome);
        // out_line flushes each line already
    }
    out_line(&report.summary());
    let label = args
        .shard
        .map_or_else(|| "all".to_string(), |(k, n)| format!("{k}/{n}"));
    out_line(&report.shard_line(&label));
    for line in report.slowest_lines(20) {
        out_line(&line);
    }
    match empty_selection(&args.only, args.only_tag.as_deref(), selected) {
        Some(Empty::Refused(why)) => {
            err_line(&format!("domr: {why}"));
            return ExitCode::from(2);
        }
        Some(Empty::NoMatch(note)) => out_line(&format!("domr: {note}")),
        None => {}
    }
    if let Some(path) = &args.perf
        && let Err(e) = report.write_perf(b, path)
    {
        err_line(&format!("domr: {e}"));
        return ExitCode::from(2);
    }
    ExitCode::from(report.exit_code(args.require_all) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(a: &[&str]) -> Vec<String> {
        a.iter().map(ToString::to_string).collect()
    }

    /// [D] the stage's selector gives one `--only=GLOB` item a unit (`args:--only={name}/*`), and a run of several units
    /// gives several: all of them select, in either spelling.
    #[test]
    fn only_takes_the_equals_form_and_may_repeat() {
        saman::entry(|b| {
            let a = parse_args(
                b,
                &words(&[
                    "--hub-bin",
                    "/bin/true",
                    "--scenarios",
                    "/tmp",
                    "--only=records/*",
                    "--only",
                    "hooks/*",
                ]),
            )
            .unwrap_or_else(|e| panic!("refused: {e}"));
            assert_eq!(a.only, ["records/*", "hooks/*"]);
            assert!(selected_by(&a.only, "hooks/x"));
            assert!(selected_by(&a.only, "records/y"));
            assert!(!selected_by(&a.only, "mcp/z"));
            assert!(selected_by(&[], "mcp/z"));
        })
        .unwrap();
    }

    /// [D] A filter that selects no row is a note that names it, and the run ends 0: a check gives one selector to every
    /// shard, and the shards that own no row of it have nothing to run (the check fails when no shard has, F14). A run
    /// with no filter that finds no row at all is still refused (a gate that ran 0 rows proved nothing, 2026-12-08).
    #[test]
    fn a_filter_that_selects_no_row_is_a_note_and_no_filter_with_no_row_is_refused() {
        let Some(Empty::NoMatch(note)) = empty_selection(&words(&["runners-artifacts/*"]), None, 0)
        else {
            panic!("an --only that selects no row is a note");
        };
        assert!(
            note.contains("no row matches") && note.contains("runners-artifacts/*"),
            "{note}"
        );
        let Some(Empty::NoMatch(note)) = empty_selection(&[], Some("sudo"), 0) else {
            panic!("an --only-tag that selects no row is a note");
        };
        assert!(note.contains("sudo"), "{note}");
        assert_eq!(empty_selection(&words(&["mcp/*"]), None, 3), None);
        assert!(matches!(
            empty_selection(&[], None, 0),
            Some(Empty::Refused(_))
        ));
        assert_eq!(empty_selection(&[], None, 5), None);
    }

    #[test]
    fn a_shard_is_k_of_n() {
        assert_eq!(parse_shard("1/2"), Ok((1, 2)));
        assert_eq!(parse_shard("3/3"), Ok((3, 3)));
        for bad in ["0/2", "3/2", "1", "a/2", "1/0", "-1/2"] {
            assert!(parse_shard(bad).is_err(), "--shard {bad} is an error");
        }
    }
}
