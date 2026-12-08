//! heiti (*heiti*, a name: the poets' lists of names): the one owner of command-line parsing (the cli standard,
//! docs/develop/standards/cli.md).
//!
//! A program declares each command once, as a [`Cmd`] with [`command!`] next to its handler. One [`Table`] then drives:
//! - [`parse`]: the command path and the typed values, or a usage error that names the nearest command or option;
//! - [`help`]: `--help` and `help WORDS`, from the same table;
//! - [`man`]: roff man pages, one for the program and one for each command group;
//! - [`script`]: zsh, bash and fish completion, with the hub's live values for the hub kinds.
//!
//! `heiti` is synchronous: it starts no thread and no runtime.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::process::ExitCode;

mod complete;
mod help;
mod man;
mod parse;

pub use complete::{Shell, script};
pub use help::{help, synopsis};
pub use man::{man, pages};
pub use parse::{parse, run};

#[doc(hidden)]
pub use inventory;

/// What an argument or an option value is. A kind has one owner of its values; the hub kinds are answered by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Any text (must be UTF-8).
    Text,
    /// A whole number (must be UTF-8 digits).
    Int,
    /// A path, exact bytes kept; may not exist.
    Path,
    /// A folder, exact bytes kept.
    Dir,
    /// A file, exact bytes kept.
    File,
    /// One of a fixed set of words.
    Choice(&'static [&'static str]),
    /// A git commit (answered by the hub's index).
    Commit,
    JobId,
    Runner,
    Project,
    Plan,
    Task,
    Session,
    Recording,
    Artifact,
    Worktree,
    Machine,
    /// A secret value: never completed, never echoed, never in a man page example.
    Secret,
    /// Every word after it, untouched (also words that start with `-`).
    Rest,
}

impl Kind {
    /// Whether the hub answers the values of this kind (completion asks it).
    pub fn is_hub(self) -> bool {
        self.hub_name().is_some()
    }

    /// The kind's name on the `complete` command line and on the wire; None for a kind the hub never answers.
    pub fn hub_name(self) -> Option<&'static str> {
        Some(match self {
            Kind::Commit => "commit",
            Kind::JobId => "job",
            Kind::Runner => "runner",
            Kind::Project => "project",
            Kind::Plan => "plan",
            Kind::Task => "task",
            Kind::Session => "session",
            Kind::Recording => "recording",
            Kind::Artifact => "artifact",
            Kind::Worktree => "worktree",
            Kind::Machine => "machine",
            _ => return None,
        })
    }

    /// The word a synopsis shows for a value of this kind (`full|reduced` for a choice; `VALUE` for a secret).
    pub fn placeholder(self) -> String {
        match self {
            Kind::Choice(words) => words.join("|"),
            Kind::Text => "TEXT".into(),
            Kind::Int => "N".into(),
            Kind::Path => "PATH".into(),
            Kind::Dir => "DIR".into(),
            Kind::File => "FILE".into(),
            Kind::Commit => "COMMIT".into(),
            Kind::JobId => "JOB".into(),
            Kind::Runner => "RUNNER".into(),
            Kind::Project => "PROJECT".into(),
            Kind::Plan => "PLAN".into(),
            Kind::Task => "TASK".into(),
            Kind::Session => "SESSION".into(),
            Kind::Recording => "RECORDING".into(),
            Kind::Artifact => "ARTIFACT".into(),
            Kind::Worktree => "WORKTREE".into(),
            Kind::Machine => "MACHINE".into(),
            Kind::Secret => "VALUE".into(),
            Kind::Rest => "WORD".into(),
        }
    }

    /// Whether a value of this kind must be UTF-8 (the others keep the bytes exact).
    pub(crate) fn needs_utf8(self) -> bool {
        !matches!(
            self,
            Kind::Path | Kind::Dir | Kind::File | Kind::Rest | Kind::Secret
        )
    }
}

/// A positional argument.
#[derive(Debug, Clone, Copy)]
pub struct Arg {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    /// Takes every word that is left (one argument at the end of the list).
    pub repeat: bool,
    pub doc: &'static str,
}

/// An option: `--long`, an optional `-s`, and a value of a kind or none (a flag).
#[derive(Debug, Clone, Copy)]
pub struct Opt {
    pub long: &'static str,
    pub short: Option<char>,
    pub value: Option<Kind>,
    /// May be given more than once.
    pub repeat: bool,
    /// What [`Matches::one`] answers when the option is absent. Never for a secret.
    pub default: Option<&'static str>,
    pub doc: &'static str,
}

/// Options of which at most one may be given (exactly one when `required`).
#[derive(Debug, Clone, Copy)]
pub struct Group {
    pub opts: &'static [&'static str],
    pub required: bool,
}

/// One exit code a command uses.
#[derive(Debug, Clone, Copy)]
pub struct Exit {
    pub code: u8,
    pub doc: &'static str,
}

/// One command of a program. `path` is its words (`["jobs", "allow"]`).
#[derive(Debug, Clone, Copy)]
pub struct Cmd {
    pub path: &'static [&'static str],
    pub summary: &'static str,
    /// The man page text, markdown (headings, paragraphs, lists, code).
    pub doc: &'static str,
    pub examples: &'static [&'static str],
    pub args: &'static [Arg],
    pub opts: &'static [Opt],
    pub groups: &'static [Group],
    pub exits: &'static [Exit],
    /// Parsed, never listed or completed (the internal commands).
    pub hidden: bool,
}

