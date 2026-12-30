//! The hook's log, `<state>/hub/agents-hook.jsonl`: one JSON line per judged call (its event, its rule and every rule
//! that fired, the agent's kind and type, its session, the folder and the command's first 400 characters), and its
//! counts for `agents hook stats`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The log's file in the hub's state folder.
pub fn path(state: &Path) -> PathBuf {
    state.join("hub").join("agents-hook.jsonl")
}

/// The rule of a command that was allowed because the hub's answer was late.
pub const LATE: &str = "allow-late";

/// The event of a call of a drgnx tool: it is counted and never judged.
pub const PRE_MCP: &str = "pre-mcp";

/// The bridge's log, `<state>/hub/agents-bridge.jsonl`: one [`Call`] for each tool call an outside agent's bridge
/// got an answer to.
pub fn calls_path(state: &Path) -> PathBuf {
    state.join("hub").join("agents-bridge.jsonl")
}

/// One judged command.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Entry {
    /// When, in milliseconds since the epoch.
    pub ts_ms: i64,
    /// The hook's event (`pre-bash`, `post-edit`, …).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event: String,
    pub rule: String,
    /// Every rule that fired on the command, the winner first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fired: Vec<String>,
    /// The agent CLI (`claude`, `opencode`).
    pub kind: String,
    /// The agent's type, for a subagent (`builder`); none for the main session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub cmd: String,
    /// The agent CLI's tool name, a name only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// What went wrong, for an allow because of an error (fail open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What became of the mark of a drgnx call: `sent`, `dropped` (no live bridge), `late` or `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// How long sending the mark took, in microseconds: what the hook added to the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_us: Option<u64>,
}

/// The hub's count of the marks, `<state>/hub/agents-marks.jsonl`: one [`Mark`] for each call of an outside agent's
/// bridge, and one for each mark that came late.
pub fn marks_path(state: &Path) -> PathBuf {
    state.join("hub").join("agents-marks.jsonl")
}

/// What became of one call's mark: a word only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Mark {
    pub ts_ms: i64,
    pub what: String,
}

/// Appends MARK to the count at PATH ([`marks_path`]).
pub fn append_mark(b: &saman::Blocking, path: &Path, mark: &Mark) -> villa::Result<()> {
    append_line(b, path, mark)
}

/// Counts the lines of the hub's count MARKS into STATS, from SINCE_MS on. A line that does not read is skipped.
pub fn add_marks(stats: &mut Stats, marks: &str, since_ms: Option<i64>) {
    for m in marks
        .lines()
        .filter_map(|l| serde_json::from_str::<Mark>(l).ok())
        .filter(|m| since_ms.is_none_or(|t| m.ts_ms >= t))
    {
        *stats.marks.entry(m.what).or_default() += 1;
    }
}

/// The times of a set of marks, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Times {
    pub count: u64,
    pub median: u64,
    pub p95: u64,
    pub max: u64,
}

