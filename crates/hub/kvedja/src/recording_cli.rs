//! `ratatoskr recording lint DIR…`: the secret lint (`runstav::recording::lint_run`) over recorded runs, for
//! `bin/drgnx record` (stop, export, check) and the org folder's pre-commit hook.  No hub, no runtime.
//!
//! Each finding is a line on stdout, `FILE:OFFSET: KIND (HEAD…)`: the first four characters of what it found, never the
//! value.  Exit 0 when every run is clean, 1 when any finding was printed (or a run could not be read), 2 for arguments
//! that do not parse.
//!
//! `recording list --root DIR [--sizes] [--json]` shows the recordings under DIR as the disk register counts them
//! (status, provenance, start, size, state), and `recording pin NAME` / `recording unpin NAME` keep or release one
//! (the pins are the `recordings` source's own, in the hub's state folder).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use runstav::paths::Env;

use stjorn::records::disk::{Listing, RecordingsSource};

mod export;
mod hub;
mod report;

#[derive(Debug, PartialEq)]
pub enum RecordingCommand {
    /// `lint DIR…`.
    Lint { dirs: Vec<PathBuf> },
    /// `list --root DIR [--sizes] [--json]`.
    List {
        root: PathBuf,
        sizes: bool,
        json: bool,
    },
    /// `pin NAME` (ON) and `unpin NAME`.
    Pin { name: String, on: bool },
    /// `start NAME [--cap-usd N] [--cap-weekly P] [--max-minutes M] [--root DIR] [--mock]`: a hub on a fresh root, in
    /// record mode.
    Start {
        name: String,
        cap_usd: Option<f64>,
        cap_weekly: Option<f64>,
        max_minutes: Option<u64>,
        root: Option<PathBuf>,
        mock: bool,
    },
    /// `stop NAME`: the hub stopped, the manifest and `report.md` finished.
    Stop { name: String },
    /// `export NAME --to DIR [--hooks SRC]`: the run (or a hook-payload folder) as a repository fixture.
    Export {
        name: String,
        to: PathBuf,
        hooks: Option<PathBuf>,
    },
}

/// `lint DIR…`, `list --root DIR [--sizes] [--json]`, `pin NAME`, `unpin NAME`, `start NAME …`, `stop NAME`, `export
/// NAME --to DIR [--hooks SRC]`.
pub fn parse(args: impl Iterator<Item = OsString>) -> villa::Result<RecordingCommand> {
    let mut args = args;
    let sub = args.next().and_then(|a| a.into_string().ok());
    match sub.as_deref() {
        Some("start") => parse_start(args),
        Some("stop") => match (name_arg(args.next())?, args.next()) {
            (name, None) => Ok(RecordingCommand::Stop { name }),
            _ => Err(villa::Error::invalid("recording stop takes one NAME")),
        },
        Some("export") => {
            let name = name_arg(args.next())?;
            let (mut to, mut hooks) = (None, None);
            while let Some(a) = args.next() {
                let flag = a.to_str().map(str::to_owned);
                match flag.as_deref() {
                    Some(f @ ("--to" | "--hooks")) => {
                        let dir = absolute_arg(args.next(), f)?;
                        if f == "--to" {
                            to = Some(dir)
                        } else {
                            hooks = Some(dir)
                        }
                    }
                    _ => {
                        return Err(villa::Error::invalid(format!(
                            "recording export: unknown argument {a:?}"
                        )));
                    }
                }
            }
            let to = to.ok_or_else(|| villa::Error::invalid("recording export needs --to DIR"))?;
            Ok(RecordingCommand::Export { name, to, hooks })
        }
        Some("lint") => {
            let dirs: Vec<PathBuf> = args.map(PathBuf::from).collect();
            if dirs.is_empty() {
                return Err(villa::Error::invalid(
                    "recording lint needs at least one DIR",
                ));
            }
            Ok(RecordingCommand::Lint { dirs })
        }
        Some("list") => {
            let (mut root, mut sizes, mut json) = (None, false, false);
            while let Some(a) = args.next() {
                match a.to_str() {
                    Some("--root") => {
                        root = Some(PathBuf::from(args.next().ok_or_else(|| {
                            villa::Error::invalid("recording list --root needs a DIR")
                        })?));
                    }
                    Some("--sizes") => sizes = true,
                    Some("--json") => json = true,
                    _ => {
                        return Err(villa::Error::invalid(format!(
                            "recording list: unknown argument {a:?}"
                        )));
                    }
                }
            }
            let root = root.ok_or_else(|| {
                villa::Error::invalid(
                    "recording list needs --root DIR (the recordings.root setting)",
                )
            })?;
            Ok(RecordingCommand::List { root, sizes, json })
        }
        Some(w @ ("pin" | "unpin")) => {
            let name = args.next().and_then(|a| a.into_string().ok());
            match (name, args.next()) {
                (Some(name), None) => Ok(RecordingCommand::Pin {
                    name,
                    on: w == "pin",
                }),
                _ => Err(villa::Error::invalid(format!(
                    "recording {w} takes one NAME (a directory under the root)"
                ))),
            }
        }
        Some(other) => Err(villa::Error::invalid(format!(
            "unknown recording subcommand {other:?}"
        ))),
        None => Err(villa::Error::invalid(
            "recording needs a subcommand: lint DIR… | list --root DIR | pin NAME | unpin NAME",
        )),
    }
}

