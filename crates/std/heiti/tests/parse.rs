//! The parser, the help and the table's own checks (the cli standard's conformance test).
//!
//! test-pattern: pure (D) over a table declared here; a property (P) over random tables and random argv.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::process::ExitCode;

use heiti::{Arg, Cmd, Exit, Group, Kind, Matches, Opt, Table};
use proptest::prelude::*;

const NO_OPT: Opt = Opt {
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
    doc: "Allows a project.",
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
    opts: &[Opt {
        long: "all",
        doc: "also ended jobs",
        ..NO_OPT
    }],
    ..Cmd::EMPTY
};

const SHOW: Cmd = Cmd {
    path: &["show"],
    summary: "Show a path",
    args: &[Arg {
        name: "PATH",
        kind: Kind::Path,
        required: true,
        repeat: true,
        doc: "paths",
    }],
    opts: &[
        Opt {
            long: "count",
            value: Some(Kind::Int),
            doc: "how many",
            ..NO_OPT
        },
        Opt {
            long: "label",
            value: Some(Kind::Text),
            doc: "a label",
            ..NO_OPT
        },
        Opt {
            long: "commit",
            value: Some(Kind::Commit),
            doc: "from a commit",
            ..NO_OPT
        },
        Opt {
            long: "from",
            value: Some(Kind::Dir),
            doc: "from a folder",
            ..NO_OPT
        },
    ],
    groups: &[Group {
        opts: &["commit", "from"],
        required: false,
    }],
    ..Cmd::EMPTY
};

const PICK: Cmd = Cmd {
    path: &["pick"],
    summary: "One of two sources",
    opts: &[
        Opt {
            long: "a",
            doc: "source a",
            ..NO_OPT
        },
        Opt {
            long: "b",
            doc: "source b",
            ..NO_OPT
        },
    ],
    groups: &[Group {
        opts: &["a", "b"],
        required: true,
    }],
    ..Cmd::EMPTY
};

const RELAY: Cmd = Cmd {
    path: &["relay"],
    summary: "Relay words",
    args: &[Arg {
        name: "WORDS",
        kind: Kind::Rest,
        required: false,
        repeat: true,
        doc: "the words",
    }],
    ..Cmd::EMPTY
};

const INNER: Cmd = Cmd {
    path: &["inner"],
    summary: "An internal command",
    hidden: true,
    ..Cmd::EMPTY
};

fn ok(_m: &Matches) -> villa::Result<ExitCode> {
    Ok(ExitCode::SUCCESS)
}

fn table() -> Table {
    Table::new(
        "prog",
        [&ALLOW, &LIST, &SHOW, &PICK, &RELAY, &INNER].map(|c| (c, Some(ok as heiti::Handler))),
    )
    .unwrap()
}

fn argv(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

fn code(c: ExitCode) -> String {
    format!("{c:?}")
}

#[test]
fn options_before_and_after_args() {
    let t = table();
    let before = heiti::parse(&t, argv(&["jobs", "allow", "--tier", "reduced", "demo"])).unwrap();
    let after = heiti::parse(&t, argv(&["jobs", "allow", "demo", "--tier", "reduced"])).unwrap();
    for m in [&before, &after] {
        assert_eq!(m.path(), ["jobs", "allow"]);
        assert_eq!(m.one("PROJECT").unwrap(), "demo");
        assert_eq!(m.one("tier").unwrap(), "reduced");
    }
    let default = heiti::parse(&t, argv(&["jobs", "allow", "demo"])).unwrap();
    assert_eq!(default.one("tier").unwrap(), "full", "the default");
    assert!(!default.flag("tier"), "the default is not a given option");
}

#[test]
fn double_dash_ends_options() {
    let t = table();
    let m = heiti::parse(&t, argv(&["show", "--count", "2", "--", "--count", "-x"])).unwrap();
    assert_eq!(m.int("count").unwrap(), Some(2));
    assert_eq!(m.all("PATH"), argv(&["--count", "-x"]).as_slice());
}

#[test]
fn equals_and_space_forms_agree() {
    let t = table();
    let a = heiti::parse(&t, argv(&["show", "p", "--label=x y"])).unwrap();
    let b = heiti::parse(&t, argv(&["show", "p", "--label", "x y"])).unwrap();
    assert_eq!(a.one("label").unwrap(), "x y");
    assert_eq!(a.one("label"), b.one("label"));
    let short = heiti::parse(&t, argv(&["jobs", "allow", "demo", "-t", "reduced"])).unwrap();
    assert_eq!(short.one("tier").unwrap(), "reduced");
}

#[test]
fn group_refuses_two_members() {
    let t = table();
    let e = heiti::parse(&t, argv(&["show", "p", "--commit", "abc", "--from", "/x"])).unwrap_err();
    assert!(
        e.message().contains("--commit") && e.message().contains("--from"),
        "names both options: {}",
        e.message()
    );
}

#[test]
fn required_group_needs_one() {
    let t = table();
    let e = heiti::parse(&t, argv(&["pick"])).unwrap_err();
    assert!(
        e.message().contains("--a") && e.message().contains("--b"),
        "names the group: {}",
        e.message()
    );
    assert!(heiti::parse(&t, argv(&["pick", "--b"])).is_ok());
}

#[test]
fn rest_keeps_every_word_untouched() {
    let t = table();
    let m = heiti::parse(&t, argv(&["relay", "-x", "--y", "z"])).unwrap();
    assert_eq!(m.rest(), argv(&["-x", "--y", "z"]).as_slice());
}

#[test]
fn unknown_command_names_the_nearest() {
    let t = table();
    let e = heiti::parse(&t, argv(&["jobs", "alow"])).unwrap_err();
    assert!(
        e.message().contains("did you mean `jobs allow`"),
        "{}",
        e.message()
    );
    let far = heiti::parse(&t, argv(&["jobs", "zzzzzzzz"])).unwrap_err();
    assert!(!far.message().contains("did you mean"), "{}", far.message());
}

#[test]
fn unknown_option_names_the_nearest() {
    let t = table();
    let e = heiti::parse(&t, argv(&["jobs", "allow", "demo", "--tir", "full"])).unwrap_err();
    assert!(
        e.message().contains("did you mean `--tier`"),
        "{}",
        e.message()
    );
}

#[test]
fn non_utf8_path_is_kept_exact() {
    let t = table();
    let odd = OsString::from_vec(vec![b'f', 0xe9, b'x']);
    let m = heiti::parse(&t, [OsString::from("show"), odd.clone()]).unwrap();
    assert_eq!(m.all("PATH"), [odd.clone()].as_slice());
    let opt = heiti::parse(
        &t,
        [
            OsString::from("show"),
            OsString::from("p"),
            OsString::from("--from"),
            odd.clone(),
        ],
    )
    .unwrap();
    assert_eq!(opt.one("from").unwrap(), odd.as_os_str());
}

#[test]
fn non_utf8_text_is_refused() {
    let t = table();
    let odd = OsString::from_vec(vec![b'f', 0xe9]);
    for name in ["--label", "--count"] {
        let e = heiti::parse(
            &t,
            [
                OsString::from("show"),
                OsString::from("p"),
                OsString::from(name),
                odd.clone(),
            ],
        )
        .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Invalid, "{name}");
    }
    let bad_int = heiti::parse(&t, argv(&["show", "p", "--count", "many"])).unwrap_err();
    assert_eq!(bad_int.kind(), villa::Kind::Invalid);
}

