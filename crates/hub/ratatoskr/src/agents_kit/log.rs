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
    /// What went wrong, for an allow because of an error (fail open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The most of a command the log keeps.
pub const CMD_CHARS: usize = 400;

/// Appends ENTRY to the log at PATH (its folder made when missing).
pub fn append(path: &Path, entry: &Entry) -> villa::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut entry = entry.clone();
    if entry.cmd.chars().count() > CMD_CHARS {
        entry.cmd = entry.cmd.chars().take(CMD_CHARS).collect();
    }
    let mut line = serde_json::to_string(&entry)
        .map_err(|e| villa::Error::internal("the hook's log line does not write").with_source(e))?;
    line.push('\n');
    let mut f = crate::fsio::append(path, true)?;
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
}

/// The counts of the log TEXT from SINCE_MS on (all without it). A line that does not read is skipped.
pub fn stats(text: &str, since_ms: Option<i64>) -> Stats {
    let mut s = Stats::default();
    for e in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .filter(|e| since_ms.is_none_or(|t| e.ts_ms >= t))
    {
        s.judged += 1;
        if e.error.is_some() {
            s.errors += 1;
        }
        if !e.rule.starts_with("deny") {
            continue;
        }
        s.refused += 1;
        *s.by_rule.entry(e.rule.clone()).or_default() += 1;
        let agent = match &e.agent_type {
            Some(t) => format!("{}/{t}", e.kind),
            None => e.kind.clone(),
        };
        *s.by_agent.entry(agent).or_default() += 1;
        if let Some(session) = &e.session {
            *s.by_session.entry(session.clone()).or_default() += 1;
        }
    }
    s
}

/// STATS as text, the biggest counts first.
pub fn render(stats: &Stats) -> String {
    let mut out = format!(
        "{} of {} refused; {} allowed because the hook failed\n",
        stats.refused, stats.judged, stats.errors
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
    Ok(days_from_civil(y, m, d) * 24 * hour)
}

/// The days from 1970-01-01 to Y-M-D (proleptic Gregorian; H. Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