/// A run's NAME: letters, digits, `-`, `_` and `.`, never a path.
fn name_arg(a: Option<OsString>) -> villa::Result<String> {
    let name = a
        .and_then(|a| a.into_string().ok())
        .ok_or_else(|| villa::Error::invalid("recording needs a NAME"))?;
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(name)
    } else {
        Err(villa::Error::invalid(format!(
            "{name:?} is not a run name (letters, digits, - _ . only)"
        )))
    }
}

/// The value of FLAG: an absolute path.
fn absolute_arg(a: Option<OsString>, flag: &str) -> villa::Result<PathBuf> {
    let p = PathBuf::from(
        a.ok_or_else(|| villa::Error::invalid(format!("recording {flag} needs a DIR")))?,
    );
    if p.is_absolute() {
        Ok(p)
    } else {
        Err(villa::Error::invalid(format!(
            "recording {flag}: {} is not an absolute path",
            p.display()
        )))
    }
}

/// The value of FLAG: a number over 0.
fn positive_arg(a: Option<OsString>, flag: &str) -> villa::Result<f64> {
    a.and_then(|a| a.into_string().ok())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .ok_or_else(|| {
            villa::Error::invalid(format!("recording start {flag} needs a number over 0"))
        })
}

/// `start NAME [--cap-usd N] [--cap-weekly P] [--max-minutes M] [--root DIR] [--mock]`.
fn parse_start(mut args: impl Iterator<Item = OsString>) -> villa::Result<RecordingCommand> {
    let name = name_arg(args.next())?;
    let (mut cap_usd, mut cap_weekly, mut max_minutes, mut root, mut mock) =
        (None, None, None, None, false);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--cap-usd") => cap_usd = Some(positive_arg(args.next(), "--cap-usd")?),
            Some("--cap-weekly") => cap_weekly = Some(positive_arg(args.next(), "--cap-weekly")?),
            Some("--max-minutes") => {
                let m = positive_arg(args.next(), "--max-minutes")?;
                if m.fract() != 0.0 {
                    return Err(villa::Error::invalid(
                        "recording start --max-minutes needs a whole number",
                    ));
                }
                max_minutes = Some(m as u64);
            }
            Some("--root") => root = Some(absolute_arg(args.next(), "--root")?),
            Some("--mock") => mock = true,
            _ => {
                return Err(villa::Error::invalid(format!(
                    "recording start: unknown argument {a:?}"
                )));
            }
        }
    }
    Ok(RecordingCommand::Start {
        name,
        cap_usd,
        cap_weekly,
        max_minutes,
        root,
        mock,
    })
}