fn times(mut all: Vec<u64>) -> Times {
    all.sort_unstable();
    // the nearest rank: the smallest time that PERCENT of them do not pass
    let at = |percent: usize| {
        all.get((all.len() * percent).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or_default()
    };
    Times {
        count: all.len() as u64,
        median: at(50),
        p95: at(95),
        max: at(100),
    }
}

/// The most of a command the log keeps.
pub const CMD_CHARS: usize = 400;

/// The most bytes of a log: the line that finds it this large first moves it to `NAME.1`, in place of the one before, and
/// starts a new one. So each log keeps between one and two times this much.
pub const LOG_MAX: u64 = 8 << 20;

/// PATH with END after its name.
fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// The file that holds the older half of the log at PATH.
fn older(path: &Path) -> PathBuf {
    beside(path, ".1")
}

/// The log at PATH, the older half first; empty when there is none.
pub fn read(b: &saman::Blocking, path: &Path) -> std::io::Result<String> {
    let mut out = String::new();
    for p in [older(path), path.to_path_buf()] {
        match eitri::fs::read_to_string(b, &p) {
            Ok(t) => out.push_str(&t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Appends ENTRY to the log at PATH (its folder made when missing). A secret in the command is not kept.
pub fn append(b: &saman::Blocking, path: &Path, entry: &Entry) -> villa::Result<()> {
    let mut entry = entry.clone();
    // before the cut: a secret that is cut short may not look like one
    entry.cmd = runstav::secrets::redact(&entry.cmd);
    if entry.cmd.chars().count() > CMD_CHARS {
        entry.cmd = entry.cmd.chars().take(CMD_CHARS).collect();
    }
    append_line(b, path, &entry)
}

/// Appends CALL to the bridge's log at PATH ([`calls_path`]).
pub fn append_call(b: &saman::Blocking, path: &Path, call: &Call) -> villa::Result<()> {
    append_line(b, path, call)
}

fn append_line(b: &saman::Blocking, path: &Path, value: &impl Serialize) -> villa::Result<()> {
    if let Some(dir) = path.parent() {
        eitri::fs::create_dir_all(b, dir)?;
    }
    let mut line = serde_json::to_string(value)
        .map_err(|e| villa::Error::internal("the log line does not write").with_source(e))?;
    line.push('\n');
    // one writer at a time looks at the size, moves and writes: two that both move a full log lose its older half
    let lock = eitri::open_lock(b, &beside(path, ".lock"), 0o600)?;
    lock.lock()?;
    if eitri::fs::metadata(b, path).is_ok_and(|m| m.len() >= LOG_MAX) {
        eitri::fs::rename_unsynced(b, path, older(path))?;
    }
    let mut f = eitri::fs::append(b, path, true)?;
    f.write_all(line.as_bytes())?;
    Ok(())
}

/// The counts of a log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    /// Commands judged.
    pub judged: u64,
    /// Commands refused.
    pub refused: u64,
    /// Refusals by rule.
    pub by_rule: BTreeMap<String, u64>,
    /// Refusals by agent: the kind, and `KIND/TYPE` for a subagent.
    pub by_agent: BTreeMap<String, u64>,
    /// Refusals by session.
    pub by_session: BTreeMap<String, u64>,
    /// Allows because the hook failed.
    pub errors: u64,
    /// Allows because the hub answered late: at the deadline, or not asked while the hub owed an answer.
    pub late: u64,
    /// Calls by agent (the key of `by_agent`): drgnx's and the built-in ones.
    pub callers: BTreeMap<String, Uses>,
    /// The bridge's calls by `TOOL OP`.
    pub ops: BTreeMap<String, OpCalls>,
    /// The hub's count of the calls of outside agents by what their mark said (`joined`, `no mark`, …).
    pub marks: BTreeMap<String, u64>,
    /// The marks the hook sent, by what became of them.
    pub sent: BTreeMap<String, u64>,
    /// What sending them added to the calls.
    pub mark_times: Times,
    /// The faults the hub found in the records of outside agents (empty is right); none when it was not asked or did not
    /// answer.
    pub record_faults: Option<Vec<String>>,
}

/// One agent's calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Uses {
    pub drgnx: u64,
    pub search: u64,
    pub read: u64,
    pub edit: u64,
    pub shell: u64,
}

/// The calls of one tool and op, and how many of them answered with an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OpCalls {
    pub calls: u64,
    pub errors: u64,
}

/// One call the bridge answered: names only, no arguments and no text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Call {
    pub ts_ms: i64,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(default)]
    pub failed: bool,
}

/// Counts the lines of the bridge's log CALLS into STATS, from SINCE_MS on. A line that does not read is skipped.
pub fn add_calls(stats: &mut Stats, calls: &str, since_ms: Option<i64>) {
    for c in calls
        .lines()
        .filter_map(|l| serde_json::from_str::<Call>(l).ok())
        .filter(|c| since_ms.is_none_or(|t| c.ts_ms >= t))
    {
        let name = match &c.op {
            Some(op) => format!("{} {op}", c.tool),
            None => c.tool,
        };
        let n = stats.ops.entry(name).or_default();
        n.calls += 1;
        n.errors += u64::from(c.failed);
    }
}

