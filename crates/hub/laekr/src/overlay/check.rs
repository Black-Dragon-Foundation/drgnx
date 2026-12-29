//! `tx check` (spec §5.4, plan Task 11): what is wrong in the files that the overlay changed, and the token that binds a
//! later `tx commit` to exactly the texts the check saw.
//!
//! It runs the tree-sitter parse, the resolver's `unresolved`, the formatter that the setting `workbench.format-command`
//! names and the command that `workbench.file-rules-command` names; a command with no setting says "not set" in the
//! verdict. It runs no compiler.
//!
//! Every parse error of a changed file is listed, one that was there before the change with that mark: the parser reports
//! a brace fault far from the edit. An unresolved name and a format difference are listed on the changed lines and one
//! line on each side only. A file that no parser read is "not checked" with the reason, and still counts in the token.

use std::collections::{BTreeMap, BTreeSet};

use hrafn::chunk::ParserSet;
use hrafn::files::Lang;
use hrafn::resolve::{ParseFault, ResolveView, parse_faults};

/// The most bytes of the verdict's text.
pub const VERDICT_MAX: usize = 2048;
/// The most bytes of the list of the checked files; a longer list is its count.
const NAMES_MAX: usize = 1_000;
/// The same for the files that one reason left unchecked.
const UNCHECKED_NAMES_MAX: usize = 300;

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
        /// The punctuation that the parser found missing.
        missing: Option<String>,
        /// The text before the change had it too.
        old: bool,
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
    /// The files of the token. None: the overlay is empty, and there is no token.
    pub files: Vec<String>,
    /// `spor::overlay::overlay_hash` of the texts that the check saw.
    pub token: String,
    pub problems: Vec<Problem>,
    /// The files that no parser read, each with why.
    pub not_checked: Vec<(String, String)>,
    /// The Rust files whose parse errors the Rust parser did not confirm, each with why: the grammar alone reports them.
    pub unconfirmed: Vec<(String, String)>,
    /// Whether a parser or a command of the settings read at least one file.
    pub ran: bool,
    /// The parts that ran with no setting (`format-command`, `file-rules-command`).
    pub not_set: Vec<&'static str>,
    /// The changed files of which the editor has unsaved text: `commit` writes nothing while there is one.
    pub unsaved: Vec<String>,
}

impl Problem {
    fn key(&self) -> (&str, u32) {
        match self {
            Problem::Parse { path, line, .. }
            | Problem::Unresolved { path, line, .. }
            | Problem::Format { path, line }
            | Problem::Rule { path, line, .. } => (path, *line),
        }
    }

    /// Whether the text before the change had it too.
    fn old(&self) -> bool {
        matches!(self, Problem::Parse { old: true, .. })
    }

    fn line(&self) -> String {
        let (path, line) = self.key();
        match self {
            Problem::Parse { missing, old, .. } => {
                let missing = missing
                    .as_ref()
                    .map_or_else(String::new, |token| format!(": missing `{token}`"));
                let old = if *old {
                    " (there before this change)"
                } else {
                    ""
                };
                format!("{path}:{line}: parse error{missing}{old}")
            }
            Problem::Unresolved { name, .. } => format!("{path}:{line}: unresolved `{name}`"),
            Problem::Format { .. } => format!("{path}:{line}: not formatted"),
            Problem::Rule { rule, .. } => format!("{path}:{line}: rule {rule}"),
        }
    }
}

