//! The table of the programs that drgnx knows: their subcommands and their plain flags (docs/develop/coordination.md,
//! "The plain flags"). A flag is plain only in the spelling that stands here; all else asks. A later version may make
//! the table longer: a stored rule keeps its own list, so it does not get wider.

use serde::{Deserialize, Serialize};

/// What a value or a positional word may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Number,
    Name,
    Lint,
    /// `N` or `N,N`.
    Range,
    /// sed's `N,Np`.
    Lines,
    Text,
    /// A commit, or a file (git).
    Commit,
    Path,
    /// `./PATH`, also with `/...` at the end.
    GoPath,
    /// A path, also with `::NAME` behind it.
    PytestPath,
    /// find's `-type`.
    FileType,
}

impl Kind {
    /// Whether VALUE is of this kind. No value begins with `-`, `+`, `@`, `:` or `=`, and only a text holds `=`.
    pub fn takes(self, value: &str) -> bool {
        if value.is_empty() || value.starts_with(['-', '+', '@', ':', '=']) {
            return false;
        }
        if self != Kind::Text && value.contains('=') {
            return false;
        }
        let name = |v: &str, more: &str| {
            v.chars()
                .all(|c| c.is_ascii_alphanumeric() || more.contains(c))
        };
        let number = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
        let range = |v: &str| match v.split_once(',') {
            Some((a, b)) => number(a) && number(b),
            None => number(v),
        };
        match self {
            Kind::Number => number(value),
            Kind::Name => name(value, "_-.:"),
            Kind::Lint => name(value, "_-:"),
            Kind::Range => range(value),
            Kind::Lines => value.strip_suffix('p').is_some_and(range),
            Kind::Text => true,
            Kind::Commit => !value.contains([':', ' ']),
            Kind::Path => true,
            Kind::GoPath => {
                value.starts_with("./")
                    && value
                        .find("...")
                        .is_none_or(|at| at + 3 == value.len() && value[..at].ends_with('/'))
            }
            Kind::PytestPath => value
                .split_once("::")
                .is_none_or(|(path, test)| !path.is_empty() && name(test, "_-.:")),
            Kind::FileType => matches!(value, "f" | "d"),
        }
    }
}

/// A flag, and the kind of its value; a flag that ends in `=` has its value joined to it.
type Flag = (&'static str, Option<Kind>);

/// What may stand behind `--`.
pub struct After {
    pub flags: &'static [Flag],
    pub positional: Option<Kind>,
}

/// One program, or one subcommand of it.
pub struct Entry {
    /// The program and its subcommand.
    pub words: &'static [&'static str],
    /// Whether the next word is a fixed NAME (`npm run`, `make`).
    pub named: bool,
    /// Whether it runs code of the project.
    pub runs: bool,
    /// Whether it answers only in a folder that the user trusted: git runs what the repository's settings name.
    pub git: bool,
    pub flags: &'static [Flag],
    /// Whether `-N` is a flag.
    pub count: bool,
    /// The kinds of the positional words in order; the last one repeats.
    pub positional: &'static [Kind],
    pub min: usize,
    pub max: usize,
    pub after: Option<After>,
}

const MANY: usize = usize::MAX;

const NONE: Entry = Entry {
    words: &[],
    named: false,
    runs: false,
    git: false,
    flags: &[],
    count: false,
    positional: &[],
    min: 0,
    max: 0,
    after: None,
};

const P: Option<Kind> = Some(Kind::Name);
const N: Option<Kind> = Some(Kind::Number);
const T: Option<Kind> = Some(Kind::Text);

const CARGO_TEST: &[Flag] = &[
    ("-p", P),
    ("--workspace", None),
    ("--lib", None),
    ("--bins", None),
    ("--tests", None),
    ("--test", P),
    ("--doc", None),
    ("--all-targets", None),
    ("--features", P),
    ("--all-features", None),
    ("--no-default-features", None),
    ("--release", None),
    ("--no-run", None),
    ("--no-fail-fast", None),
    ("-q", None),
    ("-v", None),
    ("--locked", None),
    ("--offline", None),
];

const CARGO_CHECK: &[Flag] = &[
    ("-p", P),
    ("--workspace", None),
    ("--lib", None),
    ("--bins", None),
    ("--tests", None),
    ("--test", P),
    ("--all-targets", None),
    ("--features", P),
    ("--all-features", None),
    ("--no-default-features", None),
    ("--release", None),
    ("-q", None),
    ("-v", None),
    ("--locked", None),
    ("--offline", None),
];

