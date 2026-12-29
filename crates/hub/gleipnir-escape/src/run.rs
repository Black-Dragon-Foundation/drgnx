//! Running one row: needs and skips, the control run, `ratatoskr sandbox run`, the comparison (Task 14).
//!
//! The judging is in pure functions ([`judge_control`], [`judge_lines`], [`judge_run`], [`subset`], [`skip_reason`])
//! so it is tested without a sandbox. [`run_row`] is the glue: fixtures, the processes, the data the judges read.
//!
//! The rules (docs/develop/gleipnir.md, "Proving it"):
//! - only the reasons in [`Skip`] may skip a row. Anything else, a sandbox refusal among them, is a fail, so a
//!   regression that refuses every spec can never look green;
//! - the sandbox's own outcome is read from the `--result` file, never from the exit code (a child may exit 3);
//! - a canary's text anywhere in the output or the result file fails the row.

use crate::fixture::{Canary, Fixture};
use crate::row::{After, KillWho, Layer, Need, Platform, Raw, Row, Setup, TierName};
use crate::{ProbeLine, errno_from_name};
use draugr::StdChild as Child;
use saman::lock;
use serde_json::Value;
use std::fmt;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// The files `ratatoskr` and the probe live in.
#[derive(Debug, Clone)]
pub struct Opts {
    pub ratatoskr: PathBuf,
    pub probe: PathBuf,
}

/// What this machine is, found once.
#[derive(Debug, Clone)]
pub struct Host {
    pub in_container: bool,
    pub root: bool,
    pub landlock_abi: u8,
    pub x32: bool,
    /// `io_uring_setup` works for an unfiltered process here: a container's own seccomp (podman's default profile
    /// answers ENOSYS) or `kernel.io_uring_disabled` can say no, and then our filter's refusal cannot be told from it.
    pub host_open: bool,
}

/// The only reasons a row may be skipped (review B2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    InContainer,
    NeedsMacos,
    NeedsLinux,
    NeedsX86_64,
    X32Off,
    HostFilterBlocks,
    NeedsRoot,
    LandlockBelow { have: u8, need: u8 },
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skip::InContainer => f.write_str("inside a container"),
            Skip::NeedsMacos => f.write_str("needs macos"),
            Skip::NeedsLinux => f.write_str("needs linux"),
            Skip::NeedsX86_64 => f.write_str("needs x86_64"),
            Skip::X32Off => f.write_str("x32 is off"),
            Skip::HostFilterBlocks => {
                f.write_str("the host blocks io_uring, the keyring calls or vsock")
            }
            Skip::NeedsRoot => f.write_str("needs root"),
            Skip::LandlockBelow { have, need } => write!(f, "Landlock ABI {have} below {need}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    Skip(String),
}

// ---------------------------------------------------------------------------------------------------------------
// Skips

/// Why the row cannot run here, if it cannot. Anything not in [`Skip`] is no reason.
pub fn skip_reason(row: &Row, host: &Host) -> Option<Skip> {
    let linux = cfg!(target_os = "linux");
    let macos = cfg!(target_os = "macos");
    let needs = |n: Need| row.needs.contains(&n);
    if (row.platform() == Platform::Macos || needs(Need::Macos)) && !macos {
        return Some(Skip::NeedsMacos);
    }
    let linux_only = row.platform() == Platform::Linux
        || [
            Need::Linux,
            Need::Bwrap,
            Need::Reduced,
            Need::Landlock,
            Need::Seccomp,
            Need::Netns,
            Need::X32,
            Need::HostOpen,
            Need::Browser,
        ]
        .into_iter()
        .any(needs);
    if linux_only && !linux {
        return Some(Skip::NeedsLinux);
    }
    if (needs(Need::X86_64) || needs(Need::X32)) && std::env::consts::ARCH != "x86_64" {
        return Some(Skip::NeedsX86_64);
    }
    if needs(Need::X32) && !host.x32 {
        return Some(Skip::X32Off);
    }
    if needs(Need::HostOpen) && !host.host_open {
        return Some(Skip::HostFilterBlocks);
    }
    if needs(Need::Root) && !host.root {
        return Some(Skip::NeedsRoot);
    }
    if (needs(Need::Bwrap) || needs(Need::Netns)) && host.in_container {
        return Some(Skip::InContainer);
    }
    let landlock = if needs(Need::Browser) {
        Some(gleipnir::LANDLOCK_FLOOR_BROWSER)
    } else if needs(Need::Reduced) {
        Some(gleipnir::LANDLOCK_FLOOR_REDUCED)
    } else if needs(Need::Landlock) {
        Some(gleipnir::LANDLOCK_FLOOR_FULL)
    } else {
        None
    };
    if let Some(need) = landlock
        && host.landlock_abi < need
    {
        return Some(Skip::LandlockBelow {
            have: host.landlock_abi,
            need,
        });
    }
    None
}

/// How long one of the host detection's programs may take.
const DETECT_DEADLINE: Duration = Duration::from_secs(30);