impl Cmd {
    /// A command with nothing set: declare the rest with `..Cmd::EMPTY`.
    pub const EMPTY: Cmd = Cmd {
        path: &[],
        summary: "",
        doc: "",
        examples: &[],
        args: &[],
        opts: &[],
        groups: &[],
        exits: &[],
        hidden: false,
    };

    pub(crate) fn opt(&self, long: &str) -> Option<&Opt> {
        self.opts.iter().find(|o| o.long == long)
    }
}

/// A command's code: what runs when its words match.
pub type Handler = fn(&Matches) -> villa::Result<ExitCode>;

/// What [`command!`] submits: a link-time registration.
pub struct Registration {
    pub program: &'static str,
    pub cmd: &'static Cmd,
    pub handler: Handler,
}

inventory::collect!(Registration);

/// Register a command at link time, next to its handler:
///
/// ```ignore
/// heiti::command!("ratatoskr", ALLOW, allow);
/// ```
///
/// `ALLOW` is a `const` or `static` [`Cmd`]; `allow` is a [`Handler`].
#[macro_export]
macro_rules! command {
    ($program:expr, $cmd:path, $handler:path) => {
        $crate::inventory::submit! {
            $crate::Registration { program: $program, cmd: &$cmd, handler: $handler }
        }
    };
}

/// The commands of one program.
pub struct Table {
    program: String,
    entries: Vec<(&'static Cmd, Option<Handler>)>,
}

impl Table {
    /// A table of COMMANDS (a handler is optional: a table can be only for help, man pages and completion). A second
    /// command with the same path is a [`villa::Kind::Conflict`].
    pub fn new(
        program: &str,
        commands: impl IntoIterator<Item = (&'static Cmd, Option<Handler>)>,
    ) -> villa::Result<Table> {
        let mut entries: Vec<(&'static Cmd, Option<Handler>)> = Vec::new();
        for (cmd, handler) in commands {
            if entries.iter().any(|(c, _)| c.path == cmd.path) {
                return Err(villa::Error::conflict(format!(
                    "two commands have the path `{}`",
                    cmd.path.join(" ")
                )));
            }
            entries.push((cmd, handler));
        }
        entries.sort_by(|a, b| a.0.path.cmp(b.0.path));
        Ok(Table {
            program: program.to_owned(),
            entries,
        })
    }

    /// The table of every command [`command!`] registered for PROGRAM in this binary.
    pub fn linked(program: &str) -> villa::Result<Table> {
        Table::new(
            program,
            inventory::iter::<Registration>
                .into_iter()
                .filter(|r| r.program == program)
                .map(|r| (r.cmd, Some(r.handler))),
        )
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    /// Every command, by path (hidden ones too).
    pub fn cmds(&self) -> impl Iterator<Item = &'static Cmd> + '_ {
        self.entries.iter().map(|(c, _)| *c)
    }

    pub(crate) fn find(&self, path: &[&str]) -> Option<(&'static Cmd, Option<Handler>)> {
        self.entries
            .iter()
            .find(|(c, _)| c.path == path)
            .map(|(c, h)| (*c, *h))
    }

    /// The commands that are listed: not hidden.
    pub(crate) fn visible(&self) -> impl Iterator<Item = &'static Cmd> + '_ {
        self.cmds().filter(|c| !c.hidden)
    }
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("program", &self.program)
            .field("commands", &self.entries.len())
            .finish()
    }
}

/// The result of [`parse`]: the command and the typed values.
pub struct Matches {
    pub(crate) cmd: &'static Cmd,
    pub(crate) opts: Vec<(&'static str, Vec<OsString>)>,
    pub(crate) args: Vec<(&'static str, Vec<OsString>)>,
    pub(crate) rest: Vec<OsString>,
}

/// Shows the command and the names given, never a value: an option can hold a secret.
impl std::fmt::Debug for Matches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let given: Vec<&str> = self.opts.iter().map(|(n, _)| *n).collect();
        f.debug_struct("Matches")
            .field("path", &self.cmd.path)
            .field("options", &given)
            .finish_non_exhaustive()
    }
}

impl Matches {
    /// The command's words.
    pub fn path(&self) -> &'static [&'static str] {
        self.cmd.path
    }

    /// Whether the option was given.
    pub fn flag(&self, long: &str) -> bool {
        self.opts.iter().any(|(n, _)| *n == long)
    }

    /// The value of an option or argument (the last one given), else the option's default.
    pub fn one(&self, name: &str) -> Option<&OsStr> {
        self.all(name)
            .last()
            .map(OsString::as_os_str)
            .or_else(|| self.cmd.opt(name).and_then(|o| o.default).map(OsStr::new))
    }

    /// Every value of an option or argument, in order.
    pub fn all(&self, name: &str) -> &[OsString] {
        self.opts
            .iter()
            .chain(&self.args)
            .find(|(n, _)| *n == name)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    /// A whole-number value (the parser already refused a bad one).
    pub fn int(&self, name: &str) -> villa::Result<Option<i64>> {
        match self.one(name) {
            None => Ok(None),
            Some(v) => v
                .to_str()
                .and_then(|s| s.parse::<i64>().ok())
                .map(Some)
                .ok_or_else(|| villa::Error::invalid(format!("`{name}` is not a whole number"))),
        }
    }

    /// The words of a `Rest` argument, untouched.
    pub fn rest(&self) -> &[OsString] {
        &self.rest
    }
}