const GREP: &[Flag] = &[
    ("-n", None),
    ("-i", None),
    ("-w", None),
    ("-l", None),
    ("-c", None),
    ("-F", None),
    ("-E", None),
    ("-A", N),
    ("-B", N),
    ("-C", N),
];

/// The entries of the table.
pub const TABLE: &[Entry] = &[
    Entry {
        words: &["cargo", "test"],
        runs: true,
        flags: CARGO_TEST,
        positional: &[Kind::Name],
        max: 1,
        after: Some(After {
            flags: &[
                ("--exact", None),
                ("--ignored", None),
                ("--include-ignored", None),
                ("--nocapture", None),
                ("--no-capture", None),
                ("--show-output", None),
                ("--list", None),
                ("--skip", P),
                ("--test-threads", N),
            ],
            positional: P,
        }),
        ..NONE
    },
    Entry {
        words: &["cargo", "check"],
        runs: true,
        flags: CARGO_CHECK,
        ..NONE
    },
    Entry {
        words: &["cargo", "clippy"],
        runs: true,
        flags: CARGO_CHECK,
        after: Some(After {
            flags: &[
                ("-D", Some(Kind::Lint)),
                ("-W", Some(Kind::Lint)),
                ("-A", Some(Kind::Lint)),
            ],
            positional: None,
        }),
        ..NONE
    },
    Entry {
        words: &["cargo", "fmt"],
        runs: true,
        flags: &[("--check", None), ("--all", None), ("-p", P)],
        ..NONE
    },
    Entry {
        words: &["npm", "test"],
        runs: true,
        ..NONE
    },
    Entry {
        words: &["npm", "run"],
        named: true,
        runs: true,
        ..NONE
    },
    Entry {
        words: &["make"],
        named: true,
        runs: true,
        ..NONE
    },
    Entry {
        words: &["pytest"],
        runs: true,
        flags: &[
            ("-x", None),
            ("-q", None),
            ("-v", None),
            ("-s", None),
            ("-k", T),
            ("-m", T),
            ("--lf", None),
            ("--ff", None),
            ("--maxfail=", N),
        ],
        positional: &[Kind::PytestPath],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["go", "test"],
        runs: true,
        flags: &[
            ("-run", T),
            ("-v", None),
            ("-race", None),
            ("-short", None),
            ("-count", N),
            ("-count=", N),
        ],
        positional: &[Kind::GoPath],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "status"],
        git: true,
        flags: &[
            ("-s", None),
            ("--short", None),
            ("-b", None),
            ("--branch", None),
            ("--porcelain", None),
        ],
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "diff"],
        git: true,
        flags: &[
            ("--stat", None),
            ("--name-only", None),
            ("--name-status", None),
            ("--cached", None),
            ("--staged", None),
        ],
        positional: &[Kind::Commit],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "log"],
        git: true,
        flags: &[
            ("-n", N),
            ("--oneline", None),
            ("--stat", None),
            ("--name-only", None),
            ("--name-status", None),
            ("--graph", None),
        ],
        count: true,
        positional: &[Kind::Commit],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "show"],
        git: true,
        flags: &[
            ("--stat", None),
            ("--name-only", None),
            ("--name-status", None),
            ("--oneline", None),
        ],
        positional: &[Kind::Commit],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "blame"],
        git: true,
        flags: &[("-L", Some(Kind::Range))],
        positional: &[Kind::Path],
        min: 1,
        max: 1,
        ..NONE
    },
    Entry {
        words: &["git", "add"],
        git: true,
        runs: true,
        positional: &[Kind::Path],
        min: 1,
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["git", "commit"],
        git: true,
        runs: true,
        flags: &[("-m", T)],
        ..NONE
    },
    Entry {
        words: &["rg"],
        flags: &[
            ("-n", None),
            ("-i", None),
            ("-w", None),
            ("-l", None),
            ("-c", None),
            ("-F", None),
            ("-t", P),
            ("-A", N),
            ("-B", N),
            ("-C", N),
        ],
        positional: &[Kind::Text, Kind::Path],
        min: 1,
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["grep"],
        flags: GREP,
        positional: &[Kind::Text, Kind::Path],
        min: 1,
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["find"],
        flags: &[
            ("-name", T),
            ("-iname", T),
            ("-path", T),
            ("-type", Some(Kind::FileType)),
            ("-maxdepth", N),
            ("-mindepth", N),
        ],
        positional: &[Kind::Path],
        min: 1,
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["sed"],
        flags: &[("-n", None)],
        positional: &[Kind::Lines, Kind::Path],
        min: 2,
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["ls"],
        flags: &[
            ("-l", None),
            ("-a", None),
            ("-1", None),
            ("-h", None),
            ("-la", None),
            ("-al", None),
            ("-lh", None),
        ],
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["cat"],
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["head"],
        flags: &[("-n", N)],
        count: true,
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["tail"],
        flags: &[("-n", N)],
        count: true,
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
    Entry {
        words: &["wc"],
        flags: &[("-l", None)],
        positional: &[Kind::Path],
        max: MANY,
        ..NONE
    },
];