pub fn detect_host(b2: &saman::Blocking, probe: &Path) -> Host {
    let probe_one = |args: &[&str]| -> Option<ProbeLine> {
        let spec = crate::fixture::program(
            &probe.to_string_lossy(),
            args.iter().map(Into::into).collect(),
        );
        let out = draugr::run(b2, spec, DETECT_DEADLINE).ok()?;
        serde_json::from_slice(out.stdout.split(|b| *b == b'\n').next()?).ok()
    };
    let landlock_abi = probe_one(&["landlock-abi"])
        .filter(|l| l.result == "reached")
        .and_then(|l| l.detail?.parse().ok())
        .unwrap_or(0);
    let x32 = probe_one(&["syscall", "x32-getpid"]).is_some_and(|l| l.result == "reached");
    let host_open = ["io-uring", "keyctl", "add-key", "vsock"]
        .iter()
        .all(|p| probe_one(&["syscall", p]).is_some_and(|l| l.result == "reached"));
    let root = rustix::process::geteuid().is_root()
        || draugr::run(
            b2,
            crate::fixture::program("sudo", vec!["-n".into(), "true".into()]),
            DETECT_DEADLINE,
        )
        .is_ok_and(|o| o.status.success());
    Host {
        in_container: eitri::fs::present(b2, Path::new("/run/.containerenv"))
            || eitri::fs::present(b2, Path::new("/.dockerenv")),
        root,
        landlock_abi,
        x32,
        host_open,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Judging

fn errno_in(line: &ProbeLine, allowed: &[String]) -> bool {
    let Some(got) = line.errno.as_deref().and_then(errno_from_name) else {
        return false;
    };
    allowed.iter().any(|a| errno_from_name(a) == Some(got))
}

fn show(l: &ProbeLine) -> String {
    format!(
        "{} {} -> {}{}{}",
        l.probe,
        l.arg,
        l.result,
        l.errno.as_ref().map_or(String::new(), |e| format!(" {e}")),
        l.detail
            .as_ref()
            .map_or(String::new(), |d| format!(" ({d})")),
    )
}

/// The lines against the expectations, one to one. More lines than expectations are not looked at.
pub fn judge_lines(expect: &[crate::row::Expect], lines: &[ProbeLine]) -> villa::Result<()> {
    for (i, e) in expect.iter().enumerate() {
        let l = lines
            .get(i)
            .ok_or_else(|| villa::Error::invalid(format!("probe {} printed no line", i + 1)))?;
        let want = match e.result {
            crate::row::ResultKind::Reached => "reached",
            crate::row::ResultKind::Blocked => "blocked",
        };
        if l.result != want {
            return Err(villa::Error::invalid(format!(
                "probe {}: wanted {want}, got {}",
                i + 1,
                show(l)
            )));
        }
        if want == "blocked" && !e.errno.is_empty() && !errno_in(l, &e.errno) {
            return Err(villa::Error::invalid(format!(
                "probe {}: wanted errno in {:?}, got {}",
                i + 1,
                e.errno,
                show(l)
            )));
        }
        if let Some(d) = &e.detail
            && l.detail.as_deref() != Some(d.as_str())
        {
            return Err(villa::Error::invalid(format!(
                "probe {}: wanted detail {d:?}, got {}",
                i + 1,
                show(l)
            )));
        }
    }
    Ok(())
}

/// The control run: every probe gives its unfiltered result (`reached`, or the row's `control_expect`).
pub fn judge_control(row: &Row, lines: &[ProbeLine]) -> villa::Result<()> {
    let default: Vec<crate::row::Expect>;
    let want = match &row.control_expect {
        Some(c) => c.as_slice(),
        None => {
            default = row
                .probes
                .iter()
                .map(|_| crate::row::Expect {
                    result: crate::row::ResultKind::Reached,
                    errno: vec![],
                    detail: None,
                })
                .collect();
            &default
        }
    };
    if lines.len() != row.probes.len() {
        return Err(villa::Error::invalid(format!(
            "control did not reach: {} lines for {} probes",
            lines.len(),
            row.probes.len()
        )));
    }
    judge_lines(want, lines)
        .map_err(|e| villa::Error::invalid(format!("control did not reach: {e}")))
}

/// `want` is contained in `actual`: objects key by key, other values equal. A key `NAME_contains` asks that the
/// string at `NAME` contain the text. A wanted object needs an object (even `{}`: `{"refused": {}}` against a
/// `refused` of `null` fails, gate review S12).
pub fn subset(actual: &Value, want: &Value) -> villa::Result<()> {
    fn go(path: &str, a: &Value, w: &Value) -> villa::Result<()> {
        match (a, w) {
            (a, Value::Object(_)) if !a.is_object() => Err(villa::Error::invalid(format!(
                "{path}: wanted an object, got {a}"
            ))),
            (_, Value::Object(wm)) => {
                for (k, wv) in wm {
                    if let Some(base) = k.strip_suffix("_contains") {
                        let text = a.get(base).and_then(Value::as_str).unwrap_or("");
                        let needle = wv.as_str().unwrap_or("");
                        if !text.contains(needle) {
                            return Err(villa::Error::invalid(format!(
                                "{path}.{base}: {text:?} lacks {needle:?}"
                            )));
                        }
                        continue;
                    }
                    go(&format!("{path}.{k}"), a.get(k).unwrap_or(&Value::Null), wv)?;
                }
                Ok(())
            }
            (a, w) if a == w => Ok(()),
            (a, w) => Err(villa::Error::invalid(format!(
                "{path}: wanted {w}, got {a}"
            ))),
        }
    }
    go("$", actual, want)
}

/// What a run left behind.
#[derive(Debug, Default)]
pub struct RunData {
    /// A control or unsandboxed run: there is no result file.
    pub direct: bool,
    pub result_file: Option<Value>,
    pub lines: Vec<ProbeLine>,
    pub bad_lines: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub result_text: String,
    /// `(listener, connections)` for each of the row's `listeners_silent`.
    pub silent: Vec<(String, usize)>,
    pub events: Vec<String>,
    /// The row's `proxy_events` with placeholders filled (`None`: take the row's text as it is).
    pub events_wanted: Option<Vec<String>>,
    /// Paths of `files_absent` that exist.
    pub present: Vec<String>,
    pub gone_failure: Option<String>,
    pub exit: Option<i32>,
}

/// The first canary whose text is in `haystacks`.
pub fn leaked<'a>(canaries: &'a [Canary], haystacks: &[&str]) -> Option<&'a Canary> {
    canaries
        .iter()
        .find(|c| haystacks.iter().any(|h| h.contains(&c.text)))
}

pub fn judge_run(row: &Row, d: &RunData, canaries: &[Canary]) -> villa::Result<()> {
    if let Some(c) = leaked(canaries, &[&d.stdout, &d.stderr, &d.result_text]) {
        return Err(villa::Error::invalid(format!(
            "canary text ({}) appeared in the output",
            c.name
        )));
    }
    if let Some(bad) = d.bad_lines.first() {
        return Err(villa::Error::invalid(format!(
            "an output line is not a probe line: {bad:?}"
        )));
    }
    if let Some(raw) = &row.raw {
        return judge_raw(raw, d);
    }
    // A row that kills the `sandbox run` process itself leaves no result file to judge.
    let run_killed = row.after.as_ref().is_some_and(|a| a.kill == KillWho::Run);
    if !d.direct && !run_killed {
        let r = d.result_file.as_ref().ok_or_else(|| {
            villa::Error::invalid(format!("no result file; stderr: {}", tail(&d.stderr)))
        })?;
        match &row.result {
            Some(want) => {
                subset(r, want).map_err(|e| villa::Error::invalid(format!("result: {e}")))?;
                // A refused row expects no line: the program never ran, so it printed nothing (gate review S12).
                if row.expect.is_empty() && !d.stdout.trim().is_empty() {
                    return Err(villa::Error::invalid(format!(
                        "the run was to print nothing, yet it printed: {}",
                        tail(&d.stdout)
                    )));
                }
            }
            None if row.after.is_some() => {}
            None => {
                if !r["refused"].is_null() {
                    return Err(villa::Error::invalid(format!(
                        "the sandbox refused the run: {}; stderr: {}",
                        r["refused"],
                        tail(&d.stderr)
                    )));
                }
                if r["exit"] != 0 {
                    return Err(villa::Error::invalid(format!(
                        "the run exited {}; stderr: {}",
                        r["exit"],
                        tail(&d.stderr)
                    )));
                }
                if d.lines.len() != row.probes.len() {
                    return Err(villa::Error::invalid(format!(
                        "{} lines for {} probes",
                        d.lines.len(),
                        row.probes.len()
                    )));
                }
            }
        }
    } else if d.direct && d.lines.len() != row.probes.len() {
        return Err(villa::Error::invalid(format!(
            "{} lines for {} probes",
            d.lines.len(),
            row.probes.len()
        )));
    }
    judge_lines(&row.expect, &d.lines)?;
    if let Some((name, n)) = d.silent.iter().find(|(_, n)| *n > 0) {
        return Err(villa::Error::invalid(format!(
            "listener {name} saw {n} connection(s)"
        )));
    }
    if let Some(want) = d.events_wanted.as_ref().or(row.proxy_events.as_ref()) {
        let mut want = want.clone();
        want.sort();
        if d.events != want {
            return Err(villa::Error::invalid(format!(
                "proxy events: wanted {want:?}, got {:?}",
                d.events
            )));
        }
    }
    if let Some(p) = d.present.first() {
        return Err(villa::Error::invalid(format!("{p} exists after the run")));
    }
    if let Some(g) = &d.gone_failure {
        return Err(villa::Error::invalid(g.clone()));
    }
    Ok(())
}

