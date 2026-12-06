//! `recording export NAME --to DIR [--hooks SRC]`: a run as a repository fixture, or a folder of hook payloads with
//! neutral paths.  Nothing is left made when it refuses.

use std::path::Path;

use runstav::paths::Env;

/// The most a fixture may hold (bytes).
pub(super) const MAX_FIXTURE: u64 = 256 * 1024;

/// `export`: the exit code.
pub(super) fn run(env: &Env, name: &str, to: &Path, hooks: Option<&Path>) -> i32 {
    let run = super::find_run(name, env).unwrap_or_default();
    let made = match hooks {
        Some(src) => export_hooks(&run, src, to, None),
        None => export_run(&run, to),
    };
    annall::err_line(&format!("export: not built yet {made:?} {MAX_FIXTURE}"));
    1
}

/// The run RUN as a fixture in TO: its manifest (roots kept), `llm.jsonl`, `acp/`, `effects/` and
/// `bundle/transcript.json` as `transcript.json`, never `bundle/`; the roots in the streams become `$STATE`-style
/// names and `127.0.0.1:PORT` `$PORT`.  Refused: a run that is not `provenance: "mock"` when TO is under
/// `test/fixtures/recordings/`, one over 256 KiB, a TO that is not empty, a result the lint refuses.
pub(super) fn export_run(_run: &Path, _to: &Path) -> villa::Result<()> {
    Err(villa::Error::invalid("not built yet"))
}