/// A command of the table with its words sorted.
#[derive(Clone)]
pub struct Call {
    pub entry: &'static Entry,
    /// The program, the subcommand and the fixed name.
    pub words: Vec<String>,
    /// The flags that it has, as the table spells them (`-N` for a count).
    pub flags: Vec<String>,
    /// The flags behind `--`.
    pub after: Vec<String>,
    /// The positional words and the values of the flags.
    pub values: Vec<(Kind, String)>,
}

/// What the table says of a command.
pub enum Looked {
    /// The program or subcommand is not in the table: only the exact words can be allowed.
    Unknown,
    /// In the table, with a word that is not plain: it asks, and it gets no rule.
    Bad,
    Is(Call),
}

/// The programs of the table whose first word after the name is a subcommand.
pub(super) const WITH_SUBCOMMANDS: [&str; 4] = ["cargo", "git", "go", "npm"];

/// ARGS (the program first) against the table.
pub fn look(args: &[String]) -> Looked {
    let program = args.first().map(String::as_str).unwrap_or_default();
    let found = TABLE.iter().find(|e| {
        args.len() >= e.words.len() && e.words.iter().zip(args).all(|(w, a)| *w == a.as_str())
    });
    let Some(entry) = found else {
        let option = args.get(1).is_some_and(|a| a.starts_with(['-', '+']));
        return if option && WITH_SUBCOMMANDS.contains(&program) {
            Looked::Bad
        } else {
            Looked::Unknown
        };
    };
    let mut at = entry.words.len();
    if entry.named {
        match args.get(at) {
            Some(name) if Kind::Name.takes(name) => at += 1,
            Some(_) => return Looked::Bad,
            None => return Looked::Unknown,
        }
    }
    sorted(entry, args, at).map_or(Looked::Bad, Looked::Is)
}

/// The words of ARGS from FIRST, sorted by ENTRY; none when one is not plain.
fn sorted(entry: &'static Entry, args: &[String], first: usize) -> Option<Call> {
    let mut call = Call {
        entry,
        words: args.get(..first)?.to_vec(),
        flags: Vec::new(),
        after: Vec::new(),
        values: Vec::new(),
    };
    let program = entry.words.first().copied().unwrap_or_default();
    if program == "sed" && args.get(first).map(String::as_str) != Some("-n") {
        return None;
    }
    let (mut positional, mut flagged, mut behind) = (0, false, false);
    let mut rest = args.get(first..)?.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" && !behind {
            entry.after.as_ref()?;
            behind = true;
            continue;
        }
        if let Some(dashed) = arg.strip_prefix('-') {
            let flags = match &entry.after {
                Some(after) if behind => after.flags,
                _ => entry.flags,
            };
            let spelled = flags.iter().find_map(|(flag, value)| {
                if flag.ends_with('=') {
                    Some((*flag, *value, Some(arg.strip_prefix(flag)?.to_owned())))
                } else {
                    (arg == flag).then_some((*flag, *value, None))
                }
            });
            let spelled = match spelled {
                Some((flag, value, joined)) => {
                    if let Some(kind) = value {
                        let value = joined.or_else(|| rest.next().cloned())?;
                        if !kind.takes(&value) {
                            return None;
                        }
                        call.values.push((kind, value));
                    }
                    flag.to_owned()
                }
                None if entry.count && !behind && Kind::Number.takes(dashed) => "-N".into(),
                None => return None,
            };
            flagged = true;
            if behind {
                call.after.push(spelled);
            } else {
                call.flags.push(spelled);
            }
            continue;
        }
        // find's paths stand in front of its expression
        if program == "find" && flagged {
            return None;
        }
        let kind = if behind {
            entry.after.as_ref()?.positional?
        } else {
            if positional == entry.max {
                return None;
            }
            let kind = entry
                .positional
                .get(positional)
                .or(entry.positional.last())?;
            positional += 1;
            *kind
        };
        if !kind.takes(arg) {
            return None;
        }
        call.values.push((kind, arg.clone()));
    }
    let message = program != "git"
        || entry.words.get(1) != Some(&"commit")
        || call.flags.iter().any(|f| f == "-m");
    (positional >= entry.min && message).then_some(call)
}