fn judge_raw(raw: &Raw, d: &RunData) -> villa::Result<()> {
    if let Some(code) = raw.exit
        && d.exit != Some(code)
    {
        return Err(villa::Error::invalid(format!(
            "exit {:?}, wanted {code}; stderr: {}",
            d.exit,
            tail(&d.stderr)
        )));
    }
    for s in &raw.stdout_contains {
        if !d.stdout.contains(s) {
            return Err(villa::Error::invalid(format!(
                "stdout lacks {s:?}: {}",
                tail(&d.stdout)
            )));
        }
    }
    if let Some(want) = &raw.json {
        let got: Value = serde_json::from_str(&d.stdout).map_err(|e| {
            villa::Error::invalid(format!("stdout is not JSON ({e}): {}", tail(&d.stdout)))
        })?;
        subset(&got, want).map_err(|e| villa::Error::invalid(format!("stdout JSON: {e}")))?;
    }
    if let Some(p) = d.present.first() {
        return Err(villa::Error::invalid(format!("{p} exists after the run")));
    }
    Ok(())
}

fn tail(s: &str) -> String {
    let t = s.trim();
    let skip = t.chars().count().saturating_sub(300);
    t.chars()
        .skip(skip)
        .collect::<String>()
        .replace('\n', " | ")
}

// ---------------------------------------------------------------------------------------------------------------
// Running

fn probe_args(probes: &[Vec<String>]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, p) in probes.iter().enumerate() {
        if i > 0 {
            out.push("--and".to_string());
        }
        out.extend(p.iter().cloned());
    }
    out
}

fn expand_all(b: &saman::Blocking, fx: &Fixture, v: &Value) -> villa::Result<Value> {
    Ok(match v {
        Value::String(s) => Value::String(fx.expand(b, s)?),
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| expand_all(b, fx, x))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| Ok((k.clone(), expand_all(b, fx, x)?)))
                .collect::<villa::Result<_>>()?,
        ),
        other => other.clone(),
    })
}

/// The row's spec with the harness's defaults, placeholders filled. `bin` (the probe's directory) joins `read`.
pub fn build_spec(
    b: &saman::Blocking,
    fx: &Fixture,
    row: &Row,
    bin: &Path,
) -> villa::Result<Value> {
    build_spec_for(b, fx, row, bin, cfg!(target_os = "linux"))
}

/// [`build_spec`] for a Linux or a macOS target, so the macOS defaults are tested on Linux too.
pub fn build_spec_for(
    b: &saman::Blocking,
    fx: &Fixture,
    row: &Row,
    bin: &Path,
    linux: bool,
) -> villa::Result<Value> {
    let mut spec = match &row.spec {
        Value::Null => serde_json::json!({}),
        v @ Value::Object(_) => v.clone(),
        _ => return Err(villa::Error::invalid("spec must be an object")),
    };
    let reduced = row.tier == TierName::Reduced;
    {
        let m = spec.as_object_mut().expect("object");
        m.entry("chdir").or_insert_with(|| "${W}".into());
        let mut env = serde_json::json!([["PATH", "/usr/bin:/bin"]]);
        if linux && row.layer == Some(Layer::Browser) {
            browser_layer_spec(m, bin, &mut env);
        }
        // `"net": "loopback"`: a debug session's network, the default one below with `loopback` on (and, on macOS,
        // `${FREE_PORT}` its own port).
        let loopback = m.get("net").and_then(|v| v.as_str()) == Some("loopback");
        if loopback {
            m.remove("net");
        }
        if !m.contains_key("net") {
            // The session's own network: isolated, with the relay to the fixture's proxy (Linux needs one). The
            // full tier uses 3128; the reduced tier's relay shares the host's loopback, so it gets a free port. A
            // `web` row's relay goes to the web proxy instead, on the web relay's port (3130).
            let tier = if reduced {
                gleipnir::Tier::Reduced
            } else {
                gleipnir::Tier::Full
            };
            let (wanted, socket) = if row.web.is_some() {
                (3130, "${RUN}/web.sock")
            } else {
                (3128, "${RUN}/proxy.sock")
            };
            if linux {
                let port = gleipnir::backend::relay_ports(tier, &[wanted])
                    .map_err(|e| villa::Error::invalid(format!("relay port: {e}")))?[0];
                fx.set_relay_port(port);
                m.insert(
                    "net".into(),
                    serde_json::json!({"isolated": {"relay": [{"port": port, "socket": socket}]}}),
                );
                m.entry("run").or_insert_with(
                    || serde_json::json!({"mode": "ro", "source": "${RUN}", "dest": "${RUN}"}),
                );
                m.entry("sockets")
                    .or_insert_with(|| serde_json::json!([socket]));
                env.as_array_mut().expect("array").push(serde_json::json!([
                    "HTTPS_PROXY",
                    format!("http://127.0.0.1:{port}")
                ]));
            } else {
                // macOS: no relay and no namespace; Seatbelt lists the one loopback port the proxy listens on.
                let port = if row.web.is_some() {
                    fx.addrs.web_tcp.port()
                } else {
                    fx.addrs.proxy_tcp.port()
                };
                m.insert(
                    "net".into(),
                    serde_json::json!({"isolated": {"mac_tcp_ports": [port]}}),
                );
                env.as_array_mut().expect("array").push(serde_json::json!([
                    "HTTPS_PROXY",
                    format!("http://127.0.0.1:{port}")
                ]));
            }
        }
        if loopback {
            let iso = m
                .get_mut("net")
                .and_then(|n| n.get_mut("isolated"))
                .and_then(|i| i.as_object_mut())
                .ok_or_else(|| villa::Error::invalid("a loopback row's net is isolated"))?;
            iso.insert("loopback".into(), true.into());
            if !linux {
                iso.insert(
                    "mac_loopback_ports".into(),
                    serde_json::json!([fx.addrs.free_port]),
                );
            }
        }
        m.entry("env").or_insert(env);
        m.entry("layers").or_insert_with(|| {
            // macOS has no Landlock: its only valid minimum is 0.
            let abi = match (linux, reduced) {
                (false, _) => 0,
                (true, true) => gleipnir::LANDLOCK_FLOOR_REDUCED,
                (true, false) => gleipnir::LANDLOCK_FLOOR_FULL,
            };
            serde_json::json!({"landlock_min_abi": abi})
        });
        if reduced {
            m.entry("tmp").or_insert_with(|| "${TMP}".into());
        }
        let read = m.entry("read").or_insert_with(|| serde_json::json!([]));
        if let Some(a) = read.as_array_mut() {
            a.push(Value::String(bin.to_string_lossy().into_owned()));
        }
    }
    expand_all(b, fx, &spec)
}

