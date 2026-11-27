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
use std::path::PathBuf;

use crate::records::disk::{Listing, RecordingsSource};

#[derive(Debug, PartialEq, Eq)]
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
}

/// `lint DIR…`, `list --root DIR [--sizes] [--json]`, `pin NAME`, `unpin NAME`.
pub fn parse(args: impl Iterator<Item = OsString>) -> villa::Result<RecordingCommand> {
    let mut args = args;
    let sub = args.next().and_then(|a| a.into_string().ok());
    match sub.as_deref() {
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
pub fn run(cmd: &RecordingCommand) -> i32 {
    match cmd {
        RecordingCommand::Lint { dirs } => lint(dirs),
        RecordingCommand::List { root, sizes, json } => list(root, *sizes, *json),
        RecordingCommand::Pin { name, on } => pin(name, *on),
    }
}

fn lint(dirs: &[PathBuf]) -> i32 {
    let mut status = 0;
    for dir in dirs {
        match runstav::recording::lint_run(dir) {
            Ok(findings) => {
                for f in &findings {
                    crate::soft::out_line(&format!("{}: {f}", dir.display()));
                }
                if !findings.is_empty() {
                    status = 1;
                }
            }
            Err(e) => {
                crate::soft::err_line(&format!("ratatoskr recording lint: {e}"));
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

fn list(root: &std::path::Path, sizes: bool, json: bool) -> i32 {
    let root = root.to_path_buf();
    let source = RecordingsSource::new(
        Box::new(move || Some(root.clone())),
        Box::new(|| None),
        pins_file(),
    );
    match source.list(crate::clock::wall_secs() as u64) {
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
                crate::soft::out_line(&serde_json::Value::Array(v).to_string());
            } else {
                for line in render(&rows, sizes).lines() {
                    crate::soft::out_line(line);
                }
            }
            0
        }
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr recording list: {e}"));
            1
        }
    }
}

fn pin(name: &str, on: bool) -> i32 {
    match crate::records::disk::set_pin(&pins_file(), name, on) {
        Ok(()) => 0,
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr recording pin: {e}"));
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
