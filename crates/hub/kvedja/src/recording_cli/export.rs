//! `recording export NAME --to DIR [--hooks SRC]`: a run as a repository fixture, or a folder of hook payloads with
//! neutral paths.  Nothing is left made when it refuses.

use std::path::{Path, PathBuf};

use runstav::paths::Env;

/// The most a fixture may hold (bytes).
pub(super) const MAX_FIXTURE: u64 = 256 * 1024;

/// `export`: the exit code.
pub(super) fn run(
    b: &saman::Blocking,
    env: &Env,
    name: &str,
    to: &Path,
    hooks: Option<&Path>,
) -> i32 {
    let Some(run) = super::find_run(b, name, env) else {
        annall::err_line(&format!(
            "ratatoskr recording export: no recording named {name}"
        ));
        return 1;
    };
    let made = match hooks {
        Some(src) => export_hooks(b, &run, src, to, env.home()),
        None => export_run(b, &run, to),
    };
    match made {
        Ok(()) => {
            annall::out_line(&format!("exported to {}", to.display()));
            0
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr recording export: {e}"));
            1
        }
    }
}

/// TO as a place to export into: absent or an empty folder.
fn fresh(b: &saman::Blocking, to: &Path) -> villa::Result<()> {
    match eitri::fs::read_dir(b, to) {
        Ok(mut d) => match d.next() {
            Some(_) => Err(villa::Error::invalid(format!(
                "{} is not empty",
                to.display()
            ))),
            None => Ok(()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(villa::Error::invalid(format!("{}: {e}", to.display()))),
    }
}

/// The files under DIR as `(path relative to DIR, size)`, folders first-to-last in name order.
fn walk(
    b: &saman::Blocking,
    dir: &Path,
    rel: &str,
    out: &mut Vec<(String, u64)>,
) -> villa::Result<()> {
    let mut names: Vec<(String, bool, u64)> = Vec::new();
    for e in eitri::fs::read_dir(b, dir)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", dir.display())))?
        .filter_map(Result::ok)
    {
        let meta = e
            .metadata()
            .map_err(|err| villa::Error::invalid(format!("{}: {err}", dir.display())))?;
        if let Ok(n) = e.file_name().into_string() {
            names.push((n, meta.is_dir(), meta.len()));
        }
    }
    names.sort();
    for (n, is_dir, len) in names {
        let path = if rel.is_empty() {
            n.clone()
        } else {
            format!("{rel}/{n}")
        };
        if is_dir {
            walk(b, &dir.join(&n), &path, out)?;
        } else {
            out.push((path, len));
        }
    }
    Ok(())
}

/// The manifest's roots as `(path, name)` pairs for [`runstav::recording::neutral_paths`].
fn root_pairs(b: &saman::Blocking, run: &Path) -> villa::Result<Vec<(PathBuf, String)>> {
    let m = runstav::recording::read_manifest(b, run)?;
    Ok(m["roots"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(n, p)| Some((PathBuf::from(p.as_str()?), n.clone())))
        .collect())
}

/// Write FILES (relative path, bytes) under TO.
fn put(b: &saman::Blocking, to: &Path, files: &[(String, Vec<u8>)]) -> villa::Result<()> {
    for (rel, bytes) in files {
        let path = to.join(rel);
        if let Some(parent) = path.parent() {
            eitri::fs::create_dir_all(b, parent)
                .map_err(|e| villa::Error::invalid(format!("{}: {e}", parent.display())))?;
        }
        eitri::fs::write(b, &path, bytes)?;
    }
    Ok(())
}

/// The run RUN as a fixture in TO: its manifest (roots kept), `llm.jsonl`, `acp/`, `effects/` and
/// `bundle/transcript.json` as `transcript.json`, never `bundle/`; the roots in the streams become `$STATE`-style
/// names and `127.0.0.1:PORT` `$PORT`.  Refused: a run that is not `provenance: "mock"` when TO is under
/// `test/fixtures/recordings/`, one over 256 KiB, a TO that is not empty, a result the lint refuses.
pub(super) fn export_run(b: &saman::Blocking, run: &Path, to: &Path) -> villa::Result<()> {
    let manifest = runstav::recording::read_manifest(b, run)?;
    let provenance = manifest["provenance"].as_str().unwrap_or("?");
    if runstav::recording::under_fixtures(to) && provenance != "mock" {
        return Err(villa::Error::invalid(format!(
            "the run's provenance is {provenance}, not mock: only a mock run is a repository fixture"
        )));
    }
    fresh(b, to)?;
    let mut found = Vec::new();
    walk(b, run, "", &mut found)?;
    let wanted = |rel: &str| {
        rel == "manifest.json"
            || rel == "llm.jsonl"
            || rel == "bundle/transcript.json"
            || rel.starts_with("acp/")
            || rel.starts_with("effects/")
    };
    let found: Vec<(String, u64)> = found.into_iter().filter(|(r, _)| wanted(r)).collect();
    let total: u64 = found.iter().map(|(_, n)| n).sum();
    if total > MAX_FIXTURE {
        return Err(villa::Error::invalid(format!(
            "the run holds {total} bytes, over 256 KiB: a fixture is small"
        )));
    }
    let findings = runstav::recording::lint_run(b, run)?;
    if let Some(f) = findings.first() {
        return Err(villa::Error::invalid(format!(
            "the lint refuses the run ({} finding, the first: {f})",
            findings.len()
        )));
    }
    let pairs = root_pairs(b, run)?;
    let map: Vec<(&Path, &str)> = pairs
        .iter()
        .map(|(p, n)| (p.as_path(), n.as_str()))
        .collect();
    let mut out = Vec::new();
    for (rel, _) in &found {
        let bytes = eitri::fs::read(b, run.join(rel))
            .map_err(|e| villa::Error::invalid(format!("{rel}: {e}")))?;
        let text_file = rel.ends_with(".jsonl") || rel.ends_with(".json");
        let bytes = match (rel.as_str(), text_file, String::from_utf8(bytes)) {
            // the manifest keeps its roots: they say what the names stand for
            ("manifest.json", _, Ok(t)) => t.into_bytes(),
            (_, true, Ok(t)) => {
                runstav::recording::ports(&runstav::recording::neutral_paths(&t, &map)).into_bytes()
            }
            (_, _, Ok(t)) => t.into_bytes(),
            (_, _, Err(e)) => e.into_bytes(),
        };
        let name = if rel == "bundle/transcript.json" {
            "transcript.json"
        } else {
            rel
        };
        out.push((name.to_owned(), bytes));
    }
    put(b, to, &out)
}

/// The hook payloads of SRC in TO: each `*.json` with RUN's roots, the `cwd` the first payload names (`$WT`), the CLI
/// home a payload names (`$CLIHOME`) and HOME (`$HOME`) replaced.  Refused: a payload that still names a path in HOME's
/// parent folder (another user's folder, or HOME itself).
pub(super) fn export_hooks(
    b2: &saman::Blocking,
    run: &Path,
    src: &Path,
    to: &Path,
    home: Option<&str>,
) -> villa::Result<()> {
    fresh(b2, to)?;
    let mut names: Vec<String> = eitri::fs::read_dir(b2, src)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", src.display())))?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    let mut texts = Vec::new();
    for n in &names {
        let t = eitri::fs::read_to_string(b2, src.join(n))
            .map_err(|e| villa::Error::invalid(format!("{n}: {e}")))?;
        texts.push(t);
    }
    // the first payload's working folder is the scratch worktree of the run
    let cwd = texts
        .first()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .and_then(|v| v["cwd"].as_str().map(PathBuf::from));
    let mut pairs = root_pairs(b2, run)?;
    if let Some(c) = cwd {
        pairs.push((c, "$WT".to_owned()));
    }
    if let Some(h) = home {
        pairs.push((PathBuf::from(h), "$HOME".to_owned()));
    }
    let map: Vec<(&Path, &str)> = pairs
        .iter()
        .map(|(p, n)| (p.as_path(), n.as_str()))
        .collect();
    // another user's folder next to HOME can not be named: the payload is refused
    let beside = home
        .map(Path::new)
        .and_then(Path::parent)
        .filter(|p| p.as_os_str().len() > 1)
        .map(|p| format!("{}/", p.display()));
    let mut out = Vec::new();
    for (n, t) in names.iter().zip(&texts) {
        let neutral = runstav::recording::neutral_paths(t, &map);
        if let Some(b) = beside.as_deref().filter(|b| neutral.contains(*b)) {
            return Err(villa::Error::invalid(format!(
                "{n} still names a path under {b} that is not neutral"
            )));
        }
        out.push((n.clone(), neutral.into_bytes()));
    }
    put(b2, to, &out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::recording::{Roots, manifest};
    use std::path::PathBuf;

    /// A run in DIR/run whose roots are DIR/r/{state,data,home,tmp}; PROVENANCE says what made it.
    fn make_run(b: &saman::Blocking, dir: &Path, provenance: &str, llm: &str) -> PathBuf {
        let run = dir.join("run");
        eitri::fs::create_dir_all(b, run.join("acp")).unwrap();
        eitri::fs::create_dir_all(b, run.join("effects/1-4/files")).unwrap();
        eitri::fs::create_dir_all(b, run.join("bundle")).unwrap();
        let r = dir.join("r");
        let roots = Roots::new([
            ("$STATE", r.join("state").to_string_lossy().into_owned()),
            ("$DATA", r.join("data").to_string_lossy().into_owned()),
            ("$HOME", r.join("home").to_string_lossy().into_owned()),
            ("$TMP", r.join("tmp").to_string_lossy().into_owned()),
        ]);
        let m = manifest(provenance, "2026-12-06T10:00:00Z", "abc", "test", &roots);
        eitri::fs::write(b, run.join("manifest.json"), m.to_string()).unwrap();
        eitri::fs::write(b, run.join("llm.jsonl"), llm).unwrap();
        eitri::fs::write(b,
            run.join("acp/1.jsonl"),
            format!(
                "{{\"seq\":2,\"t_ms\":1,\"dir\":\"out\",\"msg\":{{\"cwd\":\"{}\",\"url\":\"http://127.0.0.1:41233/x\"}}}}\n",
                r.join("state/wt").display()
            ),
        )
        .unwrap();
        eitri::fs::write(b, run.join("effects/1-4/files/a.txt"), "hello\n").unwrap();
        eitri::fs::write(b, run.join("bundle/work.db"), "db").unwrap();
        eitri::fs::write(b, run.join("bundle/transcript.json"), "{\"entries\":[]}").unwrap();
        run
    }

    // Pattern D (files in a temp dir): a live run never becomes a repository fixture.
    #[test]
    fn export_refuses_a_live_run_under_fixtures() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let run = make_run(b, dir.path(), "live", "{\"seq\":1}\n");
            let to = dir.path().join("test/fixtures/recordings/x");
            let e = export_run(b, &run, &to).unwrap_err();
            assert!(e.to_string().contains("not mock"), "{e}");
            assert!(!eitri::fs::present(b, &to), "nothing is left made");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): a fixture is small.
    #[test]
    fn export_refuses_over_256_kib() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let pad = "a".repeat(300 * 1024);
            let run = make_run(
                b,
                dir.path(),
                "mock",
                &format!("{{\"seq\":1,\"pad\":\"{pad}\"}}\n"),
            );
            let to = dir.path().join("out");
            let e = export_run(b, &run, &to).unwrap_err();
            assert!(e.to_string().contains("256 KiB"), "{e}");
            assert!(!eitri::fs::present(b, &to), "nothing is left made");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): the bundle stays; the transcript, the streams and the manifest go, with neutral
    // paths and ports.
    #[test]
    fn export_never_copies_the_bundle() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let run = make_run(b, dir.path(), "mock", "{\"seq\":1}\n");
            let to = dir.path().join("out");
            export_run(b, &run, &to).unwrap();
            assert!(!eitri::fs::present(b, to.join("bundle")));
            assert!(!eitri::fs::present(b, to.join("work.db")));
            assert_eq!(
                eitri::fs::read_to_string(b, to.join("transcript.json")).unwrap(),
                "{\"entries\":[]}"
            );
            assert!(eitri::fs::present(b, to.join("manifest.json")));
            assert!(eitri::fs::present(b, to.join("llm.jsonl")));
            assert_eq!(
                eitri::fs::read_to_string(b, to.join("effects/1-4/files/a.txt")).unwrap(),
                "hello\n"
            );
            let acp = eitri::fs::read_to_string(b, to.join("acp/1.jsonl")).unwrap();
            assert!(acp.contains("$STATE/wt"), "{acp}");
            assert!(
                acp.contains("127.0.0.1:$PORT") || acp.contains("$PORT"),
                "{acp}"
            );
            assert!(!acp.contains(dir.path().to_str().unwrap()), "{acp}");
            // a second export into the same place is refused: it is not empty now
            let e = export_run(b, &run, &to).unwrap_err();
            assert!(e.to_string().contains("not empty"), "{e}");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): payloads leave with `$WT`, the run's roots, the CLI home and `$HOME`.
    #[test]
    fn export_hooks_neutralizes_roots_cwd_and_home() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let run = make_run(b, dir.path(), "mock", "{\"seq\":1}\n");
            let src = dir.path().join("hooks/kimi");
            eitri::fs::create_dir_all(b, &src).unwrap();
            let home = dir.path().join("hm");
            let wt = home.join("work/scratch");
            let cli = dir.path().join("r/home/.kimi");
            eitri::fs::write(
                b,
                src.join("000001-SessionStart.json"),
                format!(
                    "{{\"cwd\":\"{}\",\"transcript_path\":\"{}/s.jsonl\"}}",
                    wt.display(),
                    cli.display()
                ),
            )
            .unwrap();
            eitri::fs::write(
                b,
                src.join("000002-Stop.json"),
                format!(
                    "{{\"cwd\":\"{}\",\"note\":\"{}/x\"}}",
                    wt.display(),
                    home.display()
                ),
            )
            .unwrap();
            let to = dir.path().join("out");
            export_hooks(b, &run, &src, &to, home.to_str()).unwrap();
            let first = eitri::fs::read_to_string(b, to.join("000001-SessionStart.json")).unwrap();
            assert!(first.contains("\"cwd\":\"$WT\""), "{first}");
            assert!(first.contains("$HOME/.kimi/s.jsonl"), "{first}");
            let second = eitri::fs::read_to_string(b, to.join("000002-Stop.json")).unwrap();
            assert!(second.contains("$HOME/x"), "{second}");
            assert!(!second.contains(dir.path().to_str().unwrap()), "{second}");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): a payload that keeps a home path is refused, and nothing is left made.
    #[test]
    fn export_hooks_refuses_a_path_it_cannot_make_neutral() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let run = make_run(b, dir.path(), "mock", "{\"seq\":1}\n");
            let src = dir.path().join("hooks");
            eitri::fs::create_dir_all(b, &src).unwrap();
            // another user's folder next to HOME: HOME's parent stays in the text
            let home = dir.path().join("homes/me");
            let other = dir.path().join("homes/someone/.cache/x");
            eitri::fs::write(
                b,
                src.join("000001-Stop.json"),
                format!("{{\"cwd\":\"/srv/w\",\"other\":\"{}\"}}", other.display()),
            )
            .unwrap();
            let to = dir.path().join("out");
            let e = export_hooks(b, &run, &src, &to, home.to_str()).unwrap_err();
            assert!(e.to_string().contains("still names a path"), "{e}");
            assert!(!eitri::fs::present(b, &to), "nothing is left made");
        })
        .unwrap();
    }
}