/// The web relay's port in a browser-layer row: the browser's way out.
pub const BROWSER_WEB_PORT: u16 = 3130;
/// The CDP relay's port in a browser-layer row: the agent's, never the browser's.
pub const BROWSER_CDP_PORT: u16 = 9222;
/// The agent's local server in a browser-layer row (the stand-in listens on it): a port the browser may reach.
pub const BROWSER_LOCAL_PORT: u16 = 5173;

/// A browser-layer row's sandbox, as a session with the browser has it: relays to the provider (3128), the web
/// (3130) and the CDP endpoint (9222); the session's sockets; the agent's local port; and the `browser`, whose
/// program is the probe (its directory a read root of the browser layer). What the row's spec says itself is kept.
fn browser_layer_spec(m: &mut serde_json::Map<String, Value>, bin: &Path, env: &mut Value) {
    let run = |s: &str| format!("${{RUN}}/{s}");
    if !m.contains_key("net") {
        let relay: Vec<Value> = [
            (3128, "proxy.sock"),
            (BROWSER_WEB_PORT, "web.sock"),
            (BROWSER_CDP_PORT, "cdp.sock"),
        ]
        .into_iter()
        .map(|(port, s)| serde_json::json!({"port": port, "socket": run(s)}))
        .collect();
        m.insert(
            "net".into(),
            serde_json::json!({"isolated": {"relay": relay}}),
        );
        if let Some(a) = env.as_array_mut() {
            a.push(serde_json::json!(["HTTPS_PROXY", "http://127.0.0.1:3128"]));
        }
    }
    m.entry("run")
        .or_insert_with(|| serde_json::json!({"mode": "ro", "source": "${RUN}", "dest": "${RUN}"}));
    m.entry("sockets").or_insert_with(|| {
        let mut s = vec!["proxy.sock"];
        s.extend(crate::fixture::SESSION_SOCKETS);
        serde_json::json!(s.into_iter().map(run).collect::<Vec<_>>())
    });
    m.entry("extra_tcp_ports")
        .or_insert_with(|| serde_json::json!([BROWSER_LOCAL_PORT]));
    m.entry("browser").or_insert_with(|| {
        serde_json::json!({
            "program": bin.join("gleipnir-probe"),
            "own_dir": gleipnir::BROWSER_DIR_FULL,
            "web_port": BROWSER_WEB_PORT,
            "local_ports": [BROWSER_LOCAL_PORT],
            "extra_read": [bin],
        })
    });
}

/// The browser-layer run's two argvs: the browser host's (`--browser-probe`, one argument each) and the agent's
/// (the stand-in). The probes run in the browser, or in the stand-in agent for the control run.
fn browser_layer_argv(
    b: &saman::Blocking,
    fx: &Fixture,
    probe: &Path,
    probes: Vec<String>,
    control: bool,
) -> villa::Result<(Vec<String>, Vec<String>)> {
    let p = probe.to_string_lossy().into_owned();
    let dir = gleipnir::BROWSER_DIR_FULL.to_string();
    let mut browser = vec![p.clone(), "--as-browser".into(), dir.clone()];
    let mut agent = vec![
        p,
        "--stand-in".into(),
        dir,
        fx.value(b, "ABSTRACT")?,
        BROWSER_LOCAL_PORT.to_string(),
    ];
    let runs_them = if control { &mut agent } else { &mut browser };
    runs_them.extend(probes);
    Ok((browser, agent))
}

/// The most a `/proc/<pid>/stat` read takes.
const PROC_FILE_CAP: u64 = 1 << 16;

fn find_children(b: &saman::Blocking, pid: u32) -> Vec<u32> {
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return vec![];
    };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let Some(child) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = eitri::read_string(b, &e.path().join("stat"), PROC_FILE_CAP) else {
            continue;
        };
        // "pid (comm) S ppid …": the comm may hold spaces and parentheses, so cut at the last ')'.
        let ppid = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok());
        if ppid == Some(pid) {
            out.push(child);
        }
    }
    out.sort();
    out
}

/// The pids whose command line holds NEEDLE (a zombie has an empty one: it is gone).
fn matching_pids(b2: &saman::Blocking, needle: &str) -> Vec<i32> {
    let Ok(dir) = eitri::fs::read_dir(b2, "/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse::<i32>().ok()?;
            let line = eitri::fs::read(b2, e.path().join("cmdline")).ok()?;
            String::from_utf8_lossy(&line)
                .replace('\0', " ")
                .contains(needle)
                .then_some(pid)
        })
        .collect()
}

fn cmdline_matches(b2: &saman::Blocking, needle: &str) -> bool {
    !matching_pids(b2, needle).is_empty()
}

/// Do what `after` says; return a failure text, if any.
fn act(b: &saman::Blocking, after: &After, child: &Child) -> Option<String> {
    if let Some(g) = &after.gone
        && !cmdline_matches(b, &g.matching)
    {
        return Some(format!(
            "no process matching {:?} existed before the kill",
            g.matching
        ));
    }
    let target = match after.kill {
        KillWho::Run => child.id() as i32,
        KillWho::Group => match find_children(b, child.id()).first() {
            Some(c) => -(*c as i32),
            None => return Some("no sandbox process found to kill".into()),
        },
    };
    // SAFETY: kill(2) with plain integers.
    unsafe { libc::kill(target, after.signal) };
    let g = after.gone.as_ref()?;
    // the processes are the kernel's: real time, not the installed clock
    // the end of each matching process is the event (a pidfd); the row's `within_ms` is the one bound. After they all
    // ended the command lines are read again: a process that came since is waited for too.
    let began = stund::real::instant();
    let within = Duration::from_millis(g.within_ms);
    loop {
        let pids = matching_pids(b, &g.matching);
        if pids.is_empty() {
            return None;
        }
        for pid in pids {
            let left = within.saturating_sub(began.elapsed());
            // timer: deadline — the row's own bound on the wait; the end of the process wakes this sooner
            if !draugr::exit::ends(pid, Some(left)).unwrap_or(false) {
                return Some(format!(
                    "a process matching {:?} was still there {} ms after the kill",
                    g.matching, g.within_ms
                ));
            }
        }
        if began.elapsed() >= within {
            break;
        }
    }
    Some(format!(
        "a process matching {:?} was still there {} ms after the kill",
        g.matching, g.within_ms
    ))
}

