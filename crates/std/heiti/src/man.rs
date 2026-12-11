//! Man pages in roff, from the table: `prog.1` for the program and `prog-GROUP.1` for each first word that has
//! subcommands. The text of a command's `doc` is a small markdown subset (headings, paragraphs, bullet lists, inline
//! code, code blocks); nothing else is read.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::help::synopsis;
use crate::{Cmd, Kind, Opt, Table};

/// TEXT as roff: a backslash and a hyphen are escaped, and a line that starts with a dot or a quote is protected.
fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\e"),
            '-' => out.push_str("\\-"),
            _ => out.push(c),
        }
    }
    out
}

/// A line of roff text: escaped, and protected when it starts with a control character.
fn line(text: &str) -> String {
    let e = esc(text);
    if e.starts_with('.') || e.starts_with('\'') {
        format!("\\&{e}\n")
    } else {
        format!("{e}\n")
    }
}

/// A line of text with `code` spans in bold.
fn inline(text: &str) -> String {
    if text.is_empty() {
        return "\\&\n".to_owned();
    }
    let mut out = String::new();
    for (i, part) in text.split('`').enumerate() {
        if i % 2 == 1 {
            out.push_str(&format!("\\fB{}\\fR", esc(part)));
        } else {
            out.push_str(&esc(part));
        }
    }
    if out.starts_with('.') || out.starts_with('\'') {
        out.insert_str(0, "\\&");
    }
    out.push('\n');
    out
}

/// The markdown subset DOC as roff.
fn markdown(doc: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    let mut in_para = false;
    for l in doc.lines() {
        if l.trim_start().starts_with("```") {
            if in_code {
                out.push_str(".fi\n.RE\n");
            } else {
                out.push_str(".PP\n.RS\n.nf\n");
            }
            in_code = !in_code;
            in_para = false;
            continue;
        }
        if in_code {
            out.push_str(&line(l));
            continue;
        }
        let t = l.trim();
        if t.is_empty() {
            in_para = false;
        } else if let Some(h) = t.strip_prefix("# ").or_else(|| t.strip_prefix("## ")) {
            out.push_str(&format!(".SS \"{}\"\n", esc(h)));
            in_para = true;
        } else if let Some(item) = t.strip_prefix("- ") {
            out.push_str(".IP \\(bu 2\n");
            out.push_str(&inline(item));
            in_para = true;
        } else {
            if !in_para {
                out.push_str(".PP\n");
                in_para = true;
            }
            out.push_str(&inline(t));
        }
    }
    if in_code {
        out.push_str(".fi\n.RE\n");
    }
    out
}

/// How an option is named in the OPTIONS list: `--tier`, `-t` and its value.
fn opt_title(o: &Opt) -> String {
    let mut s = format!("\\fB\\-\\-{}\\fR", esc(o.long));
    if let Some(c) = o.short {
        s.push_str(&format!(", \\fB\\-{}\\fR", esc(&c.to_string())));
    }
    if let Some(kind) = o.value {
        s.push_str(&format!(" \\fI{}\\fR", esc(&kind.placeholder())));
    }
    s
}

/// One command: its heading, synopsis, text, arguments, options, exit codes and examples.
fn command_section(program: &str, cmd: &Cmd) -> String {
    let name = cmd.path.join(" ");
    let mut out = format!(".SS \"{}\"\n", esc(&format!("{program} {name}")));
    out.push_str(&format!(".PP\n.B {}\n", esc(&synopsis(program, cmd))));
    if !cmd.summary.is_empty() {
        out.push_str(".PP\n");
        out.push_str(&inline(cmd.summary));
    }
    out.push_str(&markdown(cmd.doc));
    if !cmd.args.is_empty() || !cmd.opts.is_empty() {
        out.push_str(".PP\n\\fBOptions\\fR\n");
        for a in cmd.args {
            let dots = if a.repeat { "..." } else { "" };
            out.push_str(&format!(
                ".TP\n\\fI{}{dots}\\fR\n{}",
                esc(a.name),
                inline(a.doc)
            ));
        }
        for o in cmd.opts {
            let default = match (o.default, o.value) {
                (Some(d), Some(kind)) if kind != Kind::Secret => format!(" (default: {d})"),
                _ => String::new(),
            };
            out.push_str(&format!(
                ".TP\n{}\n{}",
                opt_title(o),
                inline(&format!("{}{default}", o.doc))
            ));
        }
    }
    out.push_str(".PP\n\\fBExit status\\fR\n");
    for e in cmd.exits {
        out.push_str(&format!(".TP\n\\fB{}\\fR\n{}", e.code, inline(e.doc)));
    }
    out.push_str(".TP\n\\fB2\\fR\na usage error\n");
    if !cmd.examples.is_empty() {
        out.push_str(".PP\n\\fBExamples\\fR\n.RS\n.nf\n");
        for e in cmd.examples {
            out.push_str(&line(e));
        }
        out.push_str(".fi\n.RE\n");
    }
    out
}

