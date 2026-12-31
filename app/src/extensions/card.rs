//! What the hub says of one extension before a yes and on its page (`extensions/inspect`, `extensions/page`): the
//! card with what it has and can reach, and the versions. The hub writes these; here they are read and made into the
//! lines of the page.

use serde_json::Value;

use super::rows::{ExtensionLine, gives};

/// One thing that an extension can reach: what kind, which one, and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reach {
    pub kind: String,
    pub name: String,
    pub value: String,
}

/// An extension as a yes is asked for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) summary: String,
    pub(crate) version: String,
    pub(crate) license: String,
    pub(crate) address: String,
    pub(crate) commit: String,
    /// The yes is for these files.
    pub(crate) hash: String,
    pub(crate) ours: bool,
    /// The version here, when this is a newer one.
    pub(crate) installed: Option<String>,
    /// Each part: its kind and its name.
    pub(crate) parts: Vec<(String, String)>,
    pub(crate) reach: Vec<Reach>,
    /// What `reach` has that the installed version has not.
    pub(crate) added: Vec<Reach>,
    /// The endings of files that it opens: `extensions/add` is asked for these.
    pub(crate) endings: Vec<String>,
    /// Endings that stay with an extension of the signed list.
    pub(crate) taken: Vec<String>,
    /// Why it cannot be installed.
    pub(crate) refused: Option<String>,
}

/// One version of an extension.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Version {
    pub version: String,
    pub in_use: bool,
    /// Its files are on this computer.
    pub kept: bool,
}

/// `extensions/page`: the installed one's card and the versions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageOf {
    pub(crate) card: Option<Card>,
    pub(crate) versions: Vec<Version>,
    /// The reason that the hub gives on the page: a query that does not compile.
    pub(crate) reason: String,
    /// Its agent program has a folder with something in it: a removal asks first.
    pub(crate) keeps: bool,
    /// What the grammar of one that is not ours does now: the word of its state and a sentence.
    pub(crate) parser: Option<(&'static str, String)>,
}

/// The one state of the parser of an extension that is not of our list, as ROW of the shelf says it. None for one
/// of ours, and for one with no parser. The value under Parts follows it: never `on` for a part that does not run.
fn parser_state(row: &Value) -> Option<(&'static str, String)> {
    if flag(row, "ours") {
        return None;
    }
    let (note, state) = (text(row, "note"), text(row, "state"));
    if text(row, "step") == "build" {
        let words = "Its parser is being built: this can take some minutes.";
        return Some(("building", words.to_owned()));
    }
    let not_built = "Its parser is not built yet.";
    if state == "failed" {
        // a failure has its reason in the red line of the page
        return Some(("failed", String::new()));
    }
    // words of this computer: nothing here builds or runs it
    let cannot = ["C compiler", "closed process for it", "does not start"];
    if cannot.iter().any(|words| note.contains(words)) {
        return Some(("off", note));
    }
    if state == "working" || state == "unbuilt" {
        return Some(("not built", not_built.to_owned()));
    }
    (!note.is_empty()).then_some(("on", note))
}