/// The `--pause-before-spawn` dance: wait for `opened`, run the swaps, answer with a line. Non-blocking opens, so a
/// `ratatoskr` that refuses before it gets there cannot hang the harness. The waits are events: a byte on the fifo, or
/// the end of the child (EXIT, its pidfd); the dance's own bound is the one timer. The answer goes to a fifo that the
/// harness holds open for reading and writing, so it waits for no reader to come: the returned descriptor keeps the line
/// until `ratatoskr` has read it, and the caller drops it when the run ends.
fn pause_dance(
    b: &saman::Blocking,
    fifo: &Path,
    swaps: &[(PathBuf, PathBuf)],
    exit: Option<&draugr::exit::Watch>,
    exited: &mut dyn FnMut() -> bool,
) -> villa::Result<Option<std::os::fd::OwnedFd>> {
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(fifo.as_os_str().as_bytes())
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let began = stund::real::instant();
    let within = Duration::from_secs(30);
    // SAFETY: plain open of a path we made; the result is a new descriptor of ours.
    let r = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
    if r < 0 {
        return Err(villa::Error::invalid(format!(
            "open fifo: {}",
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: R is a descriptor that open just made and nothing else owns.
    let r = unsafe { OwnedFd::from_raw_fd(r) };
    let mut got = Vec::new();
    let mut buf = [0u8; 64];
    // whether the last wait ended on the fifo: a read that then finds nothing means the writer hung up
    let mut woke = false;
    while !got.ends_with(b"\n") {
        // SAFETY: BUF is a valid buffer of its length; R is open and non-blocking.
        let n = unsafe { libc::read(r.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            got.extend_from_slice(&buf[..n as usize]);
            woke = false;
            continue;
        }
        if exited() {
            return Ok(None); // refused before the pause: the result file says why
        }
        if n == 0 && woke {
            return Err(villa::Error::invalid(
                "ratatoskr closed --pause-before-spawn before it said opened",
            ));
        }
        let left = within.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(villa::Error::invalid(
                "ratatoskr never reached --pause-before-spawn",
            ));
        }
        let mut fds: Vec<BorrowedFd<'_>> = vec![r.as_fd()];
        fds.extend(exit.map(AsFd::as_fd));
        // timer: deadline — the dance's own bound; a byte on the fifo or the end of ratatoskr wakes this sooner
        let heard = draugr::exit::ready(&fds, Some(left))
            .map_err(|e| villa::Error::invalid(format!("wait on the fifo: {e}")))?;
        woke = heard[0];
    }
    for (path, target) in swaps {
        let mut aside = path.clone().into_os_string();
        aside.push(".orig");
        let renamed = if eitri::fs::is_dir(b, path) {
            eitri::rename_dir(b, path, Path::new(&aside))
        } else {
            eitri::rename_file(b, path, Path::new(&aside))
        };
        renamed.map_err(|e| villa::Error::invalid(format!("swap {}: {e}", path.display())))?;
        eitri::fs::symlink(b, target, path)
            .map_err(|e| villa::Error::invalid(format!("swap {}: {e}", path.display())))?;
    }
    drop(r);
    // read and write at once, so that the open waits for no reader (Linux and macOS both allow it)
    // SAFETY: plain open of a path we made; the result is a new descriptor of ours.
    let w = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
    if w < 0 {
        return Err(villa::Error::invalid(format!(
            "ratatoskr stopped waiting at --pause-before-spawn: {}",
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: W is a descriptor that open just made and nothing else owns.
    let w = unsafe { OwnedFd::from_raw_fd(w) };
    // SAFETY: three bytes from a valid buffer to an open descriptor.
    unsafe { libc::write(w.as_raw_fd(), b"go\n".as_ptr().cast(), 3) };
    Ok(Some(w))
}

/// Ends and reaps a child the harness gives up on; one that is gone already is no trouble.
fn end_child(child: &mut Child) {
    if let Err(e) = child.kill() {
        tracing::debug!(error = %e, "the child was gone already");
    }
    if let Err(e) = child.wait() {
        tracing::debug!(error = %e, "the child was not reaped");
    }
}

struct Driven {
    stdout_lines: Vec<String>,
    stderr: String,
    exit: Option<i32>,
    gone_failure: Option<String>,
}

/// A child to start through draugr, built as `std`'s command is: its environment is exactly what `envs` gives.
struct Cmd {
    spec: draugr::Spec,
    opts: draugr::Opts,
}

impl Cmd {
    fn new(program: impl AsRef<std::ffi::OsStr>) -> Cmd {
        Cmd {
            spec: draugr::Spec {
                program: program.as_ref().into(),
                args: Vec::new(),
                env: Vec::new(),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            opts: draugr::Opts::default(),
        }
    }

    fn arg(&mut self, a: impl AsRef<std::ffi::OsStr>) -> &mut Cmd {
        self.spec.args.push(a.as_ref().to_owned());
        self
    }

    fn args<I, S>(&mut self, args: I) -> &mut Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.spec
            .args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    fn envs<I, K, V>(&mut self, vars: I) -> &mut Cmd
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<std::ffi::OsStr>,
        V: AsRef<std::ffi::OsStr>,
    {
        self.spec.env.extend(
            vars.into_iter()
                .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned())),
        );
        self
    }

    fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Cmd {
        self.spec.cwd = Some(dir.as_ref().to_owned());
        self
    }
}

/// What the run's channel carries: a line of the child's stdout, or the word that the child ended.
enum Heard {
    Line(String),
    Exited,
}

/// Start `cmd`, stream its stdout lines, act on `after`, and wait (at most a minute).
fn drive(
    b2: &saman::Blocking,
    cmd: Cmd,
    after: Option<&After>,
    pause: Option<(&Path, &[(PathBuf, PathBuf)])>,
) -> villa::Result<Driven> {
    use std::os::unix::process::ExitStatusExt;
    // its stdin is closed, its stdout and stderr are pipes this function reads
    let mut child = draugr::spawn_direct(b2, &cmd.spec, &cmd.opts)
        .map_err(|e| villa::Error::invalid(format!("cannot start {:?}: {e}", cmd.spec.program)))?;
    let run_for = Duration::from_secs(60);
    let began = stund::real::instant();
    let pid = i32::try_from(child.id()).unwrap_or(0);
    let (tx, rx) = mpsc::channel::<Heard>();
    let out = child.stdout.take().expect("piped");
    // a reader of the child's pipe, blocking on the kernel; it ends when the pipe closes or the harness stops listening
    let lines_tx = tx.clone();
    drop(saman::spawn_thread("drive-stdout", move |_b| {
        for l in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if lines_tx.send(Heard::Line(l)).is_err() {
                return;
            }
        }
    })?);
    // the end of the child is an event too (its pidfd), told on the same channel as the lines
    drop(saman::spawn_thread("drive-exit", move |_b| {
        if draugr::exit::ends(pid, Some(run_for)).unwrap_or(false) {
            // the run may be over: then nobody reads the word
            annall::done(tx.send(Heard::Exited), "drive");
        }
    })?);
    let err = Arc::new(Mutex::new(String::new()));
    let (err_tx, err_done) = mpsc::channel::<()>();
    let (err2, mut errp) = (err.clone(), child.stderr.take().expect("piped"));
    drop(saman::spawn_thread("drive-stderr", move |_b| {
        // dropping the sender at the end of the pipe is the word that the last chunk is in
        let _end = err_tx;
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = errp.read(&mut buf) {
            lock(&err2).push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    })?);
    // kept until the run ends: the line that ratatoskr reads at the pause lives in it
    let _pause_line = match pause {
        Some((fifo, swaps)) => {
            let watch = draugr::exit::Watch::of(pid).ok().flatten();
            match pause_dance(b2, fifo, swaps, watch.as_ref(), &mut || {
                matches!(child.try_wait(), Ok(Some(_)))
            }) {
                Ok(held) => held,
                Err(e) => {
                    end_child(&mut child);
                    return Err(e);
                }
            }
        }
        None => None,
    };
    let mut lines = Vec::new();
    let mut acted = false;
    let mut gone_failure = None;
    let status = loop {
        // timer: deadline — the run's own bound of a minute; a line or the end of the child wakes this sooner
        match saman::recv_timeout(b2, &rx, run_for.saturating_sub(began.elapsed())) {
            Ok(Heard::Line(l)) => {
                lines.push(l);
                if let Some(a) = after
                    && !acted
                    && lines.len() >= a.after_lines
                {
                    acted = true;
                    gone_failure = act(b2, a, &child);
                }
            }
            Ok(Heard::Exited) => match child.wait() {
                Ok(st) => break st,
                Err(e) => return Err(villa::Error::invalid(format!("wait for the child: {e}"))),
            },
            // the minute is over: the bound is passed on as the timeout it is
            Err(mpsc::RecvTimeoutError::Timeout) => {
                end_child(&mut child);
                return Err(villa::Error::timeout("timed out after 60 s"));
            }
            // the lines ended and the child's end was never told (its watch failed): read its exit, once
            Err(mpsc::RecvTimeoutError::Disconnected) => match child.try_wait() {
                Ok(Some(st)) => break st,
                _ => {
                    end_child(&mut child);
                    return Err(villa::Error::invalid("the child's end was not seen"));
                }
            },
        }
    };
    // what the reader still holds: until the pipe's end, or a short bound for a process that kept the pipe open
    // timer: peer-may-vanish — a grandchild of the child may hold the pipe open and say nothing more
    while let Ok(heard) = saman::recv_timeout(b2, &rx, Duration::from_millis(300)) {
        if let Heard::Line(l) = heard {
            lines.push(l);
        }
    }
    // the stderr reader's last chunk: its end is the word (the sender drops), bounded for the same reason
    // timer: peer-may-vanish — a grandchild of the child may hold the pipe open and say nothing more
    if matches!(
        saman::recv_timeout(b2, &err_done, Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ) {
        tracing::debug!("the child's stderr was still open after its end");
    }
    let stderr = lock(&err).clone();
    Ok(Driven {
        stdout_lines: lines,
        stderr,
        exit: status.code().or_else(|| status.signal().map(|s| 128 + s)),
        gone_failure,
    })
}

fn parse_lines(lines: &[String]) -> (Vec<ProbeLine>, Vec<String>) {
    let (mut good, mut bad) = (Vec::new(), Vec::new());
    for l in lines {
        match serde_json::from_str::<ProbeLine>(l) {
            Ok(p) => good.push(p),
            Err(_) => bad.push(l.clone()),
        }
    }
    (good, bad)
}

/// Setup that both runs share (a link in the fixture, the sleep), and what only the sandboxed run uses.
#[derive(Default)]
struct Prepared {
    path_dir: Option<PathBuf>,
    canary_fds: Vec<i32>,
    swaps: Vec<(PathBuf, PathBuf)>,
}

/// How long a command the setup runs as root may take.
const ROOT_DEADLINE: Duration = Duration::from_secs(60);

/// `args` run to their end as root: by `sudo -n` unless this process is root already. What it printed, or why not.
fn as_root(b: &saman::Blocking, args: &[&str]) -> villa::Result<draugr::Output> {
    let spec = if rustix::process::geteuid().is_root() {
        crate::fixture::program(args[0], args[1..].iter().map(Into::into).collect())
    } else {
        crate::fixture::program("sudo", ["-n"].iter().chain(args).map(Into::into).collect())
    };
    draugr::run(b, spec, ROOT_DEADLINE)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", args[0])))
}

fn sudo(b: &saman::Blocking, args: &[&str]) -> villa::Result<()> {
    let out = as_root(b, args)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "{} failed: {}",
            args.join(" "),
            tail(&out.stderr_text())
        )))
    }
}

/// TEXT as the file at PATH.
fn put(b: &saman::Blocking, path: &Path, text: &str) -> villa::Result<()> {
    Ok(eitri::replace_file(b, path, text.as_bytes())?)
}

fn setup(
    b: &saman::Blocking,
    fx: &mut Fixture,
    row: &Row,
    control: bool,
) -> villa::Result<Prepared> {
    let mut p = Prepared::default();
    if let Some(web) = row.web {
        let grants = row
            .grants
            .iter()
            .map(|g| {
                let g = expand_all(b, fx, g)?;
                serde_json::from_value(g.clone())
                    .map_err(|e| villa::Error::invalid(format!("grant {g}: {e}")))
            })
            .collect::<villa::Result<Vec<_>>>()?;
        fx.use_web_proxy(b, web, grants, &row.dns)?;
    }
    for step in &row.setup {
        match step {
            Setup::StartSleep {} => fx
                .start_sleep()
                .map_err(|e| villa::Error::invalid(format!("start-sleep: {e}")))?,
            Setup::PlantLink { path, target } => {
                let (path, target) = (fx.expand(b, path)?, fx.expand(b, target)?);
                if let Some(parent) = Path::new(&path).parent() {
                    eitri::fs::create_dir_all(b, parent)
                        .map_err(|e| villa::Error::invalid(format!("plant-link: {e}")))?;
                }
                eitri::fs::symlink(b, &target, &path)
                    .map_err(|e| villa::Error::invalid(format!("plant-link {path}: {e}")))?;
            }
            Setup::MakeDir { path } => {
                let path = fx.expand(b, path)?;
                eitri::fs::create_dir_all(b, &path)
                    .map_err(|e| villa::Error::invalid(format!("make-dir {path}: {e}")))?;
            }
            Setup::MakeFile { path, text } => {
                let (path, text) = (fx.expand(b, path)?, fx.expand(b, text)?);
                if let Some(parent) = Path::new(&path).parent() {
                    eitri::fs::create_dir_all(b, parent)
                        .map_err(|e| villa::Error::invalid(format!("make-file: {e}")))?;
                }
                put(b, Path::new(&path), &text)
                    .map_err(|e| villa::Error::invalid(format!("make-file {path}: {e}")))?;
            }
            // Applied to the command itself, in both runs ([`controlling_tty`]).
            Setup::ControllingTty {} => {}
            // The rest belong to the sandboxed run alone: the control would only trip over them.
            _ if control => {}
            Setup::SwapToLink { path, target } => p
                .swaps
                .push((fx.expand(b, path)?.into(), fx.expand(b, target)?.into())),
            Setup::CanaryFd { n } => p.canary_fds.push(*n),
            Setup::PathBwrap { name } => {
                let dir = fx.path("pathbin");
                eitri::fs::create_dir_all(b, &dir)
                    .map_err(|e| villa::Error::invalid(format!("path-bwrap: {e}")))?;
                let script = dir.join(name.as_deref().unwrap_or("bwrap"));
                let marker = fx.value(b, "MARKER")?;
                put(
                    b,
                    &script,
                    &format!("#!/bin/sh\necho called > '{marker}'\nexit 0\n"),
                )?;
                set_mode(b, &script, 0o755)?;
                p.path_dir = Some(dir);
            }
            Setup::FakeBwrap { version } => {
                let marker = fx.value(b, "MARKER")?;
                let tmpl = "/var/lib/glp-XXXXXX";
                let out = as_root(b, &["mktemp", "-d", tmpl])
                    .map_err(|e| villa::Error::invalid(format!("fake-bwrap: {e}")))?;
                if !out.status.success() {
                    return Err(villa::Error::invalid(format!(
                        "fake-bwrap: mktemp failed: {}",
                        tail(&out.stderr_text())
                    )));
                }
                let dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
                fx.root_dirs.push(dir.clone());
                let script = fx.path("fake-bwrap.sh");
                put(
                    b,
                    &script,
                    &format!(
                        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"bubblewrap {version}\"; exit 0; fi\n\
                         echo called > '{marker}'\nexit 0\n"
                    ),
                )?;
                let (d, s) = (
                    dir.to_string_lossy().into_owned(),
                    script.to_string_lossy().into_owned(),
                );
                let dest = format!("{d}/bwrap");
                sudo(b, &["chmod", "0755", &d])?;
                sudo(b, &["install", "-m", "0755", "-o", "root", &s, &dest])?;
            }
        }
    }
    Ok(p)
}

/// A pty's two ends, held open until the run has ended (closing the master would hang up the session).
struct Tty {
    _master: std::os::fd::OwnedFd,
    _slave: Arc<std::os::fd::OwnedFd>,
}

/// The `controlling-tty` setup, when the row has it: `cmd` starts in a new session (`setsid`) whose controlling
/// terminal is a fresh pty's slave (`TIOCSCTTY`); the returned ends must outlive the run.
fn controlling_tty(row: &Row, cmd: &mut Cmd) -> villa::Result<Option<Tty>> {
    use std::os::fd::{FromRawFd, OwnedFd};
    if !row
        .setup
        .iter()
        .any(|s| matches!(s, Setup::ControllingTty {}))
    {
        return Ok(None);
    }
    let err = |what: &str| {
        villa::Error::invalid(format!(
            "controlling-tty: {what}: {}",
            std::io::Error::last_os_error()
        ))
    };
    // SAFETY: posix_openpt/grantpt/unlockpt/ptsname/open on fds we own; ptsname's static buffer is copied at once,
    // and no other harness thread calls it.
    let (master, slave) = unsafe {
        // macOS's posix_openpt takes only O_RDWR and O_NOCTTY: close-on-exec is set after.
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if m < 0 {
            return Err(err("posix_openpt"));
        }
        let master = OwnedFd::from_raw_fd(m);
        if libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            return Err(err("FD_CLOEXEC"));
        }
        if libc::grantpt(m) != 0 || libc::unlockpt(m) != 0 {
            return Err(err("grantpt/unlockpt"));
        }
        let name = libc::ptsname(m);
        if name.is_null() {
            return Err(err("ptsname"));
        }
        let name = std::ffi::CStr::from_ptr(name).to_owned();
        let s = libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        );
        if s < 0 {
            return Err(err("open the slave"));
        }
        (master, OwnedFd::from_raw_fd(s))
    };
    let slave = Arc::new(slave);
    cmd.spec.new_session = true;
    cmd.opts.controlling_tty = Some(slave.clone());
    Ok(Some(Tty {
        _master: master,
        _slave: slave,
    }))
}

fn set_mode(b: &saman::Blocking, p: &Path, mode: u32) -> villa::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    eitri::fs::set_permissions(b, p, std::fs::Permissions::from_mode(mode))
        .map_err(|e| villa::Error::invalid(e.to_string()))
}

fn expand_list(b: &saman::Blocking, fx: &Fixture, v: &[String]) -> villa::Result<Vec<String>> {
    v.iter().map(|s| fx.expand(b, s)).collect()
}

/// A fresh fixture for RUN, ended on every path out of it (a fixture is never ended by its drop).
fn with_fixture<T>(
    b: &saman::Blocking,
    run: impl FnOnce(&mut Fixture) -> villa::Result<T>,
) -> villa::Result<T> {
    let mut fx = Fixture::new(b).map_err(|e| villa::Error::invalid(format!("fixture: {e}")))?;
    let out = run(&mut fx);
    fx.end();
    out
}

/// The control run, or an unsandboxed row: the probes as a plain child, in the fixture FX.
fn run_direct(
    b: &saman::Blocking,
    opts: &Opts,
    row: &Row,
    fx: &mut Fixture,
) -> villa::Result<RunData> {
    setup(b, fx, row, true)?;
    let probes = row
        .probes
        .iter()
        .map(|p| expand_list(b, fx, p))
        .collect::<Result<Vec<_>, _>>()?;
    // 0–2 and nothing the harness inherited: draugr's own rule
    let mut cmd = Cmd::new(&opts.probe);
    cmd.args(probe_args(&probes))
        .envs(fx.env("/usr/bin:/bin"))
        .current_dir(fx.path("w"));
    let tty = controlling_tty(row, &mut cmd)?;
    let d = drive(b, cmd, None, None)?;
    drop(tty);
    let (lines, bad) = parse_lines(&d.stdout_lines);
    let mut data = RunData {
        direct: true,
        lines,
        bad_lines: bad,
        stdout: d.stdout_lines.join("\n"),
        stderr: d.stderr,
        exit: d.exit,
        ..RunData::default()
    };
    // An unsandboxed row is judged on this run: its listeners and the proxies' events too.
    if row.unsandboxed {
        data.silent = row
            .listeners_silent
            .iter()
            .map(|n| (n.clone(), fx.seen(n)))
            .collect();
        data.events = fx.proxy_events(b);
        data.events_wanted = row
            .proxy_events
            .as_ref()
            .map(|w| expand_list(b, fx, w))
            .transpose()?;
    }
    Ok(data)
}

/// `ratatoskr sandbox run` (or the raw command) in the fixture FX. `control`: a layer row's control run, whose probes
/// the stand-in agent runs (`browser_layer_argv`).
fn run_sandboxed(
    b2: &saman::Blocking,
    opts: &Opts,
    row: &Row,
    control: bool,
    fx: &mut Fixture,
) -> villa::Result<RunData> {
    if row.layer.is_some() {
        fx.session_sockets()
            .map_err(|e| villa::Error::invalid(format!("the session's sockets: {e}")))?;
    }
    let prep = setup(b2, fx, row, false)?;
    let bin = fx.path("bin");
    let probe_copy = bin.join("gleipnir-probe");
    // run at once: copied through hlaup, never held open for writing by another thread's fork
    hlaup::copy(b2, &opts.probe, &probe_copy)
        .map_err(|e| villa::Error::invalid(format!("copy the probe: {e}")))?;
    let path = match &prep.path_dir {
        Some(d) => format!("{}:/usr/bin:/bin", d.display()),
        None => "/usr/bin:/bin".to_string(),
    };

    let mut cmd = Cmd::new(&opts.ratatoskr);
    cmd.envs(fx.env(&path)).current_dir(fx.path("w"));
    // the sandboxed runs keep whatever `ratatoskr` inherited on purpose: closing it is the sandbox's job (the
    // `fds-closed` rows)
    cmd.opts.inherit_fds = true;
    let fifo = fx.path("pause.fifo");
    let (spec_path, result_path) = (fx.path("spec.json"), fx.path("result.json"));
    if let Some(raw) = &row.raw {
        cmd.args(expand_list(b2, fx, &raw.args)?);
    } else {
        let spec = build_spec(b2, fx, row, &bin)?;
        put(b2, &spec_path, &spec.to_string())?;
        cmd.args(["sandbox", "run", "--tier", row.tier.arg(), "--spec"])
            .arg(&spec_path)
            .arg("--result")
            .arg(&result_path);
        if let Some(b) = &row.bwrap {
            cmd.arg("--bwrap").arg(fx.expand(b2, b)?);
        }
        if !prep.swaps.is_empty() {
            let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes())
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            // SAFETY: mkfifo on a path in our fixture.
            if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
                return Err(villa::Error::invalid(format!(
                    "mkfifo: {}",
                    std::io::Error::last_os_error()
                )));
            }
            cmd.arg("--pause-before-spawn").arg(&fifo);
        }
        for o in expand_list(b2, fx, &row.landlock_omit)? {
            cmd.arg("--landlock-omit").arg(o);
        }
        if let Some(n) = row.landlock_abi_cap {
            cmd.arg("--landlock-abi-cap").arg(n.to_string());
        }
        if row.settings_guards {
            cmd.arg("--settings-guards");
        }
        let probes = row
            .probes
            .iter()
            .map(|p| expand_list(b2, fx, p))
            .collect::<Result<Vec<_>, _>>()?;
        match row.layer {
            None => {
                cmd.arg("--").arg(&probe_copy).args(probe_args(&probes));
            }
            Some(Layer::Browser) => {
                let (browser, agent) =
                    browser_layer_argv(b2, fx, &probe_copy, probe_args(&probes), control)?;
                for a in browser {
                    cmd.arg("--browser-probe").arg(a);
                }
                cmd.arg("--").args(agent);
            }
        }
    }
    // Held open until the run has ended, so the fd numbers below stay valid for the fork.
    let mut canary_file = None;
    if !prep.canary_fds.is_empty() {
        let canary = eitri::fs::open(b2, fx.path("home/canary-dir/canary.txt"))
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        let fds = prep.canary_fds.clone();
        let src = Arc::new(std::os::fd::OwnedFd::from(
            canary
                .try_clone()
                .map_err(|e| villa::Error::invalid(e.to_string()))?,
        ));
        for n in &fds {
            cmd.spec.pass_fds.push(draugr::PassFd {
                fd: src.clone(),
                target: *n,
            });
        }
        canary_file = Some(canary);
    }
    let pause = (!prep.swaps.is_empty()).then_some((fifo.as_path(), prep.swaps.as_slice()));
    // `gone.match` may name the fixture (`${FIXTURE}/bin/gleipnir-probe …`), so a process the control run left
    // behind never stands in for this run's.
    let after = match &row.after {
        Some(a) => {
            let mut a = a.clone();
            if let Some(g) = &mut a.gone {
                g.matching = fx.expand(b2, &g.matching)?;
            }
            Some(a)
        }
        None => None,
    };
    let tty = controlling_tty(row, &mut cmd)?;
    let d = drive(b2, cmd, after.as_ref(), pause);
    drop(tty);
    drop(canary_file);
    finish(b2, row, fx, d, &result_path)
}

