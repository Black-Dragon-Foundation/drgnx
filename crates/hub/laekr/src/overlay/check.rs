//! `tx check` (spec §5.4, plan Task 11): what is wrong in the files that the overlay changed, and the token that binds a
//! later `tx commit` to exactly the texts the check saw.
//!
//! A check lists only the problems on changed lines and one line on each side, so an old fault in a file does not hide the
//! new ones. It runs the tree-sitter parse, the resolver's `unresolved`, the formatter that the setting
//! `workbench.format-command` names and the command that `workbench.file-rules-command` names; a command with no setting says
//! "not set" in the verdict. A file with no grammar is named in the verdict (`no_parser`) and still counts in the token.

use std::collections::{BTreeMap, BTreeSet};

use hrafn::chunk::ParserSet;
use hrafn::files::Lang;
use hrafn::resolve::ResolveView;

/// The most bytes of the verdict's text.
pub const VERDICT_MAX: usize = 2048;
/// The most bytes of the list of the checked files; a longer list is its count.
const NAMES_MAX: usize = 1_000;

/// One file the overlay changed: its text on the disk when the overlay first touched it, and its text in the overlay (none:
/// the overlay deletes it; the text before of a new file is none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// One thing that is wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Parse {
        path: String,
        line: u32,
    },
    Unresolved {
        path: String,
        line: u32,
        name: String,
    },
    Format {
        path: String,
        line: u32,
    },
    Rule {
        path: String,
        line: u32,
        rule: String,
    },
}

/// The commands the two settings name (`workbench.format-command`, `workbench.file-rules-command`); none: not set. They run
/// in DIR (the worktree's folder; none: the hub's own).
#[derive(Clone, Debug, Default)]
pub struct Commands {
    pub format: Option<String>,
    pub rules: Option<String>,
    pub dir: Option<std::path::PathBuf>,
}

