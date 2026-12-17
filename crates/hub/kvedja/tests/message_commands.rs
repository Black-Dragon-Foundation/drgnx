//! Every command that a message of the hub, the runners or the update names exists (audit A11, 2026-12-18: forty
//! messages said `drgnx jobs …`, `drgnx runner …` and `bin/drgnx build runner-bundle`, and none of the three is a
//! command: the user ran them and got "unknown command").
//!
//! test-pattern: source scan (S): the sources of `crates/hub` are read, each command text in them is checked against the
//! parsers of `ratatoskr jobs` and `ratatoskr runner`. A plain file read; no hub, no clock.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The texts that are no command. Built in parts, so that this file does not name them.
fn gone() -> Vec<String> {
    let d = "drgnx";
    vec![
        format!("{d} jobs "),
        format!("{d} runner "),
        format!("bin/{d} build runner-bundle"),
        format!("{d} build runner-bundle"),
    ]
}

fn sources(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            if p.file_name()
                .is_some_and(|n| n != "target" && n != "data" && n != "fixtures")
            {
                sources(b, &p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs")
            && p.file_name().is_some_and(|n| n != "message_commands.rs")
        {
            out.push(p);
        }
    }
}

fn hub_sources(b: &saman::Blocking) -> Vec<PathBuf> {
    let hub = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let mut all = vec![];
    for krate in eitri::fs::read_dir(b, &hub).unwrap().flatten() {
        for sub in ["src", "tests"] {
            let d = krate.path().join(sub);
            if eitri::fs::is_dir(b, &d) {
                sources(b, &d, &mut all);
            }
        }
    }
    all
}

/// [S] No message names `drgnx jobs`, `drgnx runner` or `drgnx build runner-bundle`: the commands are
/// `ratatoskr jobs …`, `ratatoskr runner …` and `bash xtask/runner-bundle.sh`.
#[test]
fn no_message_names_a_command_that_does_not_exist() {
    saman::entry(|b| {
        let gone = gone();
        let mut found = vec![];
        for f in hub_sources(b) {
            let text = eitri::fs::read_to_string(b, &f).unwrap();
            for (n, line) in text.lines().enumerate() {
                if gone.iter().any(|g| line.contains(g.as_str())) {
                    found.push(format!("{}:{}: {}", f.display(), n + 1, line.trim()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "{} sites:\n{}",
            found.len(),
            found.join("\n")
        );
    })
    .unwrap();
}

/// [S] Each `ratatoskr jobs WORD` and `ratatoskr runner WORD` in a message names a subcommand that its parser knows.
#[test]
fn every_subcommand_a_message_names_is_one_the_parsers_know() {
    saman::entry(|b| {
        let mut bad = vec![];
        let mut seen = 0;
        for f in hub_sources(b) {
            let text = eitri::fs::read_to_string(b, &f).unwrap();
            for (n, line) in text.lines().enumerate() {
                for family in ["jobs", "runner"] {
                    let head = format!("ratatoskr {family} ");
                    let mut rest = line;
                    while let Some(i) = rest.find(&head) {
                        rest = &rest[i + head.len()..];
                        let word: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                            .collect();
                        if word.is_empty() {
                            continue;
                        }
                        seen += 1;
                        let args = vec![OsString::from(&word)];
                        let err = if family == "jobs" {
                            kvedja::jobs_cli::parse(args).err()
                        } else {
                            kvedja::runner_cli::parse(args).err()
                        };
                        if err.is_some_and(|e| e.to_string().contains("unknown")) {
                            bad.push(format!("{}:{}: {head}{word}", f.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(
            seen > 10,
            "the scan found only {seen} command texts: it reads the wrong place"
        );
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    })
    .unwrap();
}
