//! What an extension's folder makes drgnx do, as the user reads it before a yes (docs/develop/packs.md, "What the
//! card says"). An update asks for more when it has a line that the installed version has not: the kind, the name
//! and the value are all compared, so a server with another command line, a download from another host and a
//! parser from another address are each a new line.

use crate::manifest::{Install, Manifest};
use std::collections::BTreeSet;

/// One line of what an extension reaches.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reach {
    /// `program`, `settings`, `reads`, `download`, `project-code`, `debugger`, `parser`, `helper`, `in-program` or
    /// `files`.
    pub kind: &'static str,
    /// The server, adapter or grammar.
    pub name: String,
    pub value: String,
}

/// One part of an extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// `colours`, `definitions`, `server`, `formatter` or `debugger`.
    pub kind: &'static str,
    pub name: String,
}

/// The longest name, summary, version and value of a stranger's extension, in characters.
pub(crate) const MAX_NAME: usize = 80;
pub(crate) const MAX_SUMMARY: usize = 300;
const MAX_VERSION: usize = 40;
const MAX_VALUE: usize = 2000;
const MAX_LINES: usize = 200;

/// A character that no shown text of a stranger may hold: a control character, or one that turns the direction of
/// the text or hides in it.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

pub(crate) fn plain(what: &str, text: &str, max: usize) -> villa::Result<()> {
    if text.chars().any(hidden) {
        return Err(villa::Error::invalid(format!(
            "{what} holds a character that cannot be shown"
        )));
    }
    if text.chars().count() > max {
        return Err(villa::Error::invalid(format!(
            "{what} is longer than {max} characters"
        )));
    }
    Ok(())
}

/// Why the texts of MANIFEST cannot be shown to the user, for an extension that is not ours.
pub fn shown(manifest: &Manifest) -> villa::Result<()> {
    plain("the name", &manifest.name, MAX_NAME)?;
    plain("the summary", &manifest.summary, MAX_SUMMARY)?;
    plain("the version", &manifest.version, MAX_VERSION)?;
    plain("the license", &manifest.license, MAX_NAME)?;
    let lines = reach(manifest);
    if lines.len() > MAX_LINES {
        return Err(villa::Error::invalid(format!(
            "it reaches more than {MAX_LINES} things"
        )));
    }
    for line in &lines {
        plain("a name", &line.name, MAX_NAME)?;
        plain("a value", &line.value, MAX_VALUE)?;
    }
    for part in parts(manifest) {
        plain("a name", &part.name, MAX_NAME)?;
    }
    for end in manifest
        .files
        .extensions
        .iter()
        .chain(&manifest.files.names)
    {
        plain("a file ending", end, MAX_NAME)?;
    }
    Ok(())
}

/// A command line with each argument in its own place: one with a space or a quote is quoted.
fn command(words: &[String]) -> String {
    let quoted = |w: &String| {
        if w.is_empty() || w.contains([' ', '"', '\'', '\\']) {
            format!("{w:?}")
        } else {
            w.clone()
        }
    };
    words.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// The host of a download's address; an address with no host is shown as it is.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // what stands before an `@` is not the host
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.is_empty() { url } else { host }.to_owned()
}

fn downloads(install: &Install, name: &str, out: &mut BTreeSet<Reach>) {
    let urls = install
        .url
        .iter()
        .chain(install.platforms.iter().map(|p| &p.url));
    let values = urls
        .map(|u| host(u))
        .chain(install.pip.iter().map(|p| format!("pip: {p}")));
    for value in values {
        out.insert(Reach {
            kind: "download",
            name: name.to_owned(),
            value,
        });
    }
    for part in &install.parts {
        downloads(part, name, out);
    }
}