/// The longest a command of the two settings runs.
const COMMAND_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// CMD (a shell command line, from a setting) with PATH as its last argument, and TEXT on its stdin when given: its stdout.
/// A command that does not start, ends with a non-zero status or takes over [`COMMAND_MAX`] is an error with what it said.
fn run_command(
    b: &saman::Blocking,
    dir: &std::path::Path,
    cmd: &str,
    path: &str,
    text: Option<&str>,
) -> Result<String, String> {
    let mut c = stofn::proc::Command::new("/bin/sh");
    c.arg("-c").arg(format!("{cmd} \"$@\"")).arg("sh").arg(path);
    stofn::git::run(b, c, dir, text.map(str::as_bytes), Some(COMMAND_MAX), None)
        .map(|out| String::from_utf8_lossy(&out).into_owned())
        .map_err(|e| e.to_string())
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Verdict {
    /// The files that the check saw. None: the overlay is empty, and there is no token.
    pub files: Vec<String>,
    /// `spor::overlay::overlay_hash` of the texts that the check saw.
    pub token: String,
    pub problems: Vec<Problem>,
    /// The changed files that have no grammar.
    pub no_parser: Vec<String>,
    /// The parts that ran with no setting (`format-command`, `file-rules-command`).
    pub not_set: Vec<&'static str>,
    /// The changed files of which the editor has unsaved text: `commit` writes nothing while there is one.
    pub unsaved: Vec<String>,
}

impl Problem {
    fn key(&self) -> (&str, u32) {
        match self {
            Problem::Parse { path, line }
            | Problem::Unresolved { path, line, .. }
            | Problem::Format { path, line }
            | Problem::Rule { path, line, .. } => (path, *line),
        }
    }

    fn line(&self) -> String {
        let (path, line) = self.key();
        match self {
            Problem::Parse { .. } => format!("{path}:{line}: parse error"),
            Problem::Unresolved { name, .. } => format!("{path}:{line}: unresolved `{name}`"),
            Problem::Format { .. } => format!("{path}:{line}: not formatted"),
            Problem::Rule { rule, .. } => format!("{path}:{line}: rule {rule}"),
        }
    }
}

impl Verdict {
    /// The verdict as the agent reads it: at most [`VERDICT_MAX`] bytes; more problems end with their count.
    pub fn text(&self) -> String {
        let mut notes = String::new();
        if !self.no_parser.is_empty() {
            notes.push_str(&format!("no parser: {}\n", self.no_parser.join(", ")));
        }
        for part in &self.not_set {
            notes.push_str(&format!("{part}: not set\n"));
        }
        // the notes come first, so that the last line is the count of the problems left out
        if !self.unsaved.is_empty() {
            notes.push_str(&format!(
                "unsaved in the editor: {} (tx commit writes nothing while it is so)\n",
                self.unsaved.join(", ")
            ));
        }
        if self.files.is_empty() {
            return "nothing to check: the overlay is empty\n".to_owned();
        }
        let mut names = self.files.join(", ");
        if names.len() > NAMES_MAX {
            names = format!("{} files (`tx status` names them)", self.files.len());
        }
        let mut out = format!("token: {}\nchecked: {names}\n{notes}", self.token);
        if self.problems.is_empty() {
            out.push_str("no problems\n");
        }
        // the notes and the last line (the count) keep their room
        let room = VERDICT_MAX.saturating_sub(notes.len() + 48);
        let mut shown = 0;
        for p in &self.problems {
            let line = p.line();
            if out.len() + line.len() + 1 > room {
                break;
            }
            out.push_str(&line);
            out.push('\n');
            shown += 1;
        }
        let left = self.problems.len() - shown;
        if left > 0 {
            out.push_str(&format!("… and {left} more problems\n"));
        }
        out
    }
}

/// The lines of AFTER (from 1) that differ from BEFORE, and one line on each side of them.
fn changed_lines(before: Option<&str>, after: &str) -> BTreeSet<u32> {
    let diff = similar::TextDiff::from_lines(before.unwrap_or(""), after);
    let mut lines = BTreeSet::new();
    for op in diff.ops() {
        let (tag, _, new) = op.as_tag_tuple();
        match tag {
            similar::DiffTag::Equal => {}
            similar::DiffTag::Delete => {
                lines.insert(new.start as u32);
                lines.insert(new.start as u32 + 1);
            }
            _ => lines.extend(new.map(|i| i as u32 + 1)),
        }
    }
    let wide: Vec<u32> = lines
        .iter()
        .flat_map(|l| [l.saturating_sub(1), l + 1])
        .collect();
    lines.extend(wide);
    lines
}

/// Checks CHANGED, with SET's grammars and the files of VIEW (the overlay's texts over the project's).
pub fn check(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    changed: &[Changed],
    commands: &Commands,
) -> villa::Result<Verdict> {
    let mut problems = Vec::new();
    let mut no_parser = Vec::new();
    for c in changed {
        let Some(after) = &c.after else {
            continue;
        };
        let (lang, _) = hrafn::files::classify(&c.path, after.as_bytes());
        let Some(errors) = hrafn::resolve::parse_error_lines(set, lang, after) else {
            no_parser.push(c.path.clone());
            continue;
        };
        let near = changed_lines(c.before.as_deref(), after);
        for line in errors.into_iter().filter(|l| near.contains(l)) {
            problems.push(Problem::Parse {
                path: c.path.clone(),
                line,
            });
        }
        if lang == Lang::Rust {
            for (line, name) in hrafn::resolve::unresolved(b, set, view, &c.path, after)? {
                if near.contains(&line) {
                    problems.push(Problem::Unresolved {
                        path: c.path.clone(),
                        line,
                        name,
                    });
                }
            }
        }
    }
    // the two commands of the settings: a failure of one is a problem of the verdict, never a pass
    let dir = commands
        .dir
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("."));
    for c in changed {
        let Some(after) = &c.after else {
            continue;
        };
        let near = changed_lines(c.before.as_deref(), after);
        if let Some(cmd) = &commands.format {
            match run_command(b, dir, cmd, &c.path, Some(after)) {
                Ok(formatted) => {
                    if let Some(line) = changed_lines(Some(&formatted), after)
                        .into_iter()
                        .find(|l| near.contains(l))
                        .filter(|_| formatted != *after)
                    {
                        problems.push(Problem::Format {
                            path: c.path.clone(),
                            line,
                        });
                    }
                }
                Err(e) => problems.push(Problem::Rule {
                    path: c.path.clone(),
                    line: 1,
                    rule: format!("format-command failed: {e}"),
                }),
            }
        }
        if let Some(cmd) = &commands.rules
            && let Err(said) = run_command(b, dir, cmd, &c.path, None)
        {
            for rule in said.lines().filter(|l| !l.trim().is_empty()) {
                problems.push(Problem::Rule {
                    path: c.path.clone(),
                    line: 1,
                    rule: rule.trim().to_owned(),
                });
            }
        }
    }
    problems.sort_by(|a, b| a.key().cmp(&b.key()));
    no_parser.sort();
    let not_set = [
        ("format-command", &commands.format),
        ("file-rules-command", &commands.rules),
    ]
    .into_iter()
    .filter(|(_, command)| command.is_none())
    .map(|(part, _)| part)
    .collect();
    Ok(Verdict {
        files: changed.iter().map(|c| c.path.clone()).collect(),
        token: spor::overlay::overlay_hash(&texts_of(changed)),
        problems,
        no_parser,
        not_set,
        unsaved: Vec::new(),
    })
}

/// The texts that a check saw, as the token's input: the path and the overlay's text of each changed file.
pub fn texts_of(changed: &[Changed]) -> BTreeMap<String, Option<String>> {
    changed
        .iter()
        .map(|c| (c.path.clone(), c.after.clone()))
        .collect()
}

#[cfg(test)]
mod tests;
