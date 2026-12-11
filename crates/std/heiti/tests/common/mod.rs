//! The table of the man and completion tests, and a way to run a real shell, groff or a fake `prog`.
//!
//! test-pattern: process (P): each shell or `groff` runs to its exit in a temp folder with a temp HOME; the fake `prog`
//! answers `complete KIND PREFIX -- WORDS` at once, so no test waits.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use heiti::{Arg, Cmd, Exit, Group, Kind, Opt, Table};

pub const NO_OPT: Opt = Opt {
    long: "",
    short: None,
    value: None,
    repeat: false,
    default: None,
    doc: "",
};

const ALLOW: Cmd = Cmd {
    path: &["jobs", "allow"],
    summary: "Let a project run jobs",
    doc: "Allows a project.\n\n- full: every job\n- reduced: no network\n\nSee `prog jobs list`.",
    examples: &["prog jobs allow demo --tier full"],
    args: &[Arg {
        name: "PROJECT",
        kind: Kind::Project,
        required: true,
        repeat: false,
        doc: "the project",
    }],
    opts: &[Opt {
        long: "tier",
        short: Some('t'),
        value: Some(Kind::Choice(&["full", "reduced"])),
        default: Some("full"),
        doc: "how much",
        ..NO_OPT
    }],
    exits: &[Exit {
        code: 3,
        doc: "no such project",
    }],
    ..Cmd::EMPTY
};

const LIST: Cmd = Cmd {
    path: &["jobs", "list"],
    summary: "List jobs",
    doc: "Lists jobs, newest first.",
    opts: &[Opt {
        long: "all",
        doc: "also ended jobs",
        ..NO_OPT
    }],
    ..Cmd::EMPTY
};

const JOB_SHOW: Cmd = Cmd {
    path: &["jobs", "show"],
    summary: "Show one job",
    args: &[Arg {
        name: "JOB",
        kind: Kind::JobId,
        required: true,
        repeat: false,
        doc: "the job",
    }],
    ..Cmd::EMPTY
};

const CONFIG_SET: Cmd = Cmd {
    path: &["config", "set"],
    summary: "Set the token",
    doc: "Sets the token.\n\n```\nprog config set --token VALUE\n```",
    opts: &[Opt {
        long: "token",
        value: Some(Kind::Secret),
        doc: "the token",
        ..NO_OPT
    }],
    ..Cmd::EMPTY
};

const SHOW: Cmd = Cmd {
    path: &["show"],
    summary: "Show paths",
    args: &[Arg {
        name: "PATH",
        kind: Kind::Path,
        required: true,
        repeat: true,
        doc: "paths",
    }],
    groups: &[Group {
        opts: &["a", "b"],
        required: false,
    }],
    opts: &[
        Opt {
            long: "a",
            doc: "one",
            ..NO_OPT
        },
        Opt {
            long: "b",
            doc: "two",
            ..NO_OPT
        },
    ],
    ..Cmd::EMPTY
};

const VERSION: Cmd = Cmd {
    path: &["version"],
    summary: "Print the version",
    doc: "Prints the version.\n\n# Heading\n\nA line with a `code` word, a backslash \\ and a leading dot:\n.not a macro",
    ..Cmd::EMPTY
};

const INNER: Cmd = Cmd {
    path: &["inner"],
    summary: "An internal command",
    hidden: true,
    ..Cmd::EMPTY
};

pub fn table() -> Table {
    Table::new(
        "prog",
        [
            &ALLOW,
            &LIST,
            &JOB_SHOW,
            &CONFIG_SET,
            &SHOW,
            &VERSION,
            &INNER,
        ]
        .map(|c| (c, None)),
    )
    .unwrap()
}

/// The folder of the golden files.
pub fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// COMPARE `actual` with the golden file NAME. With a file `tests/golden/UPDATE` present, the golden files are
/// written instead (`no_update_marker_is_left` fails, so that the marker is never left in).
pub fn golden(b: &saman::Blocking, name: &str, actual: &str) {
    let path = golden_dir().join(name);
    if eitri::fs::present(b, golden_dir().join("UPDATE")) {
        if let Some(parent) = path.parent() {
            eitri::fs::create_dir_all(b, parent).unwrap();
        }
        eitri::replace_file(b, &path, actual.as_bytes()).unwrap();
        return;
    }
    let want = eitri::read_string(b, &path, eitri::SMALL_FILE)
        .unwrap_or_else(|e| panic!("golden file {name} is missing ({e}): add it"));
    assert_eq!(actual, want, "golden file {name}");
}

/// The first executable NAME in PATH.
pub fn find_program(b: &saman::Blocking, name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| eitri::fs::is_file(b, p))
        .unwrap_or_else(|| panic!("the check image has no `{name}`"))
}

/// A fake `prog` in DIR/bin: `prog complete KIND PREFIX -- WORDS` prints the values of KIND that start with PREFIX.
pub fn install_fake_prog(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    eitri::fs::create_dir_all(b, &bin).unwrap();
    let script = r#"#!/bin/sh
[ "$1" = complete ] || exit 0
kind=$2
prefix=$3
case $kind in
  project) printf '%b\n' 'a b\tspaced' "it's\tquote" '$x\tdollar' 'plain\tp' ;;
  job) printf '%b\n' 'j1\tfirst' 'j2\tsecond' ;;
  secret) printf '%b\n' 'LEAK\tsecret' ;;
esac | while IFS= read -r line; do
  case $line in "$prefix"*) printf '%s\n' "$line" ;; esac
done
"#;
    let prog = bin.join("prog");
    eitri::replace_file_mode(b, &prog, script.as_bytes(), 0o755).unwrap();
    bin
}

/// Run PROGRAM with ARGS in DIR (the fake `prog` first in PATH, HOME and the config folders in DIR); the stdout and the
/// stderr. A shell's own failure is a test failure.
pub fn run(b: &saman::Blocking, program: &str, args: &[&str], dir: &Path) -> (String, String) {
    let mut path = vec![install_fake_prog(b, dir)];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let joined = std::env::join_paths(path).unwrap();
    let home = dir.join("home");
    eitri::fs::create_dir_all(b, &home).unwrap();
    let spec = draugr::Spec {
        program: find_program(b, program),
        args: args.iter().map(OsString::from).collect(),
        env: draugr::env::build(
            &[],
            &[],
            &[
                ("PATH", joined.as_os_str()),
                (stig::HOME_VAR, home.as_os_str()),
                (stig::Xdg::Config.var(), home.as_os_str()),
                (stig::Xdg::Data.var(), home.as_os_str()),
            ],
        ),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = draugr::run(b, spec, Duration::from_secs(60)).unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.stderr_text(),
    )
}
