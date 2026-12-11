//! The parser and the runner: the command words first, then the options and arguments in any order.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

use crate::{Cmd, Handler, Kind, Matches, Opt, Table};

fn usage(msg: impl Into<String>) -> villa::Error {
    villa::Error::invalid(msg)
}

/// The edit distance of two words, in characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != *cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// The word of CANDIDATES nearest to WORD: at most two edits, and fewer edits than the candidate has letters.
pub(crate) fn nearest<'a>(
    word: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    candidates
        .into_iter()
        .map(|c| (distance(word, c), c))
        .filter(|(d, c)| *d <= 2 && *d < c.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

/// Where the command words end.
struct Walk {
    path: Vec<&'static str>,
    /// How many words of the line the command words took.
    used: usize,
    entry: Option<(&'static Cmd, Option<Handler>)>,
    /// The word that is not a command word, when it is a word (not an option, not a non-UTF-8 word).
    stray: Option<String>,
}

/// The command words at the start of ARGV: each word that names a deeper command continues the path.
fn walk(t: &Table, argv: &[OsString]) -> Walk {
    let mut path: Vec<&'static str> = Vec::new();
    let mut used = 0;
    loop {
        let children: BTreeSet<&'static str> = t
            .cmds()
            .filter(|c| c.path.len() > path.len() && c.path.starts_with(&path))
            .map(|c| c.path[path.len()])
            .collect();
        let word = argv
            .get(used)
            .and_then(|w| w.to_str())
            .filter(|w| !w.starts_with('-'));
        match word.and_then(|w| children.iter().find(|c| **c == w)) {
            Some(child) => {
                path.push(child);
                used += 1;
            }
            None => break,
        }
    }
    let entry = t.find(&path);
    let stray = argv
        .get(used)
        .and_then(|w| w.to_str())
        .filter(|w| !w.starts_with('-'))
        .map(str::to_owned);
    Walk {
        path,
        used,
        entry,
        stray,
    }
}

impl Walk {
    /// The usage error for a line that names no command.
    fn error(&self, t: &Table) -> villa::Error {
        let visible: BTreeSet<&'static str> = t
            .visible()
            .filter(|c| c.path.len() > self.path.len() && c.path.starts_with(&self.path))
            .map(|c| c.path[self.path.len()])
            .collect();
        let at = self.path.join(" ");
        if let Some(word) = &self.stray
            && !visible.is_empty()
        {
            let full = |w: &str| {
                if at.is_empty() {
                    w.to_owned()
                } else {
                    format!("{at} {w}")
                }
            };
            let hint = nearest(word, visible.iter().copied())
                .map(|n| format!("; did you mean `{}`?", full(n)))
                .unwrap_or_default();
            return usage(format!("`{}`: no such command{hint}", full(word)));
        }
        let list = visible.iter().copied().collect::<Vec<_>>().join(", ");
        if at.is_empty() {
            usage(format!("no command given: one of {list}"))
        } else {
            usage(format!("`{at}` needs a command: one of {list}"))
        }
    }
}

/// Whether CMD takes `--help` and `-h` as the request for help (it does unless it uses the name itself).
fn help_ok(cmd: &Cmd) -> bool {
    cmd.opt("help").is_none() && !cmd.opts.iter().any(|o| o.short == Some('h'))
}

/// What a scan of a command's words found.
enum Scan {
    Help,
    Done(Matches),
}

/// Check a value against its KIND: UTF-8 for text, a whole number, a word of the set.
fn check_value(kind: Kind, value: &OsStr, what: &str) -> villa::Result<()> {
    if kind.needs_utf8() && value.to_str().is_none() {
        return Err(usage(format!("{what}: the value is not UTF-8 text")));
    }
    match kind {
        Kind::Int if value.to_str().and_then(|s| s.parse::<i64>().ok()).is_none() => {
            Err(usage(format!(
                "{what}: `{}` is not a whole number",
                value.to_string_lossy()
            )))
        }
        Kind::Choice(words) if !words.iter().any(|w| value == OsStr::new(w)) => {
            Err(usage(format!(
                "{what}: `{}` is not one of {}",
                value.to_string_lossy(),
                words.join(", ")
            )))
        }
        _ => Ok(()),
    }
}

/// The option NAME (long form) of CMD, or the usage error that names the nearest.
fn find_long<'c>(cmd: &'c Cmd, name: &str) -> villa::Result<&'c Opt> {
    cmd.opt(name).ok_or_else(|| {
        let hint = nearest(name, cmd.opts.iter().map(|o| o.long))
            .map(|n| format!("; did you mean `--{n}`?"))
            .unwrap_or_default();
        usage(format!(
            "`--{name}`: no such option for `{}`{hint}",
            cmd.path.join(" ")
        ))
    })
}