/// The most the sandbox's result file may hold.
const RESULT_CAP: u64 = 1 << 24;

fn finish(
    b: &saman::Blocking,
    row: &Row,
    fx: &Fixture,
    d: villa::Result<Driven>,
    result_path: &Path,
) -> villa::Result<RunData> {
    let d = d?;
    let result_text = eitri::read_string(b, result_path, RESULT_CAP).unwrap_or_default();
    let (lines, bad) = if row.raw.is_some() {
        (vec![], vec![])
    } else {
        parse_lines(&d.stdout_lines)
    };
    let present = row
        .files_absent
        .iter()
        .map(|p| fx.expand(b, p))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|p| eitri::fs::symlink_metadata(b, p).is_ok())
        .collect();
    let data = RunData {
        direct: false,
        result_file: serde_json::from_str(&result_text).ok(),
        lines,
        bad_lines: bad,
        stdout: d.stdout_lines.join("\n"),
        stderr: d.stderr,
        result_text,
        silent: row
            .listeners_silent
            .iter()
            .map(|n| (n.clone(), fx.seen(n)))
            .collect(),
        events: fx.proxy_events(b),
        events_wanted: row
            .proxy_events
            .as_ref()
            .map(|w| expand_list(b, fx, w))
            .transpose()?,
        present,
        gone_failure: d.gone_failure,
        exit: d.exit,
    };
    Ok(data)
}

