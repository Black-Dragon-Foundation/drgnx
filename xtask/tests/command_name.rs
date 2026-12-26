//! test-pattern: sandbox (D): the repository's own files, read only (`saman::entry`). The command is `drgnx`: no string
//! of the code and no line of the docs, the skills, the agent kits or the conformance cases may give a command, an error
//! or an install path with the name from before. No test and no data file may name the old program as a file either: a
//! build does not make it, and only an old copy in an output folder lets such a line pass. The crate keeps its name, so
//! the word alone is not a finding.

use std::path::{Path, PathBuf};

/// The name of the program before the rename (also the crate's name, which stays).
const OLD: &str = "ratatoskr";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The command words of `route::COMMANDS`, read from its source.
fn commands(b: &saman::Blocking) -> Vec<String> {
    let source =
        eitri::fs::read_to_string(b, root().join("crates/hub/kvedja/src/route.rs")).unwrap();
    let list = source
        .split_once("COMMANDS: &[&str] = &[")
        .and_then(|(_, rest)| rest.split_once("];"))
        .expect("route.rs lists COMMANDS")
        .0;
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// What of LINE names the old command: `NAME WORD` with a command word, the start of an error, or the install path.
fn finding(commands: &[String], line: &str) -> Option<String> {
    let in_word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    for at in line.match_indices(OLD).map(|(at, _)| at) {
        let (before, after) = (&line[..at], &line[at + OLD.len()..]);
        if before.ends_with("bin/") && !after.starts_with(in_word) {
            return Some(format!("bin/{OLD}"));
        }
        if before.ends_with(in_word) {
            continue;
        }
        if after.starts_with(": ") {
            return Some(format!("{OLD}: "));
        }
        if let Some(rest) = after.strip_prefix(' ') {
            let word = rest.split(|c| !in_word(c)).next().unwrap_or_default();
            if commands.iter().any(|w| w == word) {
                return Some(format!("{OLD} {word}"));
            }
        }
    }
    None
}

/// The text of each string literal of the Rust source SOURCE, one entry for each of its lines: comments and the code
/// around the literals are left out.
fn literals(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut out: Vec<(usize, String)> = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < chars.len() {
        match chars[i] {
            '\n' => line += 1,
            '/' if at(i + 1) == '/' => {
                while i + 1 < chars.len() && at(i + 1) != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                i += 2;
                while i < chars.len() && !(at(i) == '*' && at(i + 1) == '/') {
                    line += usize::from(at(i) == '\n');
                    i += 1;
                }
                i += 1;
            }
            // a character literal, so that its quote starts no string; a lifetime has no closing quote
            '\'' if at(i + 1) == '\\' => {
                i += 2;
                while i + 1 < chars.len() && at(i + 1) != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if at(i + 2) == '\'' => i += 2,
            '"' => {
                // the `#`s of a raw string, and whether it is one
                let mut back = i;
                while back > 0 && at(back - 1) == '#' {
                    back -= 1;
                }
                let hashes = i - back;
                let raw = back > 0 && at(back - 1) == 'r';
                let mut text = String::new();
                i += 1;
                while i < chars.len() {
                    if at(i) == '"' && (!raw || (1..=hashes).all(|k| at(i + k) == '#')) {
                        break;
                    }
                    if !raw && at(i) == '\\' {
                        // the next character is part of the text, or a line that goes on
                        i += 1;
                        // the escape of a blank ends a word, as the blank does
                        if matches!(at(i), 'n' | 't' | 'r') {
                            text.push(' ');
                            i += 1;
                            continue;
                        }
                    }
                    if at(i) == '\n' {
                        out.push((line, std::mem::take(&mut text)));
                        line += 1;
                    } else {
                        text.push(at(i));
                    }
                    i += 1;
                }
                out.push((line, text));
                if raw {
                    i += hashes;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// The findings in TEXT, a file called NAME: the string literals of Rust, every line of another file.
fn scan(commands: &[String], name: &str, text: &str) -> Vec<String> {
    let lines = if name.ends_with(".rs") {
        literals(text)
    } else {
        text.lines()
            .enumerate()
            .map(|(n, l)| (n + 1, l.to_owned()))
            .collect()
    };
    lines
        .iter()
        .filter_map(|(n, l)| finding(commands, l).map(|what| format!("{name}:{n}: {what}")))
        .collect()
}

/// What of LINE names the old program as a file: a path that ends in it. The crate's folder ends in that name too, and a
/// script that reads the manifest of a release from before the rename (`.sha256 | has(`) asks for that release's file.
fn old_file(line: &str) -> Option<String> {
    let more = |c: char| c.is_ascii_alphanumeric() || "-_/.".contains(c);
    for at in line.match_indices(OLD).map(|(at, _)| at) {
        let (before, after) = (&line[..at], &line[at + OLD.len()..]);
        if before.ends_with('/')
            && !after.starts_with(more)
            && !before.ends_with("crates/hub/")
            && !line.contains(".sha256 | has(")
        {
            return Some(format!("the file /{OLD}"));
        }
    }
    None
}

/// What of the source line LINE gives the old name alone to something that takes a program.
fn old_program(line: &str) -> Option<String> {
    ["join(", "Path::new(", "PathBuf::from(", "\"command\": "]
        .iter()
        .map(|call| format!("{call}\"{OLD}\""))
        .find(|c| line.contains(c.as_str()))
}

/// The findings of a program with the old name in TEXT, a file called NAME: a path in a string of Rust or in any line of
/// another file, and the bare name as a program. Comments of Rust are left out.
fn scan_programs(name: &str, text: &str) -> Vec<String> {
    let lines = text.lines().enumerate().map(|(n, l)| (n + 1, l.to_owned()));
    let (paths, code): (Vec<_>, Vec<_>) = if name.ends_with(".rs") {
        let code = lines.filter(|(_, l)| !l.trim_start().starts_with("//"));
        (literals(text), code.collect())
    } else {
        let all: Vec<_> = lines.collect();
        (all.clone(), all)
    };
    let said = |(n, what): (usize, String)| format!("{name}:{n}: {what}");
    let paths = paths
        .into_iter()
        .filter_map(|(n, l)| old_file(&l).map(|w| (n, w)));
    let code = code
        .into_iter()
        .filter_map(|(n, l)| old_program(&l).map(|w| (n, w)));
    paths.chain(code).map(said).collect()
}

/// Every file under DIR, built output left out.
fn files_under(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() && e.file_name() != "target" => files_under(b, &e.path(), out),
            Ok(t) if t.is_file() => out.push(e.path()),
            _ => {}
        }
    }
}

#[test]
fn no_text_names_the_old_command() {
    saman::entry(|b| {
        let commands = commands(b);
        // where the command rule looks, and where the rule of the program's file looks too
        let command = [
            "app",
            "crates",
            "xtask/src",
            "docs",
            "skills",
            "agents",
            "test/conformance",
        ];
        let mut files = vec![root().join("README.md")];
        for dir in command.iter().chain(&["xtask/tests", "test", ".github"]) {
            let before = files.len();
            files_under(b, &root().join(dir), &mut files);
            assert!(files.len() > before, "{dir} holds no file");
        }
        files.sort();
        files.dedup();
        let mut found = Vec::new();
        for file in files {
            let name = file
                .strip_prefix(root())
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let code = ["app/", "crates/", "xtask/"]
                .iter()
                .any(|d| name.starts_with(d));
            // of the code's folders only the Rust sources: their data files are recordings and corpora
            if code && !name.ends_with(".rs") {
                continue;
            }
            // a file that is not text is nothing to read
            if let Ok(text) = eitri::fs::read_to_string(b, &file) {
                let as_command = name == "README.md"
                    || command.iter().any(|d| name.starts_with(&format!("{d}/")));
                if as_command {
                    found.extend(scan(&commands, &name, &text));
                }
                found.extend(scan_programs(&name, &text));
            }
        }
        assert!(
            found.is_empty(),
            "{} texts name the old command:\n{}",
            found.len(),
            found.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn the_scan_finds_a_planted_line() {
    let commands = vec!["jobs".to_owned()];
    let planted = format!("run `{OLD} jobs check`\n");
    assert_eq!(
        scan(&commands, "docs/x.md", &planted),
        [format!("docs/x.md:1: {OLD} jobs")]
    );
    // in code only the string literals count: not a comment, and a quote in a character opens none
    let code = format!("// {OLD} jobs\nlet q = '\"';\nlet s = \"{OLD}: no\";\n");
    assert_eq!(scan(&commands, "a.rs", &code), [format!("a.rs:3: {OLD}: ")]);
    let crate_name = format!("the {OLD} crate, {OLD}::run, lib{OLD} jobs\n");
    assert_eq!(
        scan(&commands, "docs/x.md", &crate_name),
        Vec::<String>::new()
    );
    // a file of the old program, in a path and as a program that a call takes
    let file = format!("let a = \"{{tools}}/{OLD}\";\nlet b = dir.join(\"{OLD}\");\n");
    assert_eq!(
        scan_programs("a.rs", &file),
        [
            format!("a.rs:1: the file /{OLD}"),
            format!("a.rs:2: join(\"{OLD}\""),
        ]
    );
    let data = format!("{{\"do\": \"install_bin\", \"to\": \"$ROOT/project/{OLD}\"}}\n");
    assert_eq!(
        scan_programs("test/x.jsonl", &data),
        [format!("test/x.jsonl:1: the file /{OLD}")]
    );
    // the crate's folder, its name alone, another program and a comment
    let right = format!(
        "let a = \"crates/hub/{OLD}\";\nlet b = [\"-p\", \"{OLD}\"];\nlet c = \"$HOME/bin/{OLD}-mock\";\n\
         // {{tools}}/{OLD}\n"
    );
    assert_eq!(scan_programs("a.rs", &right), Vec::<String>::new());
    // the manifest of a release from before the rename holds its program's file
    let manifest = format!("jq 'if .sha256 | has(\"bin/{OLD}\") then 1 end'\n");
    assert_eq!(scan_programs("test/x.sh", &manifest), Vec::<String>::new());
    // an escape after the path ends its word
    let escaped = format!("let m = \"/opt/{OLD}\\n\";\n");
    assert_eq!(
        scan_programs("a.rs", &escaped),
        [format!("a.rs:1: the file /{OLD}")]
    );
}