/// Everything that MANIFEST makes drgnx run, read or get.
pub fn reach(manifest: &Manifest) -> Vec<Reach> {
    let mut out = BTreeSet::new();
    let add = |out: &mut BTreeSet<Reach>, kind, name: &str, value: String| {
        out.insert(Reach {
            kind,
            name: name.to_owned(),
            value,
        });
    };
    for server in &manifest.servers {
        add(&mut out, "program", &server.id, command(&server.command));
        for folder in &server.read {
            add(&mut out, "reads", &server.id, folder.clone());
        }
        if let Some(find) = &server.find {
            let at = [&find.path, &find.python_module, &find.tools];
            for at in at.into_iter().flatten() {
                add(&mut out, "program", &server.id, format!("found by {at}"));
            }
        }
        // a server runs what its settings name
        for (table, when) in [
            (&server.settings, ""),
            (&server.settings_with_project_code, "with project code: "),
            (&server.initialize.capabilities, "at start: "),
        ] {
            for (key, value) in table {
                add(
                    &mut out,
                    "settings",
                    &server.id,
                    format!("{when}{key} = {value}"),
                );
            }
        }
        if let Some(words) = &server.project_code {
            add(&mut out, "project-code", &server.id, words.clone());
        }
        if let Some(install) = &server.install {
            downloads(install, &server.id, &mut out);
        }
    }
    if let Some(format) = &manifest.format
        && !format.command.is_empty()
    {
        let name = format.formatter.as_deref().unwrap_or("formatter");
        add(&mut out, "program", name, command(&format.command));
    }
    for adapter in &manifest.adapters {
        if let Some(start) = &adapter.start {
            for words in [&start.stdio, &start.tcp].into_iter().flatten() {
                add(&mut out, "debugger", &adapter.id, command(words));
            }
            if let Some(lsp) = &start.lsp_command {
                add(&mut out, "debugger", &adapter.id, command(&lsp.server));
            }
        }
        if let Some(install) = &adapter.install {
            downloads(install, &adapter.id, &mut out);
        }
        for helper in &adapter.helpers {
            add(&mut out, "helper", &adapter.id, helper.clone());
        }
        // what the debugger has the user's own program evaluate: each with its name, so the yes is to this code
        for (field, expression) in [("thread", &adapter.thread), ("value", &adapter.value)] {
            if let Some(expression) = expression {
                let value = format!("{field}: {expression}");
                add(&mut out, "in-program", &adapter.id, value);
            }
        }
    }
    for grammar in &manifest.grammars {
        if let Some(repo) = &grammar.repo {
            add(&mut out, "parser", &grammar.name, repo.clone());
        }
    }
    if let Some(why) = &manifest.agent_refused {
        add(&mut out, "agent-refused", &manifest.pack, why.clone());
    }
    // what the agent program is, takes and reaches; a new line of them asks again at an update
    if let Some(agent) = &manifest.agent {
        let words = std::iter::once(&agent.program).chain(&agent.args);
        let words: Vec<String> = words.cloned().collect();
        add(&mut out, "agent", &manifest.pack, command(&words));
        for (name, value) in &agent.env {
            add(
                &mut out,
                "environment",
                &manifest.pack,
                format!("{name}={value}"),
            );
        }
        if let Some(install) = &agent.install {
            add(&mut out, "install", &manifest.pack, install.clone());
        }
        for host in &agent.hosts {
            add(&mut out, "host", &manifest.pack, host.clone());
        }
    }
    for end in &manifest.files.extensions {
        add(&mut out, "files", &manifest.pack, format!(".{end}"));
    }
    for name in &manifest.files.names {
        add(&mut out, "files", &manifest.pack, name.clone());
    }
    out.into_iter().collect()
}

/// The lines of NEW that OLD has not.
pub fn added(old: &Manifest, new: &Manifest) -> Vec<Reach> {
    let had: BTreeSet<Reach> = reach(old).into_iter().collect();
    reach(new)
        .into_iter()
        .filter(|line| !had.contains(line))
        .collect()
}

/// The kinds of parts that this drgnx names, in the order of [`parts`].
pub const KINDS: [&str; 6] = [
    "colours",
    "definitions",
    "server",
    "formatter",
    "debugger",
    "agent",
];

/// What MANIFEST gives: the kinds of its parts, each one time, in the order of [`KINDS`].
pub fn kinds(manifest: &Manifest) -> Vec<String> {
    let parts = parts(manifest);
    known(parts.iter().map(|p| p.kind))
}

/// The kinds of KINDS that GIVEN names, in the order of [`KINDS`]: a later list may name one that is not known here.
pub fn known<'a>(given: impl Iterator<Item = &'a str>) -> Vec<String> {
    let given: BTreeSet<&str> = given.collect();
    KINDS
        .iter()
        .filter(|k| given.contains(**k))
        .map(|k| (*k).to_owned())
        .collect()
}

/// The parts of MANIFEST, for its page.
pub fn parts(manifest: &Manifest) -> Vec<Part> {
    let mut out = Vec::new();
    let mut add = |kind, name: &str| {
        out.push(Part {
            kind,
            name: name.to_owned(),
        });
    };
    if !manifest.grammars.is_empty() {
        add("colours", "colours and folding");
    }
    if manifest.hrafn.is_some() {
        add("definitions", "definitions");
    }
    for server in &manifest.servers {
        add("server", &server.id);
    }
    if let Some(name) = manifest
        .format
        .as_ref()
        .and_then(|f| f.formatter.as_deref())
    {
        add("formatter", name);
    }
    for adapter in &manifest.adapters {
        add("debugger", &adapter.name);
    }
    if let Some(agent) = &manifest.agent {
        add("agent", &agent.program);
    }
    out
}

#[cfg(test)]
mod tests;