fn text(of: &Value, key: &str) -> String {
    of.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn flag(of: &Value, key: &str) -> bool {
    of.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn many<'a>(of: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    of.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn reach(of: &Value, key: &str) -> Vec<Reach> {
    many(of, key)
        .map(|r| Reach {
            kind: text(r, "kind"),
            name: text(r, "name"),
            value: text(r, "value"),
        })
        .collect()
}

/// The card in OF. None when it names nothing that a yes could be for.
pub(super) fn card(of: &Value) -> Option<Card> {
    let card = Card {
        id: text(of, "id"),
        name: text(of, "name"),
        summary: text(of, "summary"),
        version: text(of, "version"),
        license: text(of, "license"),
        address: text(of, "address"),
        commit: text(of, "commit"),
        hash: text(of, "hash"),
        ours: flag(of, "ours"),
        installed: of
            .get("installed")
            .and_then(Value::as_str)
            .map(str::to_owned),
        parts: many(of, "parts")
            .map(|p| (text(p, "kind"), text(p, "name")))
            .collect(),
        reach: reach(of, "reach"),
        added: reach(of, "added"),
        endings: many(of, "endings")
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        taken: many(of, "taken")
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        refused: of.get("refused").and_then(Value::as_str).map(str::to_owned),
    };
    (!card.id.is_empty() && !card.hash.is_empty()).then_some(card)
}

pub(super) fn page(of: &Value) -> PageOf {
    PageOf {
        card: of.get("card").and_then(card),
        versions: many(of, "versions")
            .map(|v| Version {
                version: text(v, "version"),
                in_use: flag(v, "in_use"),
                kept: flag(v, "kept"),
            })
            .collect(),
        // a red line is for a fault: a parser that is not built says so under Parts
        reason: of
            .get("row")
            .filter(|row| text(row, "state") != "unbuilt")
            .map_or_else(String::new, |row| text(row, "reason")),
        keeps: flag(of, "keeps"),
        parser: of.get("row").and_then(parser_state),
    }
}

fn reach_words(kind: &str, name: &str) -> String {
    let what = match kind {
        "program" => "Runs the program",
        "reads" => "Reads",
        "download" => "Downloads",
        "project-code" => "Code of the project",
        "debugger" => "Debugger",
        "parser" => "Parser",
        "helper" => "Helper",
        "in-program" => "Runs in your program while you debug, for",
        // what an agent program takes needs no name of it: the card is that program's
        "agent" => return "Runs".to_owned(),
        "environment" => return "Sets".to_owned(),
        "install" => return "To install it".to_owned(),
        "host" => return "Can reach".to_owned(),
        "agent-refused" => return "Not used".to_owned(),
        _ => kind,
    };
    format!("{what} {name}").trim_end().to_owned()
}

/// A line for each thing of REACH, with `new` for what ADDED has; each host and each setting of the environment has
/// its own line, and only the first of them has the label. A line of the page holds no line break.
fn reach_lines(reach: &[Reach], added: &[Reach]) -> Vec<ExtensionLine> {
    let mut out: Vec<ExtensionLine> = Vec::new();
    let mut last = "";
    for r in reach {
        let state = if added.contains(r) { "new" } else { "" };
        let words = match r.kind.as_str() {
            "agent-refused" => format!("Its agent program: {}", r.value),
            _ => r.value.clone(),
        };
        let name = if matches!(r.kind.as_str(), "host" | "environment") && last == r.kind {
            String::new()
        } else {
            reach_words(&r.kind, &r.name)
        };
        out.push(line(&name, &words, state));
        if r.kind == "install" {
            out.push(line("", "drgnx does not run this.", ""));
        }
        last = &r.kind;
    }
    out
}

fn line(name: &str, words: &str, state: &str) -> ExtensionLine {
    ExtensionLine {
        kind: "line".to_owned(),
        name: name.to_owned(),
        words: words.to_owned(),
        state: state.to_owned(),
    }
}

fn head(name: &str) -> ExtensionLine {
    ExtensionLine {
        kind: "head".to_owned(),
        name: name.to_owned(),
        ..ExtensionLine::default()
    }
}

/// What a grammar of KINDS gives. A text that a closed process colours has no folds: the editor has no tree of it.
fn grammar_words(kinds: &[String], ours: bool) -> String {
    if ours {
        return gives(kinds);
    }
    let colours = kinds.iter().any(|k| k == "colours");
    let definitions = kinds.iter().any(|k| k == "definitions");
    match (colours, definitions) {
        (true, true) => "Colours and the search for definitions.".to_owned(),
        (true, false) => "Colours.".to_owned(),
        _ => gives(kinds),
    }
}

/// A line for each part that gives something, with STATE; the colours and the definitions are one grammar. PARSER is
/// the state of the parser of one that is not ours.
fn part_lines(
    parts: &[(String, String)],
    state: &str,
    ours: bool,
    parser: Option<&(&'static str, String)>,
) -> Vec<ExtensionLine> {
    let mut out = Vec::new();
    let grammar: Vec<String> = parts
        .iter()
        .filter(|(kind, _)| kind == "colours" || kind == "definitions")
        .map(|(kind, _)| kind.clone())
        .collect();
    if !grammar.is_empty() {
        let mut words = grammar_words(&grammar, ours);
        let mut said = state;
        // turned off in this project stands before what the parser does
        if let Some((now, sentence)) = parser.filter(|_| state == "on") {
            said = now;
            match *now {
                "on" | "off" => words.clone_from(sentence),
                _ if !sentence.is_empty() => words = format!("{words} {sentence}"),
                _ => {}
            }
        }
        out.push(line("Grammar", &words, said));
    }
    for (kind, name) in parts {
        let title = match kind.as_str() {
            "formatter" => "Formatter",
            "debugger" => "Debugger",
            _ => continue,
        };
        let words = gives(std::slice::from_ref(kind));
        out.push(line(&format!("{title}: {name}"), &words, state));
    }
    out
}

/// The boxes of a card: its parts, what it can reach with what is new marked, and the endings that it does not get.
pub(super) fn card_lines(c: &Card) -> Vec<ExtensionLine> {
    let mut out = Vec::new();
    let parts = part_lines(&c.parts, "", c.ours, None);
    if !parts.is_empty() {
        out.push(head("Parts"));
        out.extend(parts);
    }
    // one that cannot be added asks for nothing: the reason stands above
    if c.refused.is_some() {
        return out;
    }
    out.push(head("What it asks for"));
    if c.reach.is_empty() {
        out.push(line("Nothing", "It runs no program and reads nothing.", ""));
    }
    out.extend(reach_lines(&c.reach, &c.added));
    if c.reach.iter().any(|r| r.kind == "agent") {
        let hosts: Vec<&str> = c
            .reach
            .iter()
            .filter(|r| r.kind == "host")
            .map(|r| r.value.as_str())
            .collect();
        let to = if hosts.is_empty() {
            "It can reach no host, so it cannot send them.".to_owned()
        } else {
            format!("It can send them to: {}.", hosts.join(", "))
        };
        out.push(line(
            "What it sees",
            &format!("This program sees what you write to it and the files of the project that a chat may read. {to}"),
            "",
        ));
    }
    if !c.taken.is_empty() {
        out.push(head("It does not get"));
        out.push(line(
            "Endings",
            &format!("{} stay with the signed list.", c.taken.join(", ")),
            "",
        ));
    }
    out
}

/// The boxes of the page of an installed one, whose parts are ON unless it is turned off in this project.
pub(super) fn page_lines(of: &PageOf, on: bool) -> Vec<ExtensionLine> {
    let mut out = Vec::new();
    if let Some(c) = &of.card {
        let state = if on { "on" } else { "off" };
        let parts = part_lines(&c.parts, state, c.ours, of.parser.as_ref());
        if !parts.is_empty() {
            out.push(head("Parts"));
            out.extend(parts);
        }
        if !c.reach.is_empty() {
            out.push(head("What it can reach"));
            out.extend(reach_lines(&c.reach, &[]));
            if c.reach.iter().any(|r| r.kind == "agent") {
                out.push(line(
                    "Its folder",
                    "Remove also deletes the agent program's own folder, with what it kept there.",
                    "",
                ));
            }
        }
    }
    if !of.versions.is_empty() {
        out.push(head("Versions"));
        out.extend(of.versions.iter().map(|v| {
            let words = if v.in_use {
                "In use."
            } else if v.kept {
                "Kept on this machine."
            } else {
                "In the list."
            };
            let mut l = line(&v.version, words, "");
            if v.kept && !v.in_use {
                l.kind = "kept".to_owned();
            }
            l
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Catches: a yes asked with no mark on what a newer version adds, or a card with no hash that could be said yes
    /// to.
    #[test]
    fn what_a_newer_version_adds_is_marked() {
        let said = json!({
            "id": "go", "name": "Go", "hash": "abc", "installed": "1.0",
            "reach": [
                {"kind": "program", "name": "gopls", "value": "gopls serve"},
                {"kind": "download", "name": "gopls", "value": "example.org"}
            ],
            "added": [{"kind": "download", "name": "gopls", "value": "example.org"}],
        });
        let got = card(&said).map(|c| card_lines(&c)).unwrap_or_default();
        let states: Vec<&str> = got.iter().map(|l| l.state.as_str()).collect();
        assert_eq!(states, ["", "", "new"]);
        assert_eq!(card(&json!({"id": "go"})), None);
    }
}