/// Bytes as `1.5 MiB`.
fn human(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

/// ROWS as the table `recording list` prints: a header, then a line each; SIZES adds the size column.
pub(crate) fn render(rows: &[Listing], sizes: bool) -> String {
    let mut table: Vec<Vec<String>> = Vec::new();
    let mut head = vec!["DIR", "STATUS", "PROVENANCE", "STARTED"];
    if sizes {
        head.push("SIZE");
    }
    head.push("STATE");
    table.push(head.into_iter().map(String::from).collect());
    for r in rows {
        let mut line = vec![
            r.name.clone(),
            r.status.clone(),
            r.provenance.clone(),
            r.started.clone(),
        ];
        if sizes {
            line.push(human(r.bytes));
        }
        line.push(r.state.to_string());
        table.push(line);
    }
    let cols = table[0].len();
    let widths: Vec<usize> = (0..cols)
        .map(|c| table.iter().map(|l| l[c].len()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for line in &table {
        for (c, cell) in line.iter().enumerate() {
            if c + 1 == cols {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<w$}  ", w = widths[c]));
            }
        }
        out.push('\n');
    }
    out
}

/// The command; the exit status.
pub fn run(b: &saman::Blocking, cmd: &RecordingCommand) -> i32 {
    let env = Env::process();
    match cmd {
        RecordingCommand::Lint { dirs } => lint(b, dirs),
        RecordingCommand::List { root, sizes, json } => list(b, root, *sizes, *json),
        RecordingCommand::Pin { name, on } => pin(b, name, *on),
        RecordingCommand::Start { .. } => hub::start(b, &env, cmd),
        RecordingCommand::Stop { name } => hub::stop(b, &env, name),
        RecordingCommand::Export { name, to, hooks } => {
            export::run(b, &env, name, to, hooks.as_deref())
        }
    }
}

/// The folder the runs are in: `$DRGNX_RECORDINGS` when it is absolute, else `recordings/` in the state folder.
fn recordings_dir(env: &Env) -> PathBuf {
    match env.absolute("DRGNX_RECORDINGS") {
        Some(d) => PathBuf::from(d),
        None => runstav::paths::state_dir(env).join("recordings"),
    }
}

/// Where the run NAME is made: `DATE-NAME` in [`recordings_dir`], today's date from the wall clock; a NAME that has a
/// date already (`2026-12-06-kimi`) is taken as it is.
pub fn run_dir(name: &str, env: &Env) -> PathBuf {
    if dated(name) {
        return recordings_dir(env).join(name);
    }
    let today = stund::rfc3339(eykt::clock::wall_secs() as u64);
    recordings_dir(env).join(format!("{}-{name}", &today[..10]))
}

/// Whether NAME starts with `YYYY-MM-DD-`.
fn dated(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() > 11
        && b[..11].iter().enumerate().all(|(i, c)| match i {
            4 | 7 | 10 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
}

/// The run whose hub was started on ROOT (its `root.txt` names it; the newest by name), when there is one:
/// `agents run --root ROOT` adds its line to that run's `runs.jsonl`.
pub fn run_of_root(b: &saman::Blocking, root: &Path, env: &Env) -> Option<PathBuf> {
    eitri::fs::read_dir(b, recordings_dir(env))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|d| run_root(b, d).is_ok_and(|r| r == root))
        .max()
}

/// The run a NAME names for `stop` and `export`: an absolute directory that holds a manifest, `NAME` itself in
/// [`recordings_dir`], or the newest `DATE-NAME` there.
pub fn find_run(b: &saman::Blocking, name: &str, env: &Env) -> Option<PathBuf> {
    let has = |d: &Path| eitri::fs::is_file(b, d.join("manifest.json"));
    let as_given = Path::new(name);
    if as_given.is_absolute() {
        return has(as_given).then(|| as_given.to_path_buf());
    }
    let dir = recordings_dir(env);
    let plain = dir.join(name);
    if has(&plain) {
        return Some(plain);
    }
    eitri::fs::read_dir(b, &dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            n.strip_suffix(name)
                .is_some_and(|date| date.len() == 11 && dated(&format!("{date}x")))
        })
        .filter(|n| has(&dir.join(n)))
        .max()
        .map(|n| dir.join(n))
}

/// `DIR`'s `root.txt`: the hub root a run was started on.
fn run_root(b: &saman::Blocking, run: &Path) -> villa::Result<PathBuf> {
    let text = eitri::fs::read_to_string(b, run.join("root.txt")).map_err(villa::Error::from)?;
    let root = PathBuf::from(text.trim());
    if root.is_absolute() {
        Ok(root)
    } else {
        Err(villa::Error::invalid(format!(
            "{}/root.txt does not name an absolute folder",
            run.display()
        )))
    }
}

fn lint(b: &saman::Blocking, dirs: &[PathBuf]) -> i32 {
    let mut status = 0;
    for dir in dirs {
        match runstav::recording::lint_run(b, dir) {
            Ok(findings) => {
                for f in &findings {
                    annall::out_line(&format!("{}: {f}", dir.display()));
                }
                if !findings.is_empty() {
                    status = 1;
                }
            }
            Err(e) => {
                annall::err_line(&format!("ratatoskr recording lint: {e}"));
                status = 1;
            }
        }
    }
    status
}

/// The pins file of this user's hub: `<state>/hub/recording-pins`.
fn pins_file() -> PathBuf {
    runstav::paths::state_dir(&runstav::paths::Env::process())
        .join("hub")
        .join("recording-pins")
}

fn list(b: &saman::Blocking, root: &std::path::Path, sizes: bool, json: bool) -> i32 {
    let root = root.to_path_buf();
    let source = RecordingsSource::new(
        Box::new(move || Some(root.clone())),
        Box::new(|| None),
        pins_file(),
    );
    match source.list(b, eykt::clock::wall_secs() as u64) {
        Ok(rows) => {
            if json {
                let v: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "dir": r.name, "status": r.status, "provenance": r.provenance,
                            "started": r.started, "bytes": r.bytes, "state": r.state,
                        })
                    })
                    .collect();
                annall::out_line(&serde_json::Value::Array(v).to_string());
            } else {
                for line in render(&rows, sizes).lines() {
                    annall::out_line(line);
                }
            }
            0
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr recording list: {e}"));
            1
        }
    }
}