/// Read the words of one command (the words after its path).
fn scan(cmd: &'static Cmd, words: &[OsString], help_allowed: bool) -> villa::Result<Scan> {
    let rest_at = cmd.args.iter().position(|a| a.kind == Kind::Rest);
    let mut opts: Vec<(&'static str, Vec<OsString>)> = Vec::new();
    let mut positional: Vec<OsString> = Vec::new();
    let mut rest: Vec<OsString> = Vec::new();
    let mut only_words = false;
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        if rest_at == Some(positional.len()) {
            rest = words[i..].to_vec();
            break;
        }
        i += 1;
        let text = if only_words { None } else { w.to_str() };
        let Some(text) = text.filter(|t| t.starts_with('-') && t.len() > 1) else {
            positional.push(w.clone());
            continue;
        };
        if text == "--" {
            only_words = true;
            continue;
        }
        if help_allowed && help_ok(cmd) && (text == "--help" || text == "-h") {
            return Ok(Scan::Help);
        }
        let (opt, inline): (&Opt, Option<&str>) = if let Some(long) = text.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            (find_long(cmd, name)?, inline)
        } else {
            let mut chars = text[1..].chars();
            let short = chars.next().unwrap_or('-');
            let tail = chars.as_str();
            let opt = cmd
                .opts
                .iter()
                .find(|o| o.short == Some(short))
                .ok_or_else(|| {
                    usage(format!(
                        "`-{short}`: no such option for `{}`",
                        cmd.path.join(" ")
                    ))
                })?;
            (
                opt,
                (!tail.is_empty()).then(|| tail.strip_prefix('=').unwrap_or(tail)),
            )
        };
        let given = opts.iter().any(|(n, _)| *n == opt.long);
        if given && !opt.repeat {
            return Err(usage(format!("`--{}` is given twice", opt.long)));
        }
        let mut values = Vec::new();
        match opt.value {
            None => {
                if inline.is_some() {
                    return Err(usage(format!("`--{}` takes no value", opt.long)));
                }
            }
            Some(kind) => {
                let value = match inline {
                    Some(v) => OsString::from(v),
                    None => {
                        let next = words
                            .get(i)
                            .ok_or_else(|| usage(format!("`--{}` needs a value", opt.long)))?;
                        i += 1;
                        next.clone()
                    }
                };
                check_value(kind, &value, &format!("`--{}`", opt.long))?;
                values.push(value);
            }
        }
        match opts.iter_mut().find(|(n, _)| *n == opt.long) {
            Some((_, v)) => v.extend(values),
            None => opts.push((opt.long, values)),
        }
    }
    let mut args: Vec<(&'static str, Vec<OsString>)> = Vec::new();
    let mut at = 0;
    for a in cmd.args {
        let values: Vec<OsString> = if a.kind == Kind::Rest {
            rest.clone()
        } else if a.repeat {
            let v = positional[at.min(positional.len())..].to_vec();
            at = positional.len();
            v
        } else if at < positional.len() {
            at += 1;
            vec![positional[at - 1].clone()]
        } else {
            Vec::new()
        };
        if values.is_empty() && a.required {
            return Err(usage(format!(
                "`{}`: the argument {} is missing",
                cmd.path.join(" "),
                a.name
            )));
        }
        if a.kind != Kind::Rest {
            for v in &values {
                check_value(a.kind, v, a.name)?;
            }
        }
        args.push((a.name, values));
    }
    if let Some(extra) = positional.get(at) {
        return Err(usage(format!(
            "`{}`: too many arguments, from `{}`",
            cmd.path.join(" "),
            extra.to_string_lossy()
        )));
    }
    for g in cmd.groups {
        let given: Vec<&str> = g
            .opts
            .iter()
            .copied()
            .filter(|o| opts.iter().any(|(n, _)| n == o))
            .collect();
        if given.len() > 1 {
            return Err(usage(format!(
                "`--{}` and `--{}` cannot be given together",
                given[0], given[1]
            )));
        }
        if g.required && given.is_empty() {
            let list: Vec<String> = g.opts.iter().map(|o| format!("--{o}")).collect();
            return Err(usage(format!(
                "`{}`: give one of {}",
                cmd.path.join(" "),
                list.join(", ")
            )));
        }
    }
    Ok(Scan::Done(Matches {
        cmd,
        opts,
        args,
        rest,
    }))
}