/// The column of [`Uses`] that a call of this EVENT and TOOL is one of; `None`: it is not counted (a `post-` event is
/// the same call again).
fn column<'a>(uses: &'a mut Uses, event: &str, tool: Option<&str>) -> Option<&'a mut u64> {
    match event {
        PRE_MCP => Some(&mut uses.drgnx),
        "pre-bash" | "pre-monitor" => Some(&mut uses.shell),
        "pre-edit" => Some(&mut uses.edit),
        "pre-grep" if tool == Some("Read") => Some(&mut uses.read),
        "pre-grep" => Some(&mut uses.search),
        _ => None,
    }
}

/// The counts of the log TEXT from SINCE_MS on (all without it). A line that does not read is skipped.
pub fn stats(text: &str, since_ms: Option<i64>) -> Stats {
    let mut s = Stats::default();
    let mut took = Vec::new();
    for e in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .filter(|e| since_ms.is_none_or(|t| e.ts_ms >= t))
    {
        let agent = match &e.agent_type {
            Some(t) => format!("{}/{t}", e.kind),
            None => e.kind.clone(),
        };
        let mut uses = s.callers.get(&agent).copied().unwrap_or_default();
        if let Some(n) = column(&mut uses, &e.event, e.tool.as_deref()) {
            *n += 1;
            s.callers.insert(agent.clone(), uses);
        }
        if let Some(mark) = &e.mark {
            *s.sent.entry(mark.clone()).or_default() += 1;
            took.extend(e.mark_us);
        }
        // a drgnx call is counted, not judged
        if e.event == PRE_MCP {
            continue;
        }
        s.judged += 1;
        if e.error.is_some() {
            s.errors += 1;
        }
        if e.rule == LATE {
            s.late += 1;
        }
        if !e.rule.starts_with("deny") {
            continue;
        }
        s.refused += 1;
        *s.by_rule.entry(e.rule.clone()).or_default() += 1;
        *s.by_agent.entry(agent).or_default() += 1;
        if let Some(session) = &e.session {
            *s.by_session.entry(session.clone()).or_default() += 1;
        }
    }
    s.mark_times = times(took);
    s
}

/// STATS as text, the biggest counts first.
pub fn render(stats: &Stats) -> String {
    let mut out = format!(
        "{} of {} refused; {} allowed because the hook failed; {} allowed because the hub answered late\n",
        stats.refused, stats.judged, stats.errors, stats.late
    );
    for (title, counts) in [
        ("by rule", &stats.by_rule),
        ("by agent", &stats.by_agent),
        ("by session", &stats.by_session),
    ] {
        if counts.is_empty() {
            continue;
        }
        let mut rows: Vec<(&String, &u64)> = counts.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        out.push_str(&format!("{title}:\n"));
        for (name, n) in rows {
            out.push_str(&format!("  {n:>6}  {name}\n"));
        }
    }
    if !stats.callers.is_empty() {
        out.push_str("calls by agent (drgnx's tools and the built-in ones):\n");
        for (name, u) in &stats.callers {
            let all = u.drgnx + u.search + u.read + u.edit + u.shell;
            out.push_str(&format!(
                "  {name}: drgnx {}, search {}, read {}, edit {}, shell {}; drgnx {}%\n",
                u.drgnx,
                u.search,
                u.read,
                u.edit,
                u.shell,
                (u.drgnx * 100 + all / 2) / all.max(1)
            ));
        }
    }
    if !stats.marks.is_empty() {
        out.push_str("outside agents' calls by their mark:\n");
        for (name, n) in &stats.marks {
            out.push_str(&format!("  {n:>6}  {name}\n"));
        }
    }
    if !stats.sent.is_empty() {
        out.push_str("marks the hook sent:\n");
        for (name, n) in &stats.sent {
            out.push_str(&format!("  {n:>6}  {name}\n"));
        }
        let t = stats.mark_times;
        let ms = |us: u64| format!("{}.{} ms", us / 1000, us % 1000 / 100);
        out.push_str(&format!(
            "time added to a call: median {}, 95% {}, most {}\n",
            ms(t.median),
            ms(t.p95),
            ms(t.max)
        ));
    }
    match &stats.record_faults {
        None => out.push_str("records of agents: not checked (the hub did not answer)\n"),
        Some(faults) if faults.is_empty() => out.push_str(
            "records of agents: no fault (no name at two ids, no id with two live processes, no helper with two ids)\n",
        ),
        Some(faults) => {
            out.push_str(&format!("records of agents: {} faults\n", faults.len()));
            for fault in faults {
                out.push_str(&format!("  {fault}\n"));
            }
        }
    }
    if !stats.ops.is_empty() {
        out.push_str("drgnx calls by tool and op:\n");
        for (name, n) in &stats.ops {
            out.push_str(&format!(
                "  {name}: {} calls, {} errors\n",
                n.calls, n.errors
            ));
        }
    }
    out
}

