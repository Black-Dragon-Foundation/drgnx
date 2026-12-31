//! Scenario files: parsing and the gate that decides whether a row runs here.

use serde_json::{Map, Value};

pub const VERBS: [&str; 40] = [
    "journal",
    "control",
    "count_events",
    "start",
    "root",
    "rename",
    "remove",
    "install_bin",
    "run",
    "spawn",
    "connect",
    "hello",
    "chmod",
    "send",
    "pause",
    "expect",
    "expect_next",
    "expect_entries",
    "poll",
    "expect_closed",
    "expect_silent",
    "kill",
    "expect_exit",
    "file",
    "proc",
    "write_file",
    "sqlite",
    "pid",
    "class_matrix",
    "bad_params",
    "measure",
    "spawn_conn",
    "sql_expect",
    "capture_file",
    "db_digest",
    "http",
    "expect_http",
    "file_grep",
    "runner_listen",
    "runner_accept",
];

#[derive(Debug)]
pub struct Step {
    pub line: usize,
    pub verb: String,
    pub obj: Map<String, Value>,
}

#[derive(Debug)]
pub struct Scenario {
    pub name: String,
    pub requires: Vec<String>,
    /// What the row pins, for whoever reads the file (the runner does not use it).
    #[allow(dead_code)]
    pub doc: String,
    /// `"pending": REASON`: a known red until REASON's task lands (a failure counts as expected, a pass fails the run
    /// so the mark goes).
    pub pending: Option<String>,
    /// `"bound_s": N`: the whole row's time, `DEFAULT_BOUND_S` without it.  Its steps have [`waits_s`] of it; then the
    /// row fails with what it had done, so one slow row does not hold up the run.  A step that still waits at the whole
    /// bound ends the run with the row's named FAIL ([`crate::watchdog`]).
    pub bound_s: u64,
    /// `"on_failure": [{"conn": NAME, "json": REQUEST}, …]`: what a failure asks the hub, its answers in the failure
    /// (a row whose red comes only on another machine names what the next run must show).
    pub on_failure: Vec<Map<String, Value>>,
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub struct ParseError {
    pub line: usize,
    pub msg: String,
}

pub const TAGS: [&str; 14] = [
    "v1",
    "sudo",
    "test-hooks",
    "linux",
    "macos",
    "perf",
    "agent-locks",
    "podman",
    "real-sandbox",
    "chromium",
    "playwright-mcp",
    "internet",
    "rootless",
    "selinux-user-t",
];

fn err(line: usize, msg: impl Into<String>) -> ParseError {
    ParseError {
        line,
        msg: msg.into(),
    }
}

/// A row's time when its header gives no `bound_s`: six times the slowest row of a gate (about 20 s), and under the
/// shortest window of a stage's progress guard (3 min), so a row that hangs is named before a guard stops its shard.
pub const DEFAULT_BOUND_S: u64 = 120;

/// How long the steps of a row with BOUND_S may wait: the last 10 s (a quarter of a short bound) are left, so that a step
/// which fails late still has its `on_failure` answers taken and its hub's log read.
pub fn waits_s(bound_s: u64) -> u64 {
    bound_s - (bound_s / 4).min(10)
}

/// One scenario file: line 1 is the header, every other non-blank line a step.
pub fn parse(text: &str) -> Result<Scenario, ParseError> {
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.trim().is_empty());
    let (hl, header) = lines
        .next()
        .ok_or_else(|| err(1, "an empty scenario file"))?;
    let h: Value = serde_json::from_str(header)
        .map_err(|e| err(hl, format!("the header is not JSON: {e}")))?;
    let name = h
        .get("scenario")
        .and_then(Value::as_str)
        .ok_or_else(|| err(hl, "the header needs a \"scenario\" name"))?;
    let mut requires = Vec::new();
    for t in h
        .get("requires")
        .map(|r| {
            r.as_array()
                .ok_or_else(|| err(hl, "\"requires\" is an array of tags"))
        })
        .transpose()?
        .into_iter()
        .flatten()
    {
        let t = t.as_str().ok_or_else(|| err(hl, "a tag is a string"))?;
        if !TAGS.contains(&t) {
            return Err(err(
                hl,
                format!("unknown tag {t:?} (known: {})", TAGS.join(", ")),
            ));
        }
        requires.push(t.to_string());
    }
    let doc = h
        .get("doc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pending = match h.get("pending") {
        None => None,
        Some(Value::String(r)) if !r.trim().is_empty() => Some(r.clone()),
        Some(_) => {
            return Err(err(
                hl,
                "\"pending\" is a reason: the task that turns the row green",
            ));
        }
    };
    let bound_s = match h.get("bound_s") {
        None => DEFAULT_BOUND_S,
        Some(v) => v
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(|| err(hl, "\"bound_s\" is a whole number of seconds above 0"))?,
    };
    let on_failure = match h.get("on_failure") {
        None => Vec::new(),
        Some(Value::Array(asks)) => asks
            .iter()
            .map(|a| match a {
                Value::Object(o) if o.get("json").and_then(|j| j.get("id")).is_some() => Ok(o.clone()),
                _ => Err(err(
                    hl,
                    "\"on_failure\" is an array of {\"conn\": NAME, \"json\": REQUEST}, each request with an \"id\"",
                )),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(err(hl, "\"on_failure\" is an array of requests")),
    };
    let mut steps = Vec::new();
    for (line, text) in lines {
        let v: Value =
            serde_json::from_str(text).map_err(|e| err(line, format!("not JSON: {e}")))?;
        let Value::Object(obj) = v else {
            return Err(err(line, "a step is a JSON object"));
        };
        let verb = obj
            .get("do")
            .and_then(Value::as_str)
            .ok_or_else(|| err(line, "a step needs a \"do\" verb"))?
            .to_string();
        if !VERBS.contains(&verb.as_str()) {
            return Err(err(line, format!("unknown verb {verb:?}")));
        }
        steps.push(Step { line, verb, obj });
    }
    no_wall_time(&steps)?;
    waits_end_before(bound_s, &steps)?;
    Ok(Scenario {
        name: name.to_string(),
        requires,
        doc,
        pending,
        bound_s,
        on_failure,
        steps,
    })
}

/// Every wait of a row ends before its bound of BOUND_S: a step that outlasts it is cut by the row's end, which says only
/// that the row was too slow, and never what the step waited for.
fn waits_end_before(bound_s: u64, steps: &[Step]) -> Result<(), ParseError> {
    for s in steps {
        let within = longest_wait(&Value::Object(s.obj.clone()));
        if within > waits_s(bound_s) * 1000 {
            return Err(err(
                s.line,
                format!(
                    "{} waits up to {within} ms, but the row ends after {bound_s} s: a wait of it may take {} s, so that \
                     its failure says what it waited for (a smaller \"within_ms\", or a larger \"bound_s\")",
                    s.verb,
                    waits_s(bound_s)
                ),
            ));
        }
    }
    Ok(())
}

/// The longest `within_ms` in V, also in the steps of a `measure`.
fn longest_wait(v: &Value) -> u64 {
    match v {
        Value::Object(o) => {
            let own = o.get("within_ms").and_then(Value::as_u64).unwrap_or(0);
            o.values().map(longest_wait).fold(own, u64::max)
        }
        Value::Array(a) => a.iter().map(longest_wait).max().unwrap_or(0),
        _ => 0,
    }
}

/// A row never judges by wall time (docs/develop/runtime.md, "No wall-time waits"):
/// - `expect_silent` and `count_events` name with `after` the `label` of the last `expect`, `expect_next` or `poll` on
///   their connection: the event that proves the producer is done, so their window only covers the quiet after it;
/// - a `run` step never sleeps (an unquoted `sleep` in its `sh -c` script, or `sleep` as its program): it waits for a
///   named state instead, with a bound (`file` with `contains`, `poll`, `expect`, `sql_expect` with `within_ms`, a
///   `run` of the check itself with `retry_ms`).
///
/// The one exception is a quiet window inside a `measure` step: there the window is the quantity measured (a perf row's
/// idle CPU), not a judgement, so the steps of a `measure` are not held to the rule.
fn no_wall_time(steps: &[Step]) -> Result<(), ParseError> {
    use std::collections::HashMap;
    // per connection: the label of its last expect or poll (None: that step has no label)
    let mut last: HashMap<&str, Option<&str>> = HashMap::new();
    let mut labels: Vec<&str> = Vec::new();
    for s in steps {
        let conn = s.obj.get("conn").and_then(Value::as_str).unwrap_or("");
        match s.verb.as_str() {
            "expect" | "expect_next" | "expect_entries" | "poll" => {
                let label = match s.obj.get("label") {
                    None => None,
                    Some(Value::String(l)) if !l.is_empty() => Some(l.as_str()),
                    Some(_) => return Err(err(s.line, "\"label\" is a non-empty name")),
                };
                if let Some(l) = label {
                    if labels.contains(&l) {
                        return Err(err(s.line, format!("the label {l:?} is used twice")));
                    }
                    labels.push(l);
                }
                last.insert(conn, label);
            }
            "expect_silent" | "count_events" => {
                let after = s.obj.get("after").and_then(Value::as_str);
                let proof = last.get(conn).copied().flatten();
                if after.is_none() || after != proof {
                    let what = match after {
                        None => "names no event that proves the quiet".to_string(),
                        Some(a) => format!(
                            "names {a:?}, which is not the label of the last expect or poll on {conn:?}"
                        ),
                    };
                    return Err(err(
                        s.line,
                        format!(
                            "{} {what}: a wall-time judgement. Wait for the event that proves the producer is \
                             done (an expect or poll with a \"label\" on {conn:?}), then name it with \"after\"",
                            s.verb
                        ),
                    ));
                }
            }
            "run" if run_sleeps(&s.obj) => {
                return Err(err(
                    s.line,
                    "a run step that sleeps is a wall-time wait: wait for the named state instead, with a bound \
                     (a file with \"contains\", a poll, an expect, sql_expect with \"within_ms\", or a run of the \
                     check itself with \"retry_ms\")",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Does a `run` step's program sleep: `sleep` itself, or an unquoted `sleep` word in its `sh -c` script (a quoted one is
/// the text of a fixture's own program, written or handed on, not a wait of the row).
fn run_sleeps(obj: &Map<String, Value>) -> bool {
    let bin = obj.get("bin").and_then(Value::as_str).unwrap_or("");
    if bin == "sleep" || bin.ends_with("/sleep") {
        return true;
    }
    let args: Vec<&str> = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(script) = args
        .iter()
        .position(|a| *a == "-c")
        .and_then(|i| args.get(i + 1))
    else {
        return false;
    };
    let mut quote: Option<char> = None;
    let mut word = String::new();
    for c in script.chars().chain([' ']) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.clear();
            }
            None if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '/' => {
                word.push(c)
            }
            None => {
                if word == "sleep" || word.ends_with("/sleep") {
                    return true;
                }
                word.clear();
            }
        }
    }
    false
}

/// Every `*.jsonl` under `dir`, parsed, in path order.  A file that does not parse is an error naming file and line.
/// A folder holding a `REPLACED.md` keeps reference for a replaced part: the paths (relative to the folder) that its
/// `files:` line lists are not loaded, and every other file there is. A note with no such line, or one that lists a
/// path that is not there, is an error.
pub(crate) fn load_dir(
    b: &saman::Blocking,
    dir: &std::path::Path,
) -> Result<Vec<Scenario>, String> {
    fn walk(
        b: &saman::Blocking,
        dir: &std::path::Path,
        skip: &mut Vec<std::path::PathBuf>,
        out: &mut Vec<std::path::PathBuf>,
    ) -> std::io::Result<()> {
        if let Ok(text) = eitri::fs::read_to_string(b, dir.join("REPLACED.md")) {
            let note =
                |why: &str| std::io::Error::other(format!("{}/REPLACED.md: {why}", dir.display()));
            let list = text.lines().find_map(|l| l.strip_prefix("files:"));
            let list = list.ok_or_else(|| note("no `files:` line"))?;
            for name in list
                .split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace()
            {
                let path = dir.join(name);
                if !eitri::fs::present(b, &path) {
                    return Err(note(&format!("no file `{name}`")));
                }
                skip.push(path);
            }
        }
        for e in eitri::fs::read_dir(b, dir)? {
            let p = e?.path();
            if skip.iter().any(|s| p.starts_with(s)) {
                continue;
            }
            if eitri::fs::is_dir(b, &p) {
                walk(b, &p, skip, out)?;
            } else if p.extension().is_some_and(|x| x == "jsonl") {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(b, dir, &mut Vec::new(), &mut files).map_err(|e| format!("{}: {e}", dir.display()))?;
    files.sort();
    files
        .iter()
        .map(|f| {
            let text =
                eitri::fs::read_to_string(b, f).map_err(|e| format!("{}: {e}", f.display()))?;
            parse(&text).map_err(|e| format!("{}:{}: {}", f.display(), e.line, e.msg))
        })
        .collect()
}

/// `*` and `?` globs (the whole name must match).
pub fn glob(pattern: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], n) || (!n.is_empty() && go(p, &n[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

#[derive(Debug, Clone, Default)]
pub struct Host {
    pub sudo: bool,
    pub linux: bool,
    pub macos: bool,
    pub test_hooks: bool,
    pub perf: bool,
    /// `podman` is on the PATH.
    pub podman: bool,
    /// Why the `rootless` rows cannot run here (podman is not rootless, or `podman info` fails); `None`: rootless.
    pub no_rootless: Option<String>,
    /// This login runs in SELinux's confined `user_t` (a `user_u` login), for the `selinux-user-t` rows.
    pub user_t: bool,
    /// The harness has `CAP_SYS_PTRACE` and no `setpriv` to run a `drop_ptrace` step without it.
    pub ptrace_stays: bool,
    /// Why a `real-sandbox` row cannot run here (the hub has test hooks, so its sessions start unsandboxed, or its
    /// `sandbox check` fails); `None`: a release hub whose sandbox starts.
    pub no_real_sandbox: Option<String>,
    /// Why the hub gives sessions no browser here (a Landlock ABI below 9, or no Chromium it resolves), for the
    /// `chromium` rows; `None`: it does.
    pub no_browser: Option<String>,
    /// Why Playwright MCP cannot run here (no `node`, or nothing in `/opt/pw-mcp`), for the `playwright-mcp` rows.
    pub no_playwright: Option<String>,
    /// `DRGNX_TEST_REAL_BROWSER=1`: real browsers were asked for, so a `chromium` or `playwright-mcp` row that cannot
    /// run is a red under `--require-all`, not an excused skip.
    pub browsers_required: bool,
    /// `DRGNX_TEST_INTERNET=1`: the `internet` rows may reach the outside network.
    pub internet: bool,
}

#[derive(Debug, PartialEq)]
pub enum Gate {
    Run,
    /// Listed as SKIP; `excused` skips do not fail `--require-all`.
    Skip {
        reason: String,
        excused: bool,
    },
}

pub fn gate(s: &Scenario, h: &Host) -> Gate {
    let has = |t: &str| s.requires.iter().any(|r| r == t);
    let skip = |reason: &str, excused: bool| Gate::Skip {
        reason: reason.to_string(),
        excused,
    };
    if has("linux") && !h.linux {
        return skip("linux only", true);
    }
    if has("macos") && !h.macos {
        return skip("macos only", true);
    }
    if has("sudo") && !h.sudo {
        return skip("needs root or passwordless sudo", true);
    }
    if has("test-hooks") && !h.test_hooks {
        return skip("the hub binary is built without test-hooks", false);
    }
    if has("podman") && !h.podman {
        return skip("needs podman on the PATH", true);
    }
    if has("rootless")
        && let Some(why) = &h.no_rootless
    {
        return skip(why, true);
    }
    if has("selinux-user-t") && !h.user_t {
        return skip("needs a confined SELinux user_u login (user_t)", true);
    }
    if has("perf") && !h.perf {
        return skip("needs --perf", true); // a mode of the run, not a missing capability: --require-all lets it be
    }
    if has("real-sandbox")
        && let Some(why) = &h.no_real_sandbox
    {
        // the test-hooks hub of the main run, or a host without a sandbox: neither is a red of this row
        return skip(why, true);
    }
    // a host without them (CI's runners) skips; one that was to have them fails
    if has("chromium")
        && let Some(why) = &h.no_browser
    {
        return skip(why, !h.browsers_required);
    }
    if has("playwright-mcp")
        && let Some(why) = &h.no_playwright
    {
        return skip(why, !h.browsers_required);
    }
    if has("internet") && !h.internet {
        return skip(
            "needs DRGNX_TEST_INTERNET=1 (it reaches the outside network)",
            true,
        );
    }
    if h.ptrace_stays
        && s.steps
            .iter()
            .any(|st| st.obj.get("drop_ptrace").and_then(Value::as_bool) == Some(true))
    {
        // with the capability a non-dumpable process is no obstacle, so the row would not test what it says
        return skip("CAP_SYS_PTRACE is effective and setpriv is missing", true);
    }
    Gate::Run
}

/// Has this process `CAP_SYS_PTRACE` (bit 19 of `CapEff` in `/proc/self/status`)?  Linux only; on macOS (and Android,
/// where the harness does not run) nothing to drop: false.
pub fn ptrace_effective(b: &saman::Blocking) -> bool {
    eitri::fs::read_sys_to_string(b, "/proc", "self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("CapEff:"))
                .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
        })
        .is_some_and(|caps| caps & (1 << 19) != 0)
}

/// Does this process run in SELinux's `user_t` (the type, third field of `/proc/self/attr/current`)?  False without
/// SELinux.
pub fn selinux_user_t(b: &saman::Blocking) -> bool {
    eitri::fs::read_sys_to_string(b, "/proc", "self/attr/current")
        .is_ok_and(|c| c.trim_end_matches(['\0', '\n']).split(':').nth(2) == Some("user_t"))
}

/// Can `setpriv` run here?
pub fn setpriv_available(b: &saman::Blocking) -> bool {
    stofn::proc::Command::new("setpriv")
        .arg("--version")
        .status(b)
        .is_ok_and(|s| s.success())
}

/// Does `CMD -n true` succeed (passwordless sudo)?
pub fn probe_sudo(b: &saman::Blocking, cmd: &str) -> bool {
    stofn::proc::Command::new(cmd)
        .args(["-n", "true"])
        .status(b)
        .is_ok_and(|s| s.success())
}

/// Is `podman` on the PATH?
pub fn podman_available(b: &saman::Blocking) -> bool {
    stig::Env::process().find_program(b, "podman").is_some()
}

/// Why podman here is not rootless (`podman info`'s `host.security.rootless`), or `None` when it is.
pub fn no_rootless(b: &saman::Blocking) -> Option<String> {
    let out = stofn::proc::Command::new("podman")
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output(b);
    match out {
        Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true" => None,
        Ok(o) if o.status.success() => {
            Some("needs rootless podman (this podman runs as root)".into())
        }
        _ => Some("needs rootless podman (`podman info` failed)".into()),
    }
}

/// May another uid be used?  Root can; otherwise passwordless sudo (the command is $SUDO, default `sudo`).
pub fn sudo_available(b: &saman::Blocking) -> bool {
    (unsafe { libc::geteuid() } == 0)
        || probe_sudo(b, &stig::var("SUDO").unwrap_or_else(|| "sudo".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_VERB: &str = r#"
{"scenario": "t/every", "requires": ["v1", "sudo", "test-hooks", "linux", "macos", "perf", "agent-locks", "podman"], "doc": "d"}
{"do": "start", "hub": "h"}
{"do": "root"}
{"do": "rename", "from": "$ROOT/a", "to": "$ROOT/b"}
{"do": "remove", "path": "$ROOT/b"}
{"do": "install_bin", "to": "$ROOT/bin/x"}
{"do": "run", "capture": "r", "args": ["status"]}
{"do": "spawn", "capture": "s", "argv": ["sleep", "60"]}
{"do": "connect", "conn": "c", "hub": "h", "socket": "main", "as": "user"}
{"do": "hello", "conn": "c", "proof": "valid", "proto": 1, "expect_class": "user"}
{"do": "chmod", "path": "$SOCKET_DIR", "mode": "0711"}
{"do": "send", "conn": "c", "json": {"id": 1, "method": "ping"}}
{"do": "pause", "conn": "c"}
{"do": "expect", "conn": "c", "json": {"id": 1}, "within_ms": 100}
{"do": "expect_next", "conn": "c", "json": {"id": 2}}
{"do": "expect_entries", "conn": "c", "id": "s1", "contains": [{"type": "agent"}], "within_ms": 100}
{"do": "poll", "conn": "c", "json": {"id": 3, "method": "ping"}, "expect": {"id": 3, "result": "$any"}, "within_ms": 100, "every_ms": 10, "label": "pinged"}
{"do": "expect_closed", "conn": "c"}
{"do": "expect_silent", "conn": "c", "for_ms": 50, "after": "pinged"}
{"do": "count_events", "conn": "c", "for_ms": 50, "at_most": {"agent": 30}, "none": ["agent-entries"], "lacks": "rawInput", "after": "pinged"}
{"do": "kill", "hub": "h", "signal": "TERM"}
{"do": "expect_exit", "hub": "h", "code": 0}
{"do": "file", "path": "$CAP", "exists": true, "mode": "0600"}
{"do": "proc", "pid": "$PID(h)", "part": "argv", "lacks": "x"}
{"do": "write_file", "path": "$ROOT/x", "text": "t"}
{"do": "sqlite", "path": "$DATA/work.db", "sql": ["select 1"]}
{"do": "pid", "capture": "s", "alive": false}
{"do": "class_matrix", "table": "t.json"}
{"do": "bad_params", "registry": "r.json"}
{"do": "measure", "name": "m", "repeat": 2, "steps": []}
{"do": "spawn_conn", "conn": "b", "argv": ["cat"]}
{"do": "sql_expect", "sql": "select 1", "rows": [[1]]}
{"do": "capture_file", "path": "$ROOT/x.json", "capture": "p", "json_path": "a"}
{"do": "http", "conn": "h", "to": "tcp:127.0.0.1:1", "method": "POST", "path": "/", "headers": {"a": "b"}, "body": "x", "read": "head", "close_after": true}
{"do": "expect_http", "conn": "h", "status": 200, "headers": {"content-type": "$any"}, "body_contains": "x", "body_json": {}, "within_ms": 100}
{"do": "file_grep", "paths": ["$ROOT/**"], "absent": "secret"}
{"do": "db_digest", "capture": "d"}
{"do": "journal", "conn": "u", "id": 3, "root": "$ROOT/p", "path": "n.txt", "at": 0, "inserted": "hello\n"}
{"do": "control", "hub": "h", "method": "ping", "expect": {"result": {"pong": true}}}
{"do": "runner_listen", "runner": "r1", "record": {"name": "r1"}}
{"do": "runner_accept", "runner": "r1", "within_ms": 15000}
"#;

    /// Catches: a note that switches off more than it names (a case added to the folder later never runs), or a name in
    /// it that means no file.
    #[test]
    fn load_dir_skips_replaced_folders() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let ok = "{\"scenario\": \"t/ok\"}\n";
            eitri::fs::write(b, dir.path().join("ok.jsonl"), ok).unwrap();
            let gone = dir.path().join("gone");
            eitri::fs::create_dir(b, &gone).unwrap();
            eitri::fs::write(b, gone.join("a.jsonl"), "not json\n").unwrap();
            eitri::fs::write(b, gone.join("b.jsonl"), "not json\n").unwrap();
            assert!(
                load_dir(b, dir.path()).is_err(),
                "the bad cases are loaded without a REPLACED.md"
            );
            let note = |files: &str| {
                let text = format!("# Replaced: not compiled\n{files}");
                eitri::fs::write(b, gone.join("REPLACED.md"), text).unwrap();
                load_dir(b, dir.path())
            };
            let e = note("").unwrap_err();
            assert!(e.contains("gone") && e.contains("no `files:` line"), "{e}");
            assert_eq!(note("files: a.jsonl b.jsonl\n").unwrap().len(), 1);
            let e = note("files: a.jsonl   # b.jsonl stays\n").unwrap_err();
            assert!(e.contains("b.jsonl") && !e.contains("a.jsonl"), "{e}");
            let e = note("files: a.jsonl b.jsonl c.jsonl\n").unwrap_err();
            assert!(e.contains("no file `c.jsonl`"), "{e}");
        })
        .unwrap();
    }

    #[test]
    fn every_verb_parses() {
        let s = parse(EVERY_VERB).unwrap();
        assert_eq!(s.name, "t/every");
        assert_eq!(s.requires.len(), 8);
        let verbs: Vec<&str> = s.steps.iter().map(|x| x.verb.as_str()).collect();
        for v in VERBS {
            assert!(verbs.contains(&v), "verb {v} did not parse");
        }
        assert_eq!(s.steps[0].line, 3, "steps remember their file line");
    }

    #[test]
    fn new_verbs_parse() {
        let s = parse(
            r#"{"scenario": "t/new"}
{"do": "connect", "conn": "r", "socket": "path:$CAP", "as": "raw"}
{"do": "spawn_conn", "conn": "b", "argv": ["cat"], "env": {}, "cwd": "$ROOT"}
{"do": "sql_expect", "sql": "select 1", "rows": [[1]]}
{"do": "capture_file", "path": "$ROOT/x.json", "capture": "p", "json_path": "a.b"}
"#,
        )
        .unwrap();
        let verbs: Vec<&str> = s.steps.iter().map(|x| x.verb.as_str()).collect();
        assert_eq!(
            verbs,
            ["connect", "spawn_conn", "sql_expect", "capture_file"]
        );
    }

    #[test]
    fn http_verbs_parse() {
        let s = parse(
            r#"{"scenario": "t/http"}
{"do": "spawn", "capture": "m", "argv": ["x"], "capture_stdout": {"regex": "PORT (\\d+)", "name": "port"}}
{"do": "http", "to": "unix:$ROOT/s", "path": "/", "body_bytes": {"fill": "a", "n": 10}, "read": {"bytes": 4}}
{"do": "expect_http", "status": 429, "body_json": {"error": "$any"}}
{"do": "file_grep", "paths": ["$ROOT/*.log"], "absent": "k"}
"#,
        )
        .unwrap();
        let verbs: Vec<&str> = s.steps.iter().map(|x| x.verb.as_str()).collect();
        assert_eq!(verbs, ["spawn", "http", "expect_http", "file_grep"]);
    }

    /// A quiet judged by wall time alone is refused: `expect_silent` and `count_events` name with `after` the labelled
    /// expect or poll on their connection that proves the producer is done (the last one on it).
    #[test]
    fn a_quiet_needs_the_event_that_proves_it() {
        let head = "{\"scenario\": \"t/q\"}\n\
                    {\"do\": \"send\", \"conn\": \"c\", \"json\": {\"id\": 1, \"method\": \"ping\"}}\n";
        let proof =
            "{\"do\": \"expect\", \"conn\": \"c\", \"json\": {\"id\": 1}, \"label\": \"pong\"}\n";
        for quiet in [
            "{\"do\": \"expect_silent\", \"conn\": \"c\", \"for_ms\": 300}\n",
            "{\"do\": \"count_events\", \"conn\": \"c\", \"for_ms\": 300, \"none\": [\"x\"]}\n",
        ] {
            // nothing proves it
            let e = parse(&format!("{head}{quiet}")).unwrap_err();
            assert_eq!(e.line, 3, "{quiet}: {}", e.msg);
            assert!(e.msg.contains("wall-time"), "{}", e.msg);
            // an expect without a label proves nothing named
            let bare = "{\"do\": \"expect\", \"conn\": \"c\", \"json\": {\"id\": 1}}\n";
            assert!(parse(&format!("{head}{bare}{quiet}")).is_err(), "{quiet}");
            let named = quiet.replace("\"for_ms\"", "\"after\": \"pong\", \"for_ms\"");
            assert!(parse(&format!("{head}{proof}{named}")).is_ok(), "{named}");
            // a label of another connection, an unknown one, or one an unlabelled expect followed: refused
            let other = proof.replace("\"c\"", "\"d\"");
            assert!(parse(&format!("{head}{other}{named}")).is_err(), "{named}");
            let unknown = named.replace("pong", "nope");
            assert!(
                parse(&format!("{head}{proof}{unknown}")).is_err(),
                "{unknown}"
            );
            assert!(
                parse(&format!("{head}{proof}{bare}{named}")).is_err(),
                "the proof must be the last expect on the connection"
            );
        }
        // a window a measure step holds is its quantity, not a judgement: allowed there only
        let window = "{\"do\": \"expect_silent\", \"conn\": \"q\", \"for_ms\": 10000}";
        assert!(
            parse(&format!(
                "{head}{{\"do\": \"measure\", \"name\": \"idle\", \"steps\": [{window}]}}\n"
            ))
            .is_ok(),
            "a quiet window inside measure"
        );
        assert!(
            parse(&format!("{head}{window}\n")).is_err(),
            "the same window outside measure"
        );
        // a label is a name, and used once
        let twice = format!("{head}{proof}{proof}");
        assert!(parse(&twice).is_err(), "a label used twice");
        assert!(
            parse(&format!(
                "{head}{{\"do\": \"expect\", \"conn\": \"c\", \"json\": {{}}, \"label\": 1}}\n"
            ))
            .is_err()
        );
    }

    /// A `run` step that sleeps is a wall-time wait and is refused; a `sleep` quoted in its script is a fixture
    /// program's own text (a slow `git` written to a file, a server's reply), and a spawned `sleep` is a process kept.
    #[test]
    fn a_run_step_never_sleeps() {
        let run = |bin: &str, script: &str| {
            parse(&format!(
                "{{\"scenario\": \"t/r\"}}\n{}\n",
                serde_json::json!({"do": "run", "bin": bin, "args": ["-c", script], "expect_code": 0})
            ))
        };
        for waits in [
            "sleep 0.4",
            "sleep 2; podman kill x",
            "for i in `seq 100`; do grep -q x f && exit 0; sleep 0.1; done; exit 1",
            "setsid sleep 300 & p=$!; /bin/sleep 0.3",
        ] {
            let e = run("/bin/sh", waits).unwrap_err();
            assert_eq!(e.line, 2, "{waits}");
            assert!(e.msg.contains("wall-time"), "{}", e.msg);
        }
        assert!(
            parse(
                "{\"scenario\": \"t/r\"}\n{\"do\": \"run\", \"bin\": \"/usr/bin/sleep\", \"args\": [\"1\"]}\n"
            )
            .is_err()
        );
        for fixture in [
            "printf '#!/bin/sh\\nsleep 3\\n' > $ROOT/git",
            "podman run -d x nc -lk -p 1 -e sh -c 'sleep 3; echo held'",
            "mkdir -p $ROOT/sleepy",
        ] {
            assert!(run("/bin/sh", fixture).is_ok(), "{fixture}");
        }
        assert!(
            parse(
                "{\"scenario\": \"t/r\"}\n{\"do\": \"spawn\", \"capture\": \"s\", \"argv\": [\"sleep\", \"60\"]}\n"
            )
            .is_ok()
        );
    }

    /// Every row in the tree keeps the wall-time rule (and parses): the plain test gate refuses a new wall-time wait
    /// without a hub.
    #[test]
    fn every_row_keeps_the_wall_time_rule() {
        saman::entry(|b| {
            let dir =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/conformance");
            let rows = load_dir(b, &dir).unwrap_or_else(|e| panic!("{e}"));
            assert!(rows.len() > 100, "{} rows", rows.len());
        })
        .unwrap();
    }

    /// No row counts a tool list: the answer of `tools/surface` decides what a caller is served, and a row that wants a
    /// `tools/list` says `$surface:NAME`, or looks for a tool with `$contains`. An array of placeholders is a count.
    #[test]
    fn no_row_counts_the_tools_it_lists() {
        saman::entry(|b| {
            let dir =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/conformance");
            let rows = load_dir(b, &dir).unwrap_or_else(|e| panic!("{e}"));
            let mut counts = Vec::new();
            for row in &rows {
                for step in &row.steps {
                    let Some(tools) = step
                        .obj
                        .get("json")
                        .and_then(|j| j.pointer("/result/tools"))
                        .and_then(Value::as_array)
                    else {
                        continue;
                    };
                    if !tools.is_empty() && tools.iter().all(|t| t == "$any") {
                        counts.push(format!("{}:{}: {} tools", row.name, step.line, tools.len()));
                    }
                }
            }
            assert!(counts.is_empty(), "rows count a list: {counts:#?}");
        })
        .unwrap();
    }

    #[test]
    fn unknown_verb_is_an_error_with_its_line() {
        let e = parse("{\"scenario\": \"t/x\"}\n{\"do\": \"start\"}\n{\"do\": \"frobnicate\"}\n")
            .unwrap_err();
        assert_eq!(e.line, 3);
        assert!(e.msg.contains("frobnicate"), "{}", e.msg);
        assert_eq!(parse("not json").unwrap_err().line, 1);
        assert!(
            parse("{\"scenario\": \"t/x\", \"requires\": [\"nonsense\"]}").is_err(),
            "an unknown tag is an error"
        );
    }

    #[test]
    fn an_unknown_requirement_is_an_error() {
        for gone in ["fake-backend", "lisp-backend", "v0"] {
            let e = parse(&format!(
                "{{\"scenario\": \"t/x\", \"requires\": [\"v1\", \"{gone}\"]}}"
            ))
            .unwrap_err();
            assert_eq!(e.line, 1);
            assert!(e.msg.contains(gone), "the error names {gone}: {}", e.msg);
        }
        for known in TAGS {
            assert!(
                parse(&format!(
                    "{{\"scenario\": \"t/x\", \"requires\": [\"{known}\"]}}"
                ))
                .is_ok(),
                "{known} is known"
            );
        }
    }

    #[test]
    fn pending_is_a_reason() {
        let s = parse("{\"scenario\": \"t/p\", \"pending\": \"Task 16a\"}\n").unwrap();
        assert_eq!(s.pending.as_deref(), Some("Task 16a"));
        assert_eq!(parse("{\"scenario\": \"t/p\"}\n").unwrap().pending, None);
        for bad in ["true", "\"\"", "[\"x\"]"] {
            assert!(
                parse(&format!("{{\"scenario\": \"t/p\", \"pending\": {bad}}}\n")).is_err(),
                "pending {bad} is an error"
            );
        }
    }

    #[test]
    fn on_failure_is_requests_with_ids() {
        assert!(row("").on_failure.is_empty());
        let s = parse(
            "{\"scenario\": \"t/f\", \"on_failure\": [{\"conn\": \"c\", \"json\": {\"id\": 90, \"method\": \"exec/list\"}}]}\n",
        )
        .unwrap();
        assert_eq!(s.on_failure.len(), 1);
        assert_eq!(s.on_failure[0]["json"]["method"], "exec/list");
        for bad in [
            "true",
            "[1]",
            "[{\"conn\": \"c\", \"json\": {\"method\": \"x\"}}]",
        ] {
            assert!(
                parse(&format!(
                    "{{\"scenario\": \"t/f\", \"on_failure\": {bad}}}\n"
                ))
                .is_err(),
                "on_failure {bad} is an error"
            );
        }
    }

    #[test]
    fn a_wait_that_outlasts_the_row_is_refused() {
        let with =
            |bound: &str, step: &str| parse(&format!("{{\"scenario\": \"t/b\"{bound}}}\n{step}\n"));
        let poll = |ms: u64| {
            format!(
                "{{\"do\": \"poll\", \"conn\": \"c\", \"json\": {{\"id\": 1}}, \"expect\": {{}}, \"within_ms\": {ms}}}"
            )
        };
        assert!(with("", &poll(110_000)).is_ok());
        let e = with("", &poll(110_001)).unwrap_err();
        assert!(e.line == 2 && e.msg.contains("bound_s"), "{e:?}");
        assert!(with(", \"bound_s\": 200", &poll(180_000)).is_ok());
        assert!(with(", \"bound_s\": 30", &poll(30_000)).is_err());
        let nested = format!("{{\"do\": \"measure\", \"steps\": [{}]}}", poll(180_000));
        assert!(with("", &nested).is_err());
    }

    #[test]
    fn bound_s_is_a_positive_whole_number_with_a_default() {
        assert_eq!(row("").bound_s, DEFAULT_BOUND_S);
        let s = parse("{\"scenario\": \"t/b\", \"bound_s\": 30}\n").unwrap();
        assert_eq!(s.bound_s, 30);
        for bad in ["0", "-1", "1.5", "\"30\""] {
            assert!(
                parse(&format!("{{\"scenario\": \"t/b\", \"bound_s\": {bad}}}\n")).is_err(),
                "bound_s {bad} is an error"
            );
        }
    }

    fn row(requires: &str) -> Scenario {
        parse(&format!(
            "{{\"scenario\": \"t/row\", \"requires\": [{requires}]}}\n"
        ))
        .unwrap()
    }

    #[test]
    fn a_drop_ptrace_row_is_skipped_only_where_the_capability_stays() {
        let s = parse(
            "{\"scenario\": \"t/p\", \"requires\": [\"v1\"]}\n\
             {\"do\": \"run\", \"args\": [\"stop\"], \"drop_ptrace\": true}\n",
        )
        .unwrap();
        let stays = Host {
            linux: true,
            ptrace_stays: true,
            ..Host::default()
        };
        assert_eq!(
            gate(&s, &stays),
            Gate::Skip {
                reason: "CAP_SYS_PTRACE is effective and setpriv is missing".into(),
                excused: true
            }
        );
        // a row without the step runs anyway
        assert_eq!(gate(&row("\"v1\""), &stays), Gate::Run);
        let dropped = Host {
            linux: true,
            ..Host::default()
        };
        assert_eq!(gate(&s, &dropped), Gate::Run);
    }

    #[test]
    fn a_sudo_row_is_skipped_without_sudo() {
        saman::entry(|b| {
            let s = row("\"sudo\"");
            let without = Host {
                sudo: probe_sudo(b, "false"),
                linux: true,
                ..Host::default()
            };
            assert!(
                !without.sudo,
                "`false -n true` is the SUDO=false stub: no sudo"
            );
            assert_eq!(
                gate(&s, &without),
                Gate::Skip {
                    reason: "needs root or passwordless sudo".into(),
                    excused: true
                }
            );
            // where sudo works the row runs, so --require-all has nothing to excuse
            let with = Host {
                sudo: probe_sudo(b, "true"),
                linux: true,
                ..Host::default()
            };
            assert_eq!(gate(&s, &with), Gate::Run);
        })
        .unwrap();
    }

    #[test]
    fn a_real_sandbox_row_runs_only_on_a_release_hub_whose_sandbox_starts() {
        let s = row("\"real-sandbox\"");
        let without = Host {
            linux: true,
            no_real_sandbox: Some("the hub binary has test-hooks".into()),
            ..Host::default()
        };
        assert_eq!(
            gate(&s, &without),
            Gate::Skip {
                reason: "the hub binary has test-hooks".into(),
                excused: true
            }
        );
        let with = Host {
            linux: true,
            ..Host::default()
        };
        assert_eq!(gate(&s, &with), Gate::Run);
    }

    #[test]
    fn a_user_t_row_runs_only_on_a_user_t_login() {
        let s = row("\"linux\", \"selinux-user-t\"");
        let other = Host {
            linux: true,
            ..Host::default()
        };
        assert_eq!(
            gate(&s, &other),
            Gate::Skip {
                reason: "needs a confined SELinux user_u login (user_t)".into(),
                excused: true
            }
        );
        let confined = Host {
            linux: true,
            user_t: true,
            ..Host::default()
        };
        assert_eq!(gate(&s, &confined), Gate::Run);
    }

    #[test]
    fn a_rootless_row_is_skipped_with_its_reason_where_podman_is_not_rootless() {
        let s = row("\"podman\", \"rootless\"");
        let without = Host {
            linux: true,
            podman: true,
            no_rootless: Some("needs rootless podman (this podman runs as root)".into()),
            ..Host::default()
        };
        assert_eq!(
            gate(&s, &without),
            Gate::Skip {
                reason: "needs rootless podman (this podman runs as root)".into(),
                excused: true
            }
        );
        let with = Host {
            linux: true,
            podman: true,
            ..Host::default()
        };
        assert_eq!(gate(&s, &with), Gate::Run);
    }

    #[test]
    fn a_browser_row_is_excused_unless_real_browsers_were_asked_for() {
        let s = row("\"real-sandbox\", \"chromium\", \"playwright-mcp\"");
        let bare = Host {
            linux: true,
            no_browser: Some("Landlock ABI 8 is below 9".into()),
            no_playwright: Some("no Playwright MCP".into()),
            ..Host::default()
        };
        assert_eq!(
            gate(&s, &bare),
            Gate::Skip {
                reason: "Landlock ABI 8 is below 9".into(),
                excused: true
            }
        );
        // DRGNX_TEST_REAL_BROWSER=1: a missing browser is a red under --require-all
        let asked = Host {
            browsers_required: true,
            ..bare.clone()
        };
        assert!(matches!(
            gate(&s, &asked),
            Gate::Skip { excused: false, .. }
        ));
        let no_mcp = Host {
            no_browser: None,
            ..asked.clone()
        };
        assert_eq!(
            gate(&s, &no_mcp),
            Gate::Skip {
                reason: "no Playwright MCP".into(),
                excused: false
            }
        );
        let all = Host {
            no_playwright: None,
            ..no_mcp
        };
        assert_eq!(gate(&s, &all), Gate::Run);
        // a sandbox missing comes first, excused whatever was asked for
        let no_sandbox = Host {
            no_real_sandbox: Some("the hub binary has test-hooks".into()),
            ..asked
        };
        assert!(matches!(
            gate(&s, &no_sandbox),
            Gate::Skip { excused: true, .. }
        ));
    }

    #[test]
    fn an_internet_row_runs_only_when_asked_for() {
        let s = row("\"internet\"");
        let host = Host {
            linux: true,
            ..Host::default()
        };
        assert!(matches!(gate(&s, &host), Gate::Skip { excused: true, .. }));
        let asked = Host {
            internet: true,
            ..host
        };
        assert_eq!(gate(&s, &asked), Gate::Run);
    }

    #[test]
    fn other_skips_are_not_excused() {
        let host = Host {
            linux: true,
            ..Host::default()
        };
        // a hub built without test-hooks fails the run: that row is not a missing capability
        assert!(matches!(
            gate(&row("\"test-hooks\""), &host),
            Gate::Skip { excused: false, .. }
        ));
        assert!(matches!(
            gate(&row("\"macos\""), &host),
            Gate::Skip { excused: true, .. }
        ));
        // the perf rows wait for --perf; a run without it (CI's --require-all) is not failed by them
        assert!(matches!(
            gate(&row("\"perf\""), &host),
            Gate::Skip { excused: true, .. }
        ));
        assert_eq!(gate(&row("\"v1\""), &host), Gate::Run);
    }
}
