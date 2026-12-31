//! What a failed row keeps: the last lines of the files its helpers wrote (shown in the failure), and its whole logs as
//! files in an evidence folder that outlives the row's root.

use std::path::{Path, PathBuf};

/// How many lines of each kept file a failure shows.
const FAILURE_FILE_LINES: usize = 40;

/// How much of one warning or error line the evidence's text shows (the file has it whole).
const FAILURE_EVIDENCE_CHARS: usize = 400;

/// The last lines of the files a row's helpers write in its root: every `*.log` and `*.jsonl` of the root's top folder
/// (a mock agent's `--log`, the mock LLM's request log) and the replayer's `tmp/replay/misses.jsonl`.
pub(crate) fn kept_files(b: &saman::Blocking, root: &Path) -> String {
    let mut files: Vec<PathBuf> = eitri::fs::read_dir(b, root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "log" || x == "jsonl"))
        .collect();
    files.sort();
    files.push(root.join("tmp").join("replay").join("misses.jsonl"));
    let mut out = String::new();
    for f in files {
        let Ok(text) = eitri::fs::read_to_string(b, &f) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(FAILURE_FILE_LINES);
        let name = f.strip_prefix(root).unwrap_or(&f).display().to_string();
        out.push_str(&format!(
            "\nkept file {name} ({} lines), its last lines:\n{}",
            lines.len(),
            lines[from..].join("\n")
        ));
    }
    out
}

/// The files a failed row's evidence takes from ROOT: the root's own `*.log`, `*.err`, `*.jsonl` and `*.txt` (each hub's
/// stdout and stderr `NAME-N.log`, `spawn-NAME.err` and `spawn-conn-NAME.err` of the processes the row spawned, the mock
/// agents' and LLM's logs), and the log files and dumps (`*.jsonl` and `stacks-*.txt`) of the hub (`state/drgnx/hub/log/`,
/// named `hub-log-FILE`) and of each service it runs as a process (`state/drgnx/hub/service/NAME/`, named
/// `service-NAME-FILE`).
fn evidence_sources(b: &saman::Blocking, root: &Path) -> Vec<(String, PathBuf)> {
    let ours = |p: &Path, exts: &[&str]| {
        eitri::fs::is_file(b, p) && p.extension().is_some_and(|x| exts.iter().any(|e| x == *e))
    };
    let list = |dir: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = eitri::fs::read_dir(b, dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        v.sort();
        v
    };
    let mut out = Vec::new();
    for p in list(root) {
        if ours(&p, &["log", "err", "jsonl", "txt"]) {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            out.push((n.into_owned(), p));
        }
    }
    // the row's hub, and each hub that a command of the row rooted in a folder of ROOT (a recording's)
    let mut hubs = vec![(String::new(), root.to_path_buf())];
    for dir in list(root) {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        hubs.push((format!("{name}-"), dir.clone()));
    }
    let mut logs = Vec::new();
    for (under, at) in hubs {
        let hub = at.join("state").join("drgnx").join("hub");
        logs.push((format!("{under}hub-log"), hub.join("log")));
        for service in list(&hub.join("service")) {
            let name = service.file_name().unwrap_or_default().to_string_lossy();
            logs.push((format!("{under}service-{name}"), service));
        }
    }
    for (of, dir) in logs {
        for p in list(&dir) {
            let dump = p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("stacks-"));
            if ours(&p, &["jsonl"]) || (dump && ours(&p, &["txt"])) {
                let n = p.file_name().unwrap_or_default().to_string_lossy();
                out.push((format!("{of}-{n}"), p));
            }
        }
    }
    out
}