/// `--since D`: a day (`2026-11-28`, from its midnight UTC) or a span back from NOW_MS (`24h`, `7d`), in milliseconds.
pub fn since(text: &str, now_ms: i64) -> villa::Result<i64> {
    let bad = || {
        villa::Error::invalid(format!(
            "--since takes a day (2026-11-28) or a span back (24h, 7d), not `{text}`"
        ))
    };
    let hour = 3_600_000;
    if let Some((n, unit)) = text.split_at_checked(text.len().saturating_sub(1))
        && let Ok(n) = n.parse::<i64>()
    {
        return match unit {
            "h" => Ok(now_ms - n * hour),
            "d" => Ok(now_ms - n * 24 * hour),
            _ => Err(bad()),
        };
    }
    let parts: Vec<&str> = text.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        return Err(bad());
    };
    let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<i64>(), d.parse::<i64>()) else {
        return Err(bad());
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    Ok(stund::days_from_civil(y, m, d) * 24 * hour)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log at its limit moves aside and a new one starts; both are read, and no third one grows.
    #[test]
    fn a_log_keeps_two_halves_and_no_more() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("hub").join("x.jsonl");
        saman::entry(|b| {
            let full = "x".repeat(super::LOG_MAX as usize);
            for round in ["a", "b"] {
                eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                eitri::fs::write(b, &p, format!("{round}{full}\n")).unwrap();
                append_line(b, &p, &round).unwrap();
                // the full log was moved, and the new line starts the next one
                let next = eitri::fs::read_to_string(b, &p).unwrap();
                assert_eq!(next, format!("\"{round}\"\n"));
            }
            let held = super::read(b, &p).unwrap();
            assert!(
                held.starts_with('b') && held.ends_with("\n\"b\"\n"),
                "{}",
                held.len()
            );
            assert!(held.len() < 2 * super::LOG_MAX as usize);
        })
        .unwrap();
    }

    /// Many hooks at one full log: one moves it, and no line and no half is lost.
    #[test]
    fn hooks_that_meet_at_a_full_log_lose_nothing() {
        const HOOKS: usize = 8;
        for _ in 0..40 {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("x.jsonl");
            let full = "x".repeat(super::LOG_MAX as usize);
            let path = p.clone();
            saman::entry(|b| eitri::fs::write(b, &path, &full).unwrap()).unwrap();
            let start = std::sync::Arc::new(std::sync::Barrier::new(HOOKS));
            let (done, ended) = std::sync::mpsc::channel();
            for i in 0..HOOKS {
                let (p, start, done) = (p.clone(), start.clone(), done.clone());
                saman::spawn_thread("log-hook", move |b| {
                    start.wait();
                    done.send(append_line(b, &p, &i)).unwrap();
                })
                .unwrap();
            }
            drop(done);
            for r in ended {
                r.unwrap();
            }
            let held = saman::entry(|b| super::read(b, &p).unwrap()).unwrap();
            assert!(
                held.starts_with(&full),
                "the full log is gone: {}",
                held.len()
            );
            assert_eq!(held[full.len()..].lines().count(), HOOKS);
        }
    }

    #[test]
    fn a_secret_of_a_command_is_not_kept() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.jsonl");
        let secret = ["sk-", "A1b2C3d4E5f6G7h8I9j0"].concat();
        let entry = Entry {
            cmd: format!("curl -H 'x: {secret}' https://example.org"),
            ..Entry::default()
        };
        let held = saman::entry(|b| {
            super::append(b, &p, &entry).unwrap();
            super::read(b, &p).unwrap()
        })
        .unwrap();
        assert!(
            !held.contains(&secret) && held.contains("[redacted:"),
            "{held}"
        );
        assert!(held.contains("https://example.org"), "{held}");
    }

    fn line(event: &str, tool: &str, agent: Option<&str>) -> String {
        let e = Entry {
            ts_ms: 10,
            event: event.into(),
            rule: "allow".into(),
            kind: "claude".into(),
            agent_type: agent.map(str::to_owned),
            tool: Some(tool.into()),
            ..Entry::default()
        };
        serde_json::to_string(&e).expect("a log line")
    }

    /// A call with no agent type is the main agent's; a `post-` event is not counted twice.
    #[test]
    fn stats_show_each_caller_its_drgnx_and_built_in_calls() {
        let text = [
            line("pre-mcp", "mcp__drgnx__code", None),
            line("pre-mcp", "mcp__drgnx__work", None),
            line("pre-bash", "Bash", None),
            line("post-bash", "Bash", None),
            line("pre-grep", "Read", Some("builder")),
            line("pre-grep", "Grep", Some("builder")),
            line("pre-edit", "Edit", Some("builder")),
            line("pre-mcp", "mcp__drgnx__code", Some("builder")),
        ]
        .join("\n");
        let s = stats(&text, None);
        assert_eq!(
            s.callers.get("claude"),
            Some(&Uses {
                drgnx: 2,
                shell: 1,
                ..Uses::default()
            })
        );
        assert_eq!(
            s.callers.get("claude/builder"),
            Some(&Uses {
                drgnx: 1,
                search: 1,
                read: 1,
                edit: 1,
                shell: 0
            })
        );
        assert_eq!(s.judged, 5, "a counted drgnx call is no judged command");
        let text = render(&s);
        for row in [
            "claude: drgnx 2, search 0, read 0, edit 0, shell 1; drgnx 67%",
            "claude/builder: drgnx 1, search 1, read 1, edit 1, shell 0; drgnx 25%",
        ] {
            assert!(text.contains(row), "{text}");
        }
    }

    #[test]
    fn stats_count_the_bridge_calls_and_errors_by_op() {
        let calls = [
            r#"{"ts_ms":10,"tool":"code","op":"read","failed":false}"#,
            r#"{"ts_ms":11,"tool":"code","op":"read","failed":true}"#,
            r#"{"ts_ms":12,"tool":"tools","failed":false}"#,
            r#"{"ts_ms":1,"tool":"code","op":"read","failed":true}"#,
        ]
        .join("\n");
        let mut s = Stats::default();
        add_calls(&mut s, &calls, Some(5));
        assert_eq!(
            s.ops.get("code read"),
            Some(&OpCalls {
                calls: 2,
                errors: 1
            })
        );
        assert_eq!(
            s.ops.get("tools"),
            Some(&OpCalls {
                calls: 1,
                errors: 0
            })
        );
        let text = render(&s);
        assert!(text.contains("code read: 2 calls, 1 errors"), "{text}");
    }
}