#[test]
fn usage_error_exits_2() {
    let t = table();
    assert_eq!(
        code(heiti::run(&t, argv(&["nope"]))),
        code(ExitCode::from(2))
    );
    assert_eq!(
        code(heiti::run(&t, argv(&["jobs", "allow"]))),
        code(ExitCode::from(2)),
        "a missing argument"
    );
    assert_eq!(
        code(heiti::run(&t, argv(&["jobs", "list"]))),
        code(ExitCode::SUCCESS),
        "a good line runs its handler"
    );
    assert_eq!(
        code(heiti::run(&t, argv(&["jobs", "allow", "--help"]))),
        code(ExitCode::SUCCESS),
        "--help is not an error"
    );
}

#[test]
fn help_lists_visible_commands_only() {
    let t = table();
    let all = heiti::help(&t, &[]).unwrap();
    assert!(all.contains("jobs allow"), "{all}");
    assert!(all.contains("Let a project run jobs"), "{all}");
    assert!(
        !all.contains("inner"),
        "a hidden command is not listed: {all}"
    );
    let one = heiti::help(&t, &["jobs", "allow"]).unwrap();
    assert!(
        one.contains("prog jobs allow PROJECT [--tier full|reduced]"),
        "{one}"
    );
    assert!(one.contains("how much"), "{one}");
}

#[test]
fn duplicate_path_is_a_conflict() {
    let e = Table::new("prog", [(&LIST, None), (&LIST, None)])
        .err()
        .unwrap();
    assert_eq!(e.kind(), villa::Kind::Conflict);
}

// --- the property: a random table, random argv ---

fn word() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "a", "b", "c", "--x", "--y=1", "-z", "--", "v", "--help",
    ])
}

fn leak<T>(v: T) -> &'static T {
    Box::leak(Box::new(v))
}

fn random_table() -> impl Strategy<Value = Table> {
    let cmd = (
        prop::sample::select(vec!["a", "b", "c"]),
        prop::option::of(prop::sample::select(vec!["a", "b", "v"])),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(first, second, has_arg, has_val, hidden)| {
            let path: &'static [&'static str] = match second {
                Some(s) => leak(vec![first, s]),
                None => leak(vec![first]),
            };
            let args: &'static [Arg] = if has_arg {
                leak(vec![Arg {
                    name: "V",
                    kind: Kind::Text,
                    required: false,
                    repeat: true,
                    doc: "",
                }])
            } else {
                &[]
            };
            let opts: &'static [Opt] = leak(vec![
                Opt {
                    long: "x",
                    value: has_val.then_some(Kind::Text),
                    ..NO_OPT
                },
                Opt {
                    long: "y",
                    short: Some('z'),
                    ..NO_OPT
                },
            ]);
            leak(Cmd {
                path,
                args,
                opts,
                hidden,
                ..Cmd::EMPTY
            })
        });
    prop::collection::vec(cmd, 1..5).prop_map(|cmds| {
        let mut seen: Vec<&[&str]> = Vec::new();
        let mut entries: Vec<(&'static Cmd, Option<heiti::Handler>)> = Vec::new();
        for c in cmds {
            if !seen.contains(&c.path) {
                seen.push(c.path);
                entries.push((c, None));
            }
        }
        Table::new("p", entries).unwrap()
    })
}

proptest! {
    #[test]
    fn parse_never_panics_and_accepts_only_the_table(
        t in random_table(),
        words in prop::collection::vec(word(), 0..7),
    ) {
        if let Ok(m) = heiti::parse(&t, words.iter().map(OsString::from)) {
            let cmd = t.cmds().find(|c| c.path == m.path());
            prop_assert!(cmd.is_some(), "an accepted path is in the table: {:?}", m.path());
            let cmd = cmd.unwrap();
            let positional = m.all("V").len();
            prop_assert!(cmd.args.iter().any(|a| a.name == "V") || positional == 0);
            for o in ["x", "y"] {
                if m.flag(o) {
                    prop_assert!(cmd.opts.iter().any(|c| c.long == o));
                }
            }
        }
    }
}