/// Parse ARGV (the words after the program's name) against T.
pub fn parse(t: &Table, argv: impl IntoIterator<Item = OsString>) -> villa::Result<Matches> {
    let argv: Vec<OsString> = argv.into_iter().collect();
    let w = walk(t, &argv);
    let Some((cmd, _)) = w.entry else {
        return Err(w.error(t));
    };
    match scan(cmd, &argv[w.used..], false)? {
        Scan::Done(m) => Ok(m),
        Scan::Help => Err(usage("help is asked through `run`")),
    }
}

/// A line on stderr. A closed stderr leaves nothing else to tell, so the write's failure is dropped.
fn err(line: &str) {
    annall::cli_err(line).unwrap_or_default();
}

/// The text of a usage error, with the line that says where the help is.
fn fail_usage(t: &Table, path: &[&str], e: &villa::Error) -> ExitCode {
    let mut more = vec![t.program()];
    more.extend(path);
    err(&format!("{}: {}", t.program(), e.message()));
    err(&format!("try `{} --help`", more.join(" ")));
    ExitCode::from(2)
}

fn print_help(t: &Table, path: &[&str]) -> ExitCode {
    match crate::help(t, path) {
        Ok(text) => {
            if annall::cli_out(text.trim_end()).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail_usage(t, &[], &e),
    }
}

/// Parse, answer `--help` and `help WORDS`, run the handler. A usage error exits 2.
pub fn run(t: &Table, argv: impl IntoIterator<Item = OsString>) -> ExitCode {
    let argv: Vec<OsString> = argv.into_iter().collect();
    if argv.first().is_some_and(|w| w == "help") && t.find(&["help"]).is_none() {
        let words: Option<Vec<&str>> = argv[1..].iter().map(|w| w.to_str()).collect();
        return match words {
            Some(words) => print_help(t, &words),
            None => fail_usage(t, &[], &usage("help: a word is not UTF-8 text")),
        };
    }
    let w = walk(t, &argv);
    let Some((cmd, handler)) = w.entry else {
        let asks = argv[w.used..]
            .iter()
            .take_while(|a| *a != "--")
            .any(|a| a == "--help" || a == "-h");
        if asks {
            return print_help(t, &w.path);
        }
        return fail_usage(t, &w.path, &w.error(t));
    };
    match scan(cmd, &argv[w.used..], true) {
        Err(e) => fail_usage(t, cmd.path, &e),
        Ok(Scan::Help) => print_help(t, cmd.path),
        Ok(Scan::Done(m)) => match handler {
            Some(h) => match h(&m) {
                Ok(code) => code,
                Err(e) => {
                    err(&format!("{}: {}", t.program(), e.message()));
                    ExitCode::FAILURE
                }
            },
            None => {
                err(&format!(
                    "{}: `{}` has no handler in this program",
                    t.program(),
                    cmd.path.join(" ")
                ));
                ExitCode::FAILURE
            }
        },
    }
}