/// The hook payloads of SRC in TO: each `*.json` with RUN's roots, the `cwd` the first payload names (`$WT`), the CLI
/// home a payload names (`$CLIHOME`) and HOME (`$HOME`) replaced.  Refused: a payload that still names a path in HOME's
/// parent folder (another user's folder, or HOME itself).
pub(super) fn export_hooks(
    _run: &Path,
    _src: &Path,
    _to: &Path,
    _home: Option<&str>,
) -> villa::Result<()> {
    Err(villa::Error::invalid("not built yet"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::recording::{Roots, manifest};
    use std::path::PathBuf;

    /// A run in DIR/run whose roots are DIR/r/{state,data,home,tmp}; PROVENANCE says what made it.
    fn make_run(dir: &Path, provenance: &str, llm: &str) -> PathBuf {
        let run = dir.join("run");
        std::fs::create_dir_all(run.join("acp")).unwrap();
        std::fs::create_dir_all(run.join("effects/1-4/files")).unwrap();
        std::fs::create_dir_all(run.join("bundle")).unwrap();
        let r = dir.join("r");
        let roots = Roots::new([
            ("$STATE", r.join("state").to_string_lossy().into_owned()),
            ("$DATA", r.join("data").to_string_lossy().into_owned()),
            ("$HOME", r.join("home").to_string_lossy().into_owned()),
            ("$TMP", r.join("tmp").to_string_lossy().into_owned()),
        ]);
        let m = manifest(provenance, "2026-12-06T10:00:00Z", "abc", "test", &roots);
        eitri::fs::write(run.join("manifest.json"), m.to_string()).unwrap();
        eitri::fs::write(run.join("llm.jsonl"), llm).unwrap();
        eitri::fs::write(
            run.join("acp/1.jsonl"),
            format!(
                "{{\"seq\":2,\"t_ms\":1,\"dir\":\"out\",\"msg\":{{\"cwd\":\"{}\",\"url\":\"http://127.0.0.1:41233/x\"}}}}\n",
                r.join("state/wt").display()
            ),
        )
        .unwrap();
        eitri::fs::write(run.join("effects/1-4/files/a.txt"), "hello\n").unwrap();
        eitri::fs::write(run.join("bundle/work.db"), "db").unwrap();
        eitri::fs::write(run.join("bundle/transcript.json"), "{\"entries\":[]}").unwrap();
        run
    }

    // Pattern D (files in a temp dir): a live run never becomes a repository fixture.
    #[test]
    fn export_refuses_a_live_run_under_fixtures() {
        let dir = tempfile::tempdir().unwrap();
        let run = make_run(dir.path(), "live", "{\"seq\":1}\n");
        let to = dir.path().join("test/fixtures/recordings/x");
        let e = export_run(&run, &to).unwrap_err();
        assert!(e.to_string().contains("not mock"), "{e}");
        assert!(!to.exists(), "nothing is left made");
    }

    // Pattern D (files in a temp dir): a fixture is small.
    #[test]
    fn export_refuses_over_256_kib() {
        let dir = tempfile::tempdir().unwrap();
        let pad = "a".repeat(300 * 1024);
        let run = make_run(
            dir.path(),
            "mock",
            &format!("{{\"seq\":1,\"pad\":\"{pad}\"}}\n"),
        );
        let to = dir.path().join("out");
        let e = export_run(&run, &to).unwrap_err();
        assert!(e.to_string().contains("256 KiB"), "{e}");
        assert!(!to.exists(), "nothing is left made");
    }

    // Pattern D (files in a temp dir): the bundle stays; the transcript, the streams and the manifest go, with neutral
    // paths and ports.
    #[test]
    fn export_never_copies_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let run = make_run(dir.path(), "mock", "{\"seq\":1}\n");
        let to = dir.path().join("out");
        export_run(&run, &to).unwrap();
        assert!(!to.join("bundle").exists());
        assert!(!to.join("work.db").exists());
        assert_eq!(
            eitri::fs::read_to_string(to.join("transcript.json")).unwrap(),
            "{\"entries\":[]}"
        );
        assert!(to.join("manifest.json").exists());
        assert!(to.join("llm.jsonl").exists());
        assert_eq!(
            eitri::fs::read_to_string(to.join("effects/1-4/files/a.txt")).unwrap(),
            "hello\n"
        );
        let acp = eitri::fs::read_to_string(to.join("acp/1.jsonl")).unwrap();
        assert!(acp.contains("$STATE/wt"), "{acp}");
        assert!(
            acp.contains("127.0.0.1:$PORT") || acp.contains("$PORT"),
            "{acp}"
        );
        assert!(!acp.contains(dir.path().to_str().unwrap()), "{acp}");
        // a second export into the same place is refused: it is not empty now
        let e = export_run(&run, &to).unwrap_err();
        assert!(e.to_string().contains("not empty"), "{e}");
    }

    // Pattern D (files in a temp dir): payloads leave with `$WT`, the run's roots, the CLI home and `$HOME`.
    #[test]
    fn export_hooks_neutralizes_roots_cwd_and_home() {
        let dir = tempfile::tempdir().unwrap();
        let run = make_run(dir.path(), "mock", "{\"seq\":1}\n");
        let src = dir.path().join("hooks/kimi");
        std::fs::create_dir_all(&src).unwrap();
        let home = dir.path().join("hm");
        let wt = home.join("work/scratch");
        let cli = dir.path().join("r/home/.kimi");
        eitri::fs::write(
            src.join("000001-SessionStart.json"),
            format!(
                "{{\"cwd\":\"{}\",\"transcript_path\":\"{}/s.jsonl\"}}",
                wt.display(),
                cli.display()
            ),
        )
        .unwrap();
        eitri::fs::write(
            src.join("000002-Stop.json"),
            format!(
                "{{\"cwd\":\"{}\",\"note\":\"{}/x\"}}",
                wt.display(),
                home.display()
            ),
        )
        .unwrap();
        let to = dir.path().join("out");
        export_hooks(&run, &src, &to, home.to_str()).unwrap();
        let first = eitri::fs::read_to_string(to.join("000001-SessionStart.json")).unwrap();
        assert!(first.contains("\"cwd\":\"$WT\""), "{first}");
        assert!(first.contains("$HOME/.kimi/s.jsonl"), "{first}");
        let second = eitri::fs::read_to_string(to.join("000002-Stop.json")).unwrap();
        assert!(second.contains("$HOME/x"), "{second}");
        assert!(!second.contains(dir.path().to_str().unwrap()), "{second}");
    }

    // Pattern D (files in a temp dir): a payload that keeps a home path is refused, and nothing is left made.
    #[test]
    fn export_hooks_refuses_a_path_it_cannot_make_neutral() {
        let dir = tempfile::tempdir().unwrap();
        let run = make_run(dir.path(), "mock", "{\"seq\":1}\n");
        let src = dir.path().join("hooks");
        std::fs::create_dir_all(&src).unwrap();
        // another user's folder next to HOME: HOME's parent stays in the text
        let home = dir.path().join("homes/me");
        let other = dir.path().join("homes/someone/.cache/x");
        eitri::fs::write(
            src.join("000001-Stop.json"),
            format!("{{\"cwd\":\"/srv/w\",\"other\":\"{}\"}}", other.display()),
        )
        .unwrap();
        let to = dir.path().join("out");
        let e = export_hooks(&run, &src, &to, home.to_str()).unwrap_err();
        assert!(e.to_string().contains("still names a path"), "{e}");
        assert!(!to.exists(), "nothing is left made");
    }
}