/// A failed row's evidence: [`evidence_sources`] of ROOT copied whole into `INTO/<NAME, `/` as `-`>/`, and the text a
/// failure shows: that folder, each file with its line count, and the last warnings and errors of each (a log's `WARN`
/// and `ERROR` lines). The root goes with the row, the folder stays.
pub(crate) fn keep_evidence(b: &saman::Blocking, root: &Path, name: &str, into: &Path) -> String {
    let sources = evidence_sources(b, root);
    if sources.is_empty() {
        return String::new();
    }
    let dir = into.join(name.replace('/', "-"));
    if let Err(e) = eitri::fs::create_dir_all(b, &dir) {
        return format!("\nevidence: cannot make {}: {e}", dir.display());
    }
    let mut out = format!("\nevidence of this row, whole files: {}", dir.display());
    for (file, from) in sources {
        let Ok(text) = eitri::fs::read_to_string(b, &from) else {
            continue;
        };
        let to = dir.join(&file);
        if let Err(e) = eitri::fs::write(b, &to, &text) {
            out.push_str(&format!("\n  {file}: not kept: {e}"));
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        out.push_str(&format!("\n  {} ({} lines)", to.display(), lines.len()));
        let bad: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| {
                l.contains("\"level\":\"WARN\"")
                    || l.contains("\"level\":\"ERROR\"")
                    || l.starts_with(" WARN ")
                    || l.starts_with("ERROR ")
                    || l.contains("panicked at")
            })
            .collect();
        let from = bad.len().saturating_sub(FAILURE_FILE_LINES);
        for l in &bad[from..] {
            let cut: String = l.chars().take(FAILURE_EVIDENCE_CHARS).collect();
            out.push_str(&format!("\n    {cut}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::exec::{Config, run_scenario};
    use std::path::PathBuf;

    /// A row that fails on purpose keeps, as whole files in the evidence folder, the logs of its root and the stderr of the
    /// process it spawned, and its failure text names the folder and shows the warnings and errors.
    #[test]
    fn a_failed_row_keeps_its_logs_and_its_helpers_stderr_as_files() {
        saman::entry(|b| {
            let evidence = tempfile::tempdir().unwrap();
            let cfg = Config {
                hub_bin: PathBuf::from("/nonexistent"),
                scenarios: PathBuf::from("/nonexistent"),
                evidence: evidence.path().to_path_buf(),
                watch: None,
            };
            let s = crate::scenario::parse(
                "{\"scenario\": \"t/fails-on-purpose\"}\n\
                 {\"do\": \"root\"}\n\
                 {\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"mkdir -p $0/state/drgnx/hub/log\", \"$ROOT\"], \"expect_code\": 0}\n\
                 {\"do\": \"write_file\", \"path\": \"$ROOT/h-1.log\", \"text\": \"first line\\n WARN control: a stall\\nlast line\\n\"}\n\
                 {\"do\": \"write_file\", \"path\": \"$ROOT/state/drgnx/hub/log/hub-1.jsonl\", \"text\": \"{\\\"level\\\":\\\"ERROR\\\",\\\"fields\\\":{\\\"message\\\":\\\"the start failed\\\"}}\\nan old line\\n\"}\n\
                 {\"do\": \"write_file\", \"path\": \"$ROOT/state/drgnx/hub/log/stacks-1.txt\", \"text\": \"== runtime workers ==\\n\"}\n\
                 {\"do\": \"spawn\", \"argv\": [\"/bin/sh\", \"-c\", \"echo helper-stderr >&2; echo ready\"], \"capture\": \"p\", \"capture_stdout\": {\"regex\": \"(\\\\w+)\", \"name\": \"r\"}}\n\
                 {\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"exit 0\"], \"expect_code\": 1}\n",
            )
            .unwrap();
            let e = run_scenario(b, &cfg, &s, &mut Vec::new()).unwrap_err();
            let dir = evidence.path().join("t-fails-on-purpose");
            assert!(
                e.contains(&dir.display().to_string()) && e.contains("the start failed"),
                "{e}"
            );
            let kept = |f: &str| eitri::fs::read_to_string(b, dir.join(f)).unwrap_or_default();
            assert_eq!(
                kept("h-1.log"),
                "first line\n WARN control: a stall\nlast line\n",
                "{e}"
            );
            assert!(kept("hub-log-hub-1.jsonl").contains("an old line"), "{e}");
            // the hub's dumps (one a timed-out `run` asked for, one a stall made) are kept whole
            assert!(
                kept("hub-log-stacks-1.txt").contains("runtime workers"),
                "{e}"
            );
            assert!(kept("spawn-p.err").contains("helper-stderr"), "{e}");
            assert!(e.contains(" WARN control: a stall"), "{e}");
        })
        .unwrap();
    }
}