fn pin(b: &saman::Blocking, name: &str, on: bool) -> i32 {
    match stjorn::records::disk::set_pin(b, &pins_file(), name, on) {
        Ok(()) => 0,
        Err(e) => {
            annall::err_line(&format!("ratatoskr recording pin: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> villa::Result<RecordingCommand> {
        parse(v.iter().map(OsString::from))
    }

    // Pattern D (pure).
    #[test]
    fn lint_takes_directories_and_nothing_else() {
        assert_eq!(
            a(&["lint", "/r/a", "/r/b"]).unwrap(),
            RecordingCommand::Lint {
                dirs: vec![PathBuf::from("/r/a"), PathBuf::from("/r/b")]
            }
        );
        assert!(a(&["lint"]).is_err());
        assert!(a(&["export", "/r/a"]).is_err());
        assert!(a(&[]).is_err());
    }

    // Pattern D (pure): start's flags, a bad number and a relative root.
    #[test]
    fn start_and_stop_parse() {
        assert_eq!(
            a(&[
                "start",
                "kimi",
                "--cap-usd",
                "1.5",
                "--cap-weekly",
                "3",
                "--max-minutes",
                "20",
                "--root",
                "/r/hub",
                "--mock"
            ])
            .unwrap(),
            RecordingCommand::Start {
                name: "kimi".into(),
                cap_usd: Some(1.5),
                cap_weekly: Some(3.0),
                max_minutes: Some(20),
                root: Some(PathBuf::from("/r/hub")),
                mock: true
            }
        );
        assert_eq!(
            a(&["start", "kimi"]).unwrap(),
            RecordingCommand::Start {
                name: "kimi".into(),
                cap_usd: None,
                cap_weekly: None,
                max_minutes: None,
                root: None,
                mock: false
            }
        );
        for bad in [
            &["start"][..],
            &["start", "a", "b"],
            &["start", "a/b"],
            &["start", "a", "--cap-usd", "lots"],
            &["start", "a", "--cap-usd", "0"],
            &["start", "a", "--cap-usd", "-1"],
            &["start", "a", "--max-minutes", "1.5"],
            &["start", "a", "--root", "rel/dir"],
            &["start", "a", "--wat"],
            &["stop"],
            &["stop", "a", "b"],
        ] {
            assert!(a(bad).is_err(), "{bad:?} parsed");
        }
        assert_eq!(
            a(&["stop", "kimi"]).unwrap(),
            RecordingCommand::Stop {
                name: "kimi".into()
            }
        );
    }

    // Pattern D (pure): export's flags.
    #[test]
    fn export_parses() {
        assert_eq!(
            a(&["export", "kimi", "--to", "/o"]).unwrap(),
            RecordingCommand::Export {
                name: "kimi".into(),
                to: PathBuf::from("/o"),
                hooks: None
            }
        );
        assert_eq!(
            a(&["export", "kimi", "--to", "/o", "--hooks", "/h"]).unwrap(),
            RecordingCommand::Export {
                name: "kimi".into(),
                to: PathBuf::from("/o"),
                hooks: Some(PathBuf::from("/h"))
            }
        );
        assert!(a(&["export", "kimi"]).is_err(), "no --to");
        assert!(a(&["export", "--to", "/o"]).is_err(), "no name");
        assert!(a(&["export", "k", "--to", "o"]).is_err(), "a relative --to");
    }

    // Pattern D (pure): the run's folder, from the environment.
    #[test]
    fn a_run_dir_takes_a_dated_name_as_it_is() {
        let env = Env::new(&[("DRGNX_RECORDINGS", "/rec"), (stig::HOME_VAR, "/hm")], 1);
        assert_eq!(
            run_dir("2026-12-06-kimi", &env),
            Path::new("/rec/2026-12-06-kimi")
        );
        let made = run_dir("kimi", &env);
        let name = made.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(made.parent(), Some(Path::new("/rec")));
        assert!(
            name.len() == "2026-12-06-kimi".len()
                && name.ends_with("-kimi")
                && name.as_bytes()[4] == b'-'
                && name[..4].bytes().all(|b| b.is_ascii_digit()),
            "{name}"
        );
        // no variable: the state folder's `recordings/`
        let plain = Env::new(&[(stig::HOME_VAR, "/hm")], 1);
        assert_eq!(
            run_dir("2026-12-06-x", &plain),
            runstav::paths::state_dir(&plain).join("recordings/2026-12-06-x")
        );
    }

    // Pattern D (files in a temp dir): `stop` and `export` find a run by its name, with or without the date.
    #[test]
    fn a_run_is_found_by_its_name_without_the_date() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let rec = dir.path().to_str().unwrap();
            let env = Env::new(&[("DRGNX_RECORDINGS", rec), (stig::HOME_VAR, "/hm")], 1);
            for d in [
                "2026-12-05-kimi",
                "2026-12-06-kimi",
                "2026-12-06-kimi-two",
                "plain",
            ] {
                eitri::fs::create_dir_all(b, dir.path().join(d)).unwrap();
                eitri::fs::write(b, dir.path().join(d).join("manifest.json"), "{}").unwrap();
            }
            assert_eq!(
                find_run(b, "kimi", &env),
                Some(dir.path().join("2026-12-06-kimi")),
                "the newest date"
            );
            assert_eq!(
                find_run(b, "2026-12-05-kimi", &env),
                Some(dir.path().join("2026-12-05-kimi"))
            );
            assert_eq!(find_run(b, "plain", &env), Some(dir.path().join("plain")));
            assert_eq!(find_run(b, "none", &env), None);
            let abs = dir.path().join("plain");
            assert_eq!(find_run(b, abs.to_str().unwrap(), &env), Some(abs));
        })
        .unwrap();
    }

    // Pattern D (pure).
    #[test]
    fn list_and_pin_parse() {
        assert_eq!(
            a(&["list", "--root", "/r", "--sizes", "--json"]).unwrap(),
            RecordingCommand::List {
                root: PathBuf::from("/r"),
                sizes: true,
                json: true
            }
        );
        assert!(a(&["list"]).is_err(), "no root");
        assert!(a(&["list", "--root"]).is_err());
        assert!(a(&["list", "--root", "/r", "--wat"]).is_err());
        assert_eq!(
            a(&["pin", "2026-11-01-x"]).unwrap(),
            RecordingCommand::Pin {
                name: "2026-11-01-x".into(),
                on: true
            }
        );
        assert_eq!(
            a(&["unpin", "x"]).unwrap(),
            RecordingCommand::Pin {
                name: "x".into(),
                on: false
            }
        );
        assert!(a(&["pin"]).is_err());
        assert!(a(&["pin", "a", "b"]).is_err());
    }

    fn row(
        name: &str,
        status: &str,
        prov: &str,
        started: &str,
        bytes: u64,
        state: &'static str,
    ) -> Listing {
        Listing {
            name: name.into(),
            status: status.into(),
            provenance: prov.into(),
            started: started.into(),
            bytes,
            state,
        }
    }

    // Pattern D (pure): the golden table
    #[test]
    fn recording_list_prints_status_size_and_state() {
        let rows = [
            row(
                "2026-10-01-old",
                "complete",
                "live",
                "2026-11-01T10:00:00Z",
                1_572_864,
                "evictable",
            ),
            row(
                "a",
                "incomplete",
                "mock",
                "2026-11-02T00:00:00Z",
                2048,
                "active",
            ),
        ];
        let with = "\
DIR             STATUS      PROVENANCE  STARTED               SIZE     STATE
2026-10-01-old  complete    live        2026-11-01T10:00:00Z  1.5 MiB  evictable
a               incomplete  mock        2026-11-02T00:00:00Z  2.0 KiB  active
";
        assert_eq!(render(&rows, true), with);
        let without = "\
DIR             STATUS      PROVENANCE  STARTED               STATE
2026-10-01-old  complete    live        2026-11-01T10:00:00Z  evictable
a               incomplete  mock        2026-11-02T00:00:00Z  active
";
        assert_eq!(render(&rows, false), without);
        assert_eq!(human(0), "0 B");
        assert_eq!(human(1023), "1023 B");
        assert_eq!(human(1024), "1.0 KiB");
        assert_eq!(human(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }
}
