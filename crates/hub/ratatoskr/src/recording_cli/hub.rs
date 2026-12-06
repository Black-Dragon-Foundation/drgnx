//! `recording start` and `recording stop`: a hub on a fresh root in record mode, and its end.  `spegill` stays the one
//! writer of a run's streams and manifest; these two only start and stop the hub, and `stop` fills `status`, `ended` and
//! `lint` of the manifest and writes `report.md`.

use std::path::Path;

use runstav::paths::Env;
use serde_json::Value;

use super::RecordingCommand;

/// One `agents run` against the run's hub: a line of `runs.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RunLine {
    pub script: String,
    pub exit: i64,
    pub session: Option<String>,
}

/// `complete` when the hub ended clean and every `agents run` against it exited 0, else `incomplete`.
pub(super) fn status_of(_hub_clean: bool, _runs: &[RunLine]) -> &'static str {
    "incomplete"
}

/// The lines of RUN's `runs.jsonl` (none when there is no file); a line that does not parse is a failed run.
pub(super) fn read_runs(_run: &Path) -> Vec<RunLine> {
    Vec::new()
}

/// The manifest of RUN with `status`, `ended` and `lint` set: written whole again, through a temporary file.
pub(super) fn finish_manifest(
    _run: &Path,
    _status: &str,
    _ended: &str,
    _lint: &[String],
) -> villa::Result<Value> {
    Err(villa::Error::invalid("not built yet"))
}

/// `recording start`: the exit code.
pub(super) fn start(_env: &Env, _cmd: &RecordingCommand) -> i32 {
    1
}

/// `recording stop NAME`: the exit code.
pub(super) fn stop(env: &Env, name: &str) -> i32 {
    let found = super::find_run(name, env);
    let root = found.as_deref().map(super::run_root);
    let runs = found.as_deref().map(read_runs).unwrap_or_default();
    let facts = super::report::gather(found.as_deref().unwrap_or(Path::new("")));
    let fin = found
        .as_deref()
        .map(|r| finish_manifest(r, status_of(false, &runs), "", &[]));
    annall::err_line(&format!(
        "recording stop {name}: not built yet {root:?} {} {fin:?}",
        super::report::render(&facts)
    ));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(exit: i64) -> RunLine {
        RunLine {
            script: "standard.toml".into(),
            exit,
            session: Some("a1".into()),
        }
    }

    // Pattern D (pure): `complete` needs a clean hub and every run at 0.
    #[test]
    fn status_is_complete_only_for_a_clean_hub_and_clean_runs() {
        assert_eq!(status_of(true, &[line(0), line(0)]), "complete");
        assert_eq!(status_of(true, &[]), "complete");
        assert_eq!(status_of(true, &[line(0), line(1)]), "incomplete");
        assert_eq!(status_of(false, &[line(0)]), "incomplete");
    }

    // Pattern D (files in a temp dir): the lines come from the file; a bad line is a failed run.
    #[test]
    fn the_run_lines_are_read_and_a_bad_one_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_runs(dir.path()), vec![]);
        eitri::fs::write(
            dir.path().join("runs.jsonl"),
            "{\"script\":\"a.toml\",\"exit\":0,\"session\":\"s1\"}\nnot json\n",
        )
        .unwrap();
        let runs = read_runs(dir.path());
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].script, "a.toml");
        assert_eq!(runs[0].session.as_deref(), Some("s1"));
        assert_eq!(runs[1].exit, 1, "{runs:?}");
    }

    // Pattern D (files in a temp dir): stop fills what the hub left open, and keeps the rest of the manifest.
    #[test]
    fn stop_fills_status_ended_and_lint_in_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        eitri::fs::write(
            dir.path().join("manifest.json"),
            r#"{"format":"drgnx-recording","version":1,"status":"incomplete","started":"2026-12-06T10:00:00Z","provenance":"mock"}"#,
        )
        .unwrap();
        let m = finish_manifest(
            dir.path(),
            "complete",
            "2026-12-06T10:05:00Z",
            &["llm.jsonl:1: key-prefix (sk-o…)".into()],
        )
        .unwrap();
        assert_eq!(m["status"], "complete");
        assert_eq!(m["ended"], "2026-12-06T10:05:00Z");
        assert_eq!(m["lint"][0], "llm.jsonl:1: key-prefix (sk-o…)");
        assert_eq!(m["provenance"], "mock");
        let read: Value = serde_json::from_str(
            &eitri::fs::read_to_string(dir.path().join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(read, m);
    }
}
