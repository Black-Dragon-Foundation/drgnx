//! The completion scripts: golden text per shell, and each real shell completes a table of lines. The shell runs in a
//! temp folder with a fake `prog` first in PATH that answers `prog complete KIND PREFIX -- WORDS`.
//!
//! test-pattern: pure (D) for the golden text; process (P) for the shells, each run to its exit.

mod common;

use heiti::Shell;

/// One line to complete, and the words that the shell must offer (as the user would end up with them).
type Case = (&'static str, &'static [&'static str]);

const PROJECTS: &[&str] = &["$x", "a b", "it's", "plain"];

const CASES: &[Case] = &[
    ("prog jo", &["jobs"]),
    ("prog xq", &[]),
    ("prog jobs al", &["allow"]),
    ("prog jobs allow --tier ", &["full", "reduced"]),
    ("prog jobs allow ", PROJECTS),
    ("prog jobs show ", &["j1", "j2"]),
    ("prog config set --token ", &[]),
];

fn write_script(b: &saman::Blocking, dir: &std::path::Path, shell: Shell) -> String {
    let path = dir.join("script");
    eitri::replace_file(b, &path, heiti::script(&common::table(), shell).as_bytes()).unwrap();
    path.display().to_string()
}

/// The words of LINE as the shell's driver gets them: split on spaces, an empty last word when LINE ends in one.
fn words(line: &str) -> Vec<&str> {
    let mut w: Vec<&str> = line.split(' ').collect();
    if line.ends_with(' ') {
        w.pop();
        w.push("");
    }
    w
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

fn bash_driver(script: &str, line: &str) -> String {
    let w = words(line);
    let quoted: Vec<String> = w.iter().map(|x| format!("'{x}'")).collect();
    format!(
        "source '{script}'\nCOMP_WORDS=({})\nCOMP_CWORD={}\nCOMP_LINE='{line}'\nCOMP_POINT=${{#COMP_LINE}}\n_prog\nfor r in \"${{COMPREPLY[@]}}\"; do eval \"printf '%s\\n' $r\"; done\n",
        quoted.join(" "),
        w.len() - 1
    )
}

fn zsh_driver(script: &str, line: &str) -> String {
    let w = words(line);
    let quoted: Vec<String> = w.iter().map(|x| format!("'{x}'")).collect();
    // compadd and the file functions print what they would offer; the real ones need a terminal
    format!(
        "compdef() {{ :; }}\ncompadd() {{ while [[ $1 == -d ]]; do shift 2; done; [[ $1 == -- ]] && shift; printf '%s\\n' \"$@\"; }}\n_files() {{ print FILES; }}\n_path_files() {{ print FILES; }}\nsource '{script}'\nwords=({})\nCURRENT={}\n_prog\n",
        quoted.join(" "),
        w.len()
    )
}

fn fish_driver(script: &str, line: &str) -> String {
    // fish prints a candidate as `value\tdescription`, with the value escaped as it would be inserted: it is read back
    format!(
        "source '{script}'\nfor c in (complete -C '{line}')\n  string split -f1 \\t -- $c\nend\n"
    )
}

/// Whether the offered word OFFERED is WANT, raw or as fish escapes it.
fn is_word(offered: &str, want: &str) -> bool {
    let escaped: String = want
        .chars()
        .flat_map(|c| {
            if " '$\"\\".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect();
    offered == want || offered == escaped
}

fn check(
    b: &saman::Blocking,
    shell: Shell,
    program: &str,
    args: impl Fn(&str, &str) -> Vec<String>,
) {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(b, dir.path(), shell);
    for (line, want) in CASES {
        let mut argv = args(&script, line);
        let driver = argv.pop().unwrap();
        let refs: Vec<&str> = argv
            .iter()
            .map(String::as_str)
            .chain([driver.as_str()])
            .collect();
        let (out, err) = common::run(b, program, &refs, dir.path());
        let got = sorted(out.lines().map(str::to_owned).collect());
        let want_sorted = sorted(want.iter().map(|w| (*w).to_owned()).collect());
        assert_eq!(
            got.len(),
            want_sorted.len(),
            "`{line}` offers {got:?} (stderr {err:?})"
        );
        for (g, w) in got.iter().zip(&want_sorted) {
            assert!(
                is_word(g, w),
                "`{line}`: offered {g:?}, wanted {w:?} (all {got:?})"
            );
        }
    }
}

#[test]
fn scripts_match_golden() {
    saman::entry(|b| {
        let t = common::table();
        common::golden(b, "complete/prog.zsh", &heiti::script(&t, Shell::Zsh));
        common::golden(b, "complete/prog.bash", &heiti::script(&t, Shell::Bash));
        common::golden(b, "complete/prog.fish", &heiti::script(&t, Shell::Fish));
    })
    .unwrap();
}

#[test]
fn no_update_marker_is_left() {
    saman::entry(|b| {
        assert!(
            !eitri::fs::present(b, common::golden_dir().join("UPDATE")),
            "remove tests/golden/UPDATE: it makes the golden tests write, not compare"
        );
    })
    .unwrap();
}

#[test]
fn zsh_completes_words() {
    saman::entry(|b| {
        check(b, Shell::Zsh, "zsh", |script, line| {
            vec!["-f".into(), "-c".into(), zsh_driver(script, line)]
        });
    })
    .unwrap();
}

#[test]
fn bash_completes_words() {
    saman::entry(|b| {
        check(b, Shell::Bash, "bash", |script, line| {
            vec![
                "--noprofile".into(),
                "--norc".into(),
                "-c".into(),
                bash_driver(script, line),
            ]
        });
    })
    .unwrap();
}

#[test]
fn fish_completes_words() {
    saman::entry(|b| {
        check(b, Shell::Fish, "fish", |script, line| {
            vec!["--no-config".into(), "-c".into(), fish_driver(script, line)]
        });
    })
    .unwrap();
}

#[test]
fn values_with_spaces_and_quotes_are_exact() {
    saman::entry(|b| {
        // the three awkward values come back from the fake hub and reach the shell as exactly the same words
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(b, dir.path(), Shell::Bash);
        let driver = bash_driver(&script, "prog jobs allow ");
        let (out, err) = common::run(
            b,
            "bash",
            &["--noprofile", "--norc", "-c", &driver],
            dir.path(),
        );
        let got = sorted(out.lines().map(str::to_owned).collect());
        assert_eq!(got, ["$x", "a b", "it's", "plain"], "stderr {err:?}");
        // the zsh script passes the values to `compadd` unchanged (it quotes them itself)
        let zsh = heiti::script(&common::table(), Shell::Zsh);
        assert!(zsh.contains("compadd"), "{zsh}");
        assert!(
            !zsh.contains("_describe"),
            "_describe splits on a colon in a value"
        );
    })
    .unwrap();
}

#[test]
fn secret_kind_is_never_completed() {
    for shell in [Shell::Zsh, Shell::Bash, Shell::Fish] {
        let text = heiti::script(&common::table(), shell);
        assert!(
            !text.contains("secret") && !text.contains("LEAK"),
            "{shell:?} asks the hub for a secret: {text}"
        );
        assert!(
            text.contains("job"),
            "the other hub kinds are asked: {shell:?}"
        );
    }
}