fn header(page: &str, program: &str) -> String {
    format!(
        ".TH \"{}\" 1 \"\" \"{}\" \"{} manual\"\n",
        esc(&page.to_uppercase()),
        esc(program),
        esc(program)
    )
}

/// The first words that have subcommands, in order.
fn groups(t: &Table) -> BTreeSet<&'static str> {
    t.visible()
        .filter(|c| c.path.len() >= 2)
        .map(|c| c.path[0])
        .collect()
}

fn main_page(t: &Table) -> String {
    let program = t.program();
    let groups = groups(t);
    let mut out = header(program, program);
    out.push_str(&format!(
        ".SH NAME\n{} \\- the {} command line\n",
        esc(program),
        esc(program)
    ));
    out.push_str(&format!(
        ".SH SYNOPSIS\n.B {}\n.I command\n[\\fIarguments\\fR]\n",
        esc(program)
    ));
    out.push_str(".SH DESCRIPTION\n");
    out.push_str(&format!(
        "Every command is a word, or a group word and a command word. Run \\fB{} help\\fR for the list, and \\fB{} COMMAND \\-\\-help\\fR for one command.\n",
        esc(program),
        esc(program)
    ));
    if !groups.is_empty() {
        out.push_str(".SH COMMAND GROUPS\n");
        for g in &groups {
            let words: Vec<&str> = t
                .visible()
                .filter(|c| c.path.len() >= 2 && c.path[0] == *g)
                .map(|c| c.path[1])
                .collect();
            out.push_str(&format!(
                ".TP\n\\fB{}\\fR\n{}",
                esc(&format!("{program}-{g}")),
                inline(&format!(
                    "{g}: {}. See `{program}-{g}(1)`.",
                    words.join(", ")
                ))
            ));
        }
    }
    let singles: Vec<&Cmd> = t.visible().filter(|c| c.path.len() == 1).collect();
    if !singles.is_empty() {
        out.push_str(".SH COMMANDS\n");
        for c in singles {
            out.push_str(&command_section(program, c));
        }
    }
    out.push_str(".SH EXIT STATUS\n.TP\n\\fB0\\fR\nsuccess\n.TP\n\\fB1\\fR\nthe command failed\n.TP\n\\fB2\\fR\na usage error\n");
    if !groups.is_empty() {
        out.push_str(".SH SEE ALSO\n");
        let refs: Vec<String> = groups
            .iter()
            .map(|g| format!("\\fB{}\\fR(1)", esc(&format!("{program}-{g}"))))
            .collect();
        out.push_str(&refs.join(", "));
        out.push('\n');
    }
    out
}

fn group_page(t: &Table, group: &str) -> String {
    let program = t.program();
    let name = format!("{program}-{group}");
    let cmds: Vec<&Cmd> = t
        .visible()
        .filter(|c| c.path.len() >= 2 && c.path[0] == group)
        .collect();
    let mut out = header(&name, program);
    out.push_str(&format!(
        ".SH NAME\n{} \\- the {} commands of {}\n",
        esc(&name),
        esc(group),
        esc(program)
    ));
    out.push_str(".SH SYNOPSIS\n");
    for c in &cmds {
        out.push_str(&format!(".B {}\n.br\n", esc(&synopsis(program, c))));
    }
    out.push_str(".SH DESCRIPTION\n");
    for c in &cmds {
        out.push_str(&format!(
            ".TP\n\\fB{}\\fR\n{}",
            esc(&c.path.join(" ")),
            inline(c.summary)
        ));
    }
    out.push_str(".SH COMMANDS\n");
    for c in &cmds {
        out.push_str(&command_section(program, c));
    }
    out.push_str(&format!(".SH SEE ALSO\n\\fB{}\\fR(1)\n", esc(program)));
    out
}

/// The pages of T: the file name (`ratatoskr.1`, `ratatoskr-jobs.1`) and the roff text.
pub fn pages(t: &Table) -> Vec<(String, String)> {
    let program = t.program();
    let mut out = vec![(format!("{program}.1"), main_page(t))];
    for g in groups(t) {
        out.push((format!("{program}-{g}.1"), group_page(t, g)));
    }
    out
}

/// Write the pages of T into OUT (made if it is missing); the paths written.
pub fn man(b: &saman::Blocking, t: &Table, out: &Path) -> villa::Result<Vec<PathBuf>> {
    eitri::fs::create_dir_all(b, out)?;
    let mut written = Vec::new();
    for (name, text) in pages(t) {
        let path = out.join(name);
        eitri::replace_file(b, &path, text.as_bytes())?;
        written.push(path);
    }
    Ok(written)
}