/// One line in NOTES for each reason of FILES (a path and why): WHAT, the files of that reason (their count when the
/// names are long) and the reason.
fn by_reason(notes: &mut String, what: &str, files: &[(String, String)]) {
    let mut reasons: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, why) in files {
        reasons.entry(why).or_default().push(path);
    }
    for (why, paths) in reasons {
        let mut names = paths.join(", ");
        if names.len() > UNCHECKED_NAMES_MAX {
            names = format!("{} files", paths.len());
        }
        notes.push_str(&format!("{what}: {names} ({why})\n"));
    }
}
impl Verdict {
    /// The verdict as the agent reads it: at most [`VERDICT_MAX`] bytes; more problems end with their count. "no problems"
    /// stands only when a parser or a command read every file and none found a fault.
    pub fn text(&self) -> String {
        let mut notes = String::new();
        by_reason(&mut notes, "not checked", &self.not_checked);
        for part in &self.not_set {
            notes.push_str(&format!("{part}: not set\n"));
        }
        let what = "not confirmed by the Rust parser";
        by_reason(&mut notes, what, &self.unconfirmed);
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
        let mut out = format!("token: {}\nfiles: {names}\n{notes}", self.token);
        if self.problems.is_empty() {
            out.push_str(if !self.ran {
                "no check ran\n"
            } else if self.not_checked.is_empty() {
                "no problems\n"
            } else {
                "no problems found, but not every file was checked\n"
            });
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

/// Moves each of FAULTS, found in BEFORE, to its line of AFTER: a line that the change kept keeps its faults, a line that
/// it took away has none (line 0). A bracket missing at the end of the text stays at the end.
fn move_faults(faults: &mut [ParseFault], before: &str, after: &str) {
    let mut moved = BTreeMap::new();
    for op in similar::TextDiff::from_lines(before, after).ops() {
        let (tag, old, new) = op.as_tag_tuple();
        if tag == similar::DiffTag::Equal {
            moved.extend(old.zip(new).map(|(o, n)| (o as u32 + 1, n as u32 + 1)));
        }
    }
    // the parser puts a missing closing bracket behind the last token, which the change may have moved
    let last = |text: &str| text.trim_end().matches('\n').count() as u32 + 1;
    for fault in faults {
        let closer = matches!(fault.missing.as_deref(), Some("}" | ")" | "]"));
        fault.line = if closer && fault.line == last(before) {
            last(after)
        } else {
            moved.get(&fault.line).copied().unwrap_or(0)
        };
    }
}

/// Each of FAULTS with whether OLD had it. One old fault stands for one only: a second one at the same place is new.
fn paired(faults: Vec<ParseFault>, mut old: Vec<ParseFault>) -> Vec<(ParseFault, bool)> {
    let pair = |fault: ParseFault| {
        let was = old.iter().position(|o| *o == fault);
        if let Some(i) = was {
            old.swap_remove(i);
        }
        (fault, was.is_some())
    };
    faults.into_iter().map(pair).collect()
}

/// Every parse error of AFTER, wherever it stands, each marked when the text before had it too, and why the Rust parser
/// did not confirm them, if it did not; none: LANG has no grammar in SET. No filter by the changed lines: the parser
/// reports a brace too few or too many where it stops, not at the edit.
fn parse_problems(
    b: &saman::Blocking,
    set: &ParserSet,
    lang: Lang,
    c: &Changed,
    after: &str,
) -> Option<(Vec<Problem>, Option<&'static str>)> {
    let faults = parse_faults(b, set, lang, after)?;
    let mut old = Vec::new();
    if let Some(before) = c.before.as_deref() {
        old = parse_faults(b, set, lang, before)?.list;
        move_faults(&mut old, before, after);
    }
    let problem = |(fault, old): (ParseFault, bool)| Problem::Parse {
        path: c.path.clone(),
        line: fault.line,
        missing: fault.missing,
        old,
    };
    let problems = paired(faults.list, old).into_iter().map(problem).collect();
    Some((problems, faults.unconfirmed))
}

/// Why no parser read a file of LANG.
fn no_parser_for(lang: Lang) -> String {
    match lang {
        Lang::Org | Lang::Markdown | Lang::Notebook | Lang::Text => {
            "drgnx has no grammar for this file type".to_owned()
        }
        _ => format!("the {} grammar is not installed", lang.as_str()),
    }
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
    let mut not_checked = Vec::new();
    let mut unconfirmed = Vec::new();
    let mut ran = false;
    for c in changed {
        let Some(after) = &c.after else {
            not_checked.push((c.path.clone(), "the change deletes it".to_owned()));
            continue;
        };
        let (lang, _) = hrafn::files::classify(&c.path, after.as_bytes());
        let Some((parse, why)) = parse_problems(b, set, lang, c, after) else {
            not_checked.push((c.path.clone(), no_parser_for(lang)));
            continue;
        };
        ran = true;
        problems.extend(parse);
        unconfirmed.extend(why.map(|why| (c.path.clone(), why.to_owned())));
        if lang == Lang::Rust {
            let near = changed_lines(c.before.as_deref(), after);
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
        ran |= commands.format.is_some() || commands.rules.is_some();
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
    // the old faults last: the cut at the verdict's size takes them first
    problems.sort_by(|a, b| (a.old(), a.key()).cmp(&(b.old(), b.key())));
    problems.dedup();
    not_checked.sort();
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
        not_checked,
        unconfirmed,
        ran,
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