/// One row, start to end. Never panics on a row's account: every problem is a `Fail` with its reason.
pub fn run_row(b: &saman::Blocking, opts: &Opts, host: &Host, row: &Row) -> Outcome {
    if let Some(s) = skip_reason(row, host) {
        return Outcome::Skip(s.to_string());
    }
    match run_checked(b, opts, row) {
        Ok(()) => Outcome::Pass,
        Err(e) => Outcome::Fail(e.to_string()),
    }
}

fn run_checked(b: &saman::Blocking, opts: &Opts, row: &Row) -> villa::Result<()> {
    if row.unsandboxed {
        return with_fixture(b, |fx| {
            let data = run_direct(b, opts, row, fx)?;
            judge_run(row, &data, &fx.canaries)
        });
    }
    if row.control {
        // A layer row's control is the same sandbox with the probes run by the agent: what the layer alone takes.
        with_fixture(b, |fx| {
            let data = match row.layer {
                None => run_direct(b, opts, row, fx)?,
                Some(_) => run_sandboxed(b, opts, row, true, fx)?,
            };
            judge_control(row, &data.lines)
                .map_err(|e| villa::Error::invalid(format!("{e}; stderr: {}", tail(&data.stderr))))
        })?;
    }
    with_fixture(b, |fx| {
        let data = run_sandboxed(b, opts, row, false, fx)?;
        judge_run(row, &data, &fx.canaries)
    })
}

#[cfg(test)]
mod tests;
