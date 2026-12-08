//! `--help` and `help WORDS`, from the table.

use crate::{Arg, Cmd, Group, Kind, Opt, Table};

/// How an option shows in a synopsis: `--tier full|reduced`, `--all`.
fn opt_text(o: &Opt) -> String {
    match o.value {
        Some(kind) => format!("--{} {}", o.long, kind.placeholder()),
        None => format!("--{}", o.long),
    }
}

fn arg_text(a: &Arg) -> String {
    let dots = if a.repeat { "..." } else { "" };
    if a.required {
        format!("{}{dots}", a.name)
    } else {
        format!("[{}{dots}]", a.name)
    }
}

fn group_text(cmd: &Cmd, g: &Group) -> String {
    let members: Vec<String> = g
        .opts
        .iter()
        .filter_map(|name| cmd.opt(name))
        .map(opt_text)
        .collect();
    if g.required {
        format!("({})", members.join(" | "))
    } else {
        format!("[{}]", members.join(" | "))
    }
}

/// The synopsis of CMD: `ratatoskr jobs allow PROJECT [--tier full|reduced]`.
pub fn synopsis(program: &str, cmd: &Cmd) -> String {
    let mut parts: Vec<String> = vec![program.to_owned()];
    parts.extend(cmd.path.iter().map(|w| (*w).to_owned()));
    parts.extend(cmd.args.iter().map(arg_text));
    let grouped = |o: &Opt| cmd.groups.iter().any(|g| g.opts.contains(&o.long));
    parts.extend(
        cmd.opts
            .iter()
            .filter(|o| !grouped(o))
            .map(|o| format!("[{}]", opt_text(o))),
    );
    parts.extend(cmd.groups.iter().map(|g| group_text(cmd, g)));
    parts.join(" ")
}

/// The list of commands (path and summary), aligned.
fn command_list<'a>(cmds: impl Iterator<Item = &'a Cmd>) -> String {
    let rows: Vec<(String, &str)> = cmds.map(|c| (c.path.join(" "), c.summary)).collect();
    let width = rows.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
    rows.iter()
        .map(|(p, s)| format!("  {p:<width$}  {s}\n"))
        .collect()
}

/// What an option or an argument line says: its name, its default, its doc.
fn opt_line(o: &Opt) -> String {
    let short = o.short.map(|c| format!("-{c}, ")).unwrap_or_default();
    let default = match (o.default, o.value) {
        (Some(d), Some(kind)) if kind != Kind::Secret => format!(" [default: {d}]"),
        _ => String::new(),
    };
    format!("  {short}{}\n      {}{default}\n", opt_text(o), o.doc)
}

fn command_help(program: &str, cmd: &Cmd) -> String {
    let mut out = format!("Usage: {}\n\n", synopsis(program, cmd));
    if !cmd.summary.is_empty() {
        out.push_str(cmd.summary);
        out.push_str("\n\n");
    }
    if !cmd.doc.is_empty() {
        out.push_str(cmd.doc);
        out.push_str("\n\n");
    }
    if !cmd.args.is_empty() {
        out.push_str("Arguments:\n");
        for a in cmd.args {
            out.push_str(&format!("  {}\n      {}\n", arg_text(a), a.doc));
        }
        out.push('\n');
    }
    if !cmd.opts.is_empty() {
        out.push_str("Options:\n");
        for o in cmd.opts {
            out.push_str(&opt_line(o));
        }
        out.push('\n');
    }
    if !cmd.exits.is_empty() {
        out.push_str("Exit status:\n");
        for e in cmd.exits {
            out.push_str(&format!("  {}  {}\n", e.code, e.doc));
        }
        out.push_str("  2  a usage error\n\n");
    }
    if !cmd.examples.is_empty() {
        out.push_str("Examples:\n");
        for e in cmd.examples {
            out.push_str(&format!("  {e}\n"));
        }
        out.push('\n');
    }
    out
}

/// The help text for WORDS: a command, a group of commands, or (no words) the whole program.
pub fn help(t: &Table, words: &[&str]) -> villa::Result<String> {
    if let Some((cmd, _)) = t.find(words)
        && !cmd.hidden
    {
        return Ok(command_help(t.program(), cmd));
    }
    let under: Vec<&Cmd> = t.visible().filter(|c| c.path.starts_with(words)).collect();
    if under.is_empty() {
        return Err(villa::Error::invalid(format!(
            "`{}`: no such command",
            words.join(" ")
        )));
    }
    let at = if words.is_empty() {
        t.program().to_owned()
    } else {
        format!("{} {}", t.program(), words.join(" "))
    };
    Ok(format!(
        "Usage: {at} COMMAND [ARGUMENTS]\n\nCommands:\n{}\nRun `{at} COMMAND --help` for a command.\n",
        command_list(under.into_iter())
    ))
}
