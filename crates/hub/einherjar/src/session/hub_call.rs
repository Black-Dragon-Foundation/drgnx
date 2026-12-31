//! A call of a tool of the hub's own MCP server `drgnx`, as an agent's program reports it: a name and an input, with no
//! kind, no file and no change.  One reader ([`shape`]) gives it the standard form of a tool call (kind, title,
//! locations, diff), and the matrix, the card, the grant, the steps and the history read that form.
//!
//! Trust: a name alone proves nothing.  The reader is on only in a session whose program has the hub's lock
//! (`strictMcpConfig`: the only MCP servers it uses are the ones the hub gave it) and to which the hub gave a server
//! `drgnx` ([`own_server`]).  A tool of another server has another prefix, a shell command has the kind `execute`, and
//! neither is read.  A tool that the reader does not know keeps the form that it came in, and is as strict as before.
//!
//! test-pattern: D

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use verk::pair::{EditArgs, PairWrite, ReadArgs, WriteArgs};
use verk::table::{Writes, op_row};

use super::{NotShown, Session, State, lock};
use crate::settings::profiles::Provider;

/// The names under which a program calls a tool of the server `drgnx`: data of that program.
const NAMES: [(Provider, &str); 1] = [(Provider::Claude, "mcp__drgnx__")];

/// The key that marks a call which the reader read; its value is the tool.  Only the reader writes it.
pub(super) const MARK: &str = "_drgnxHub";

/// What a call of the hub's own server does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum HubCall {
    /// It reads and changes nothing (`read_file`, the reading ops).
    Read,
    /// `edit_file` or `write_file`: the write that the door makes.
    Write(PairWrite),
    /// An op that the server itself refuses to a chat (`change`, `tx commit`): its words reach the agent there.
    Server,
}

/// The start of the names of the hub's own tools in a session of PROVIDER to which the hub gave the MCP servers
/// SERVERS; none: no name is trusted there.
pub(super) fn own_server(provider: Option<Provider>, servers: &[String]) -> Option<&'static str> {
    if !servers.iter().any(|s| s == "drgnx") {
        return None;
    }
    NAMES
        .iter()
        .find(|(p, _)| Some(*p) == provider)
        .map(|(_, prefix)| *prefix)
}

/// The words of a step or a card about the file PATH, seen from the project ROOT.
fn about(verb: &str, root: &Path, path: &Path) -> String {
    format!(
        "{verb} {}",
        path.strip_prefix(root).unwrap_or(path).display()
    )
}

/// What a call of TOOL with INPUT does, and its standard form; none: a tool that the reader does not know.
fn read(tool: &str, input: &Value, root: &Path) -> Option<(HubCall, Map<String, Value>)> {
    let mut form = Map::new();
    let mut file = |kind: &str, verb: &str, path: &str| -> PathBuf {
        let full = root.join(path);
        form.insert("kind".into(), json!(kind));
        form.insert("title".into(), json!(about(verb, root, &full)));
        form.insert("locations".into(), json!([{ "path": full }]));
        full
    };
    let call = match tool {
        "read_file" => {
            let args: ReadArgs = serde_json::from_value(input.clone()).ok()?;
            file("read", "Read", &args.path);
            HubCall::Read
        }
        "edit_file" => {
            let args: EditArgs = serde_json::from_value(input.clone()).ok()?;
            let full = file("edit", "Edit", &args.path);
            form.insert(
                "content".into(),
                json!([{"type": "diff", "path": full, "oldText": args.old, "newText": args.new}]),
            );
            HubCall::Write(PairWrite::Edit {
                path: args.path,
                old: args.old,
                new: args.new,
            })
        }
        "write_file" => {
            let args: WriteArgs = serde_json::from_value(input.clone()).ok()?;
            let full = file("edit", "Write", &args.path);
            form.insert(
                "content".into(),
                json!([{"type": "diff", "path": full, "newText": args.content}]),
            );
            HubCall::Write(PairWrite::Whole {
                path: args.path,
                content: args.content,
            })
        }
        _ => {
            let row = op_row(tool, input.get("op")?.as_str()?)?;
            match row.writes {
                Writes::None => {
                    let (kind, title) = if tool == "code" {
                        ("search", "Search the code")
                    } else {
                        ("read", "Read drgnx's records")
                    };
                    form.insert("kind".into(), json!(kind));
                    form.insert("title".into(), json!(title));
                    HubCall::Read
                }
                // the two tools that change files: the server has words for a chat
                Writes::BoundNotChat if matches!(tool, "change" | "tx") => {
                    form.insert("title".into(), json!("Change files through drgnx"));
                    HubCall::Server
                }
                // a tool that changes records stays as strict as a tool that nobody knows
                _ => return None,
            }
        }
    };
    Some((call, form))
}

/// Read the tool call CALL (a permission request's, or the entry that its updates make) of a session whose own tools
/// start with PREFIX in the project ROOT: CALL gets the standard form.  KNOWN is the tool's name as the call's earlier
/// reports gave it.
pub(super) fn shape(
    call: &mut Map<String, Value>,
    prefix: &str,
    known: Option<&str>,
    root: &Path,
) -> Option<HubCall> {
    let marked = call.get(MARK).and_then(Value::as_str).map(str::to_owned);
    let tool = match marked {
        Some(tool) => tool,
        None => {
            // a kind of the program's own: not a call of an MCP tool
            let kind = call.get("kind").and_then(Value::as_str);
            if !matches!(kind, None | Some("other")) {
                return None;
            }
            let name = call
                .get("_meta")
                .and_then(|m| m.pointer("/claudeCode/toolName"))
                .and_then(Value::as_str)
                .or(known)
                .or_else(|| call.get("title").and_then(Value::as_str))?;
            name.strip_prefix(prefix)?.to_owned()
        }
    };
    let (does, mut form) = read(&tool, call.get("rawInput")?, root)?;
    // a change that failed keeps what the tool said
    if call.get("status").and_then(Value::as_str) == Some("failed") {
        form.remove("content");
    }
    call.append(&mut form);
    call.insert(MARK.into(), json!(tool));
    Some(does)
}

/// Whether the folded call ENTRY keeps its content when a report brings more: it shows a change, and the report's text
/// only says that the change was made.
pub(super) fn keeps_change(entry: &Map<String, Value>, report: &Value) -> bool {
    matches!(
        entry.get(MARK).and_then(Value::as_str),
        Some("edit_file" | "write_file")
    ) && report.get("status").and_then(Value::as_str) != Some("failed")
}

/// The most lines of a change that a card shows.
const CHANGE_LINES: usize = 200;

/// The lines of a card about the change in CONTENT (a tool call's): what goes starts with `−`, what comes with `+`,
/// with two lines that stay on each side.
pub(super) fn change_lines(content: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (_, old, new) in crate::work::edit_lines::diffs(content) {
        let old: Vec<&str> = old.as_deref().unwrap_or_default().lines().collect();
        let new: Vec<&str> = new.lines().collect();
        let most = old.len().min(new.len());
        let head = (0..most).take_while(|i| old[*i] == new[*i]).count();
        let tail = (0..most - head)
            .take_while(|i| old[old.len() - 1 - i] == new[new.len() - 1 - i])
            .count();
        let same = |l: &&str| format!("  {l}");
        out.extend(old[head.saturating_sub(2)..head].iter().map(same));
        out.extend(
            old[head..old.len() - tail]
                .iter()
                .map(|l| format!("\u{2212} {l}")),
        );
        out.extend(new[head..new.len() - tail].iter().map(|l| format!("+ {l}")));
        let after = new.len() - tail;
        out.extend(new[after..(after + 2).min(new.len())].iter().map(same));
    }
    let over = out.len().saturating_sub(CHANGE_LINES);
    if over > 0 {
        out.truncate(CHANGE_LINES);
        out.push(format!(
            "{over} more lines of the change are not shown here."
        ));
    }
    out
}

/// The most values that a card does not show which it opens, and the most characters of one of them.
const UNSHOWN_VALUES: usize = 64;
const UNSHOWN_CHARS: usize = 2000;

/// The values of the input RAW of a request that its card does not show, each as `name: value` with what looks like a
/// secret masked. The card shows the title TITLE, the files PATHS and the lines CHANGE ([`change_lines`]): a text
/// that stands there is shown. Every other value counts, also a number or a `false`, because one yes answers it too.
/// A value that takes a protection away ([`takes_protection`]) is apart: the card never leaves it behind a click.
pub(super) fn unshown(
    raw: Option<&Value>,
    title: &str,
    paths: &[String],
    change: &[String],
) -> NotShown {
    let side = |mark: &str| {
        let of = |l: &String| {
            let kept = l.strip_prefix(mark).or_else(|| l.strip_prefix("  "));
            kept.map(str::to_owned)
        };
        change.iter().filter_map(of).collect::<Vec<_>>().join("\n")
    };
    let (old, new) = (side("\u{2212} "), side("+ "));
    let on_card = |v: &Value| match v {
        Value::Null => true,
        Value::String(s) => {
            let s = s.trim_matches('\n');
            let blocks = [title, old.as_str(), new.as_str()].into_iter();
            let mut blocks = blocks.chain(paths.iter().map(String::as_str));
            s.is_empty() || blocks.any(|b| b.contains(s))
        }
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    };
    let values: Vec<(&str, &Value)> = match raw {
        Some(Value::Object(o)) => o.iter().map(|(k, v)| (k.as_str(), v)).collect(),
        Some(other) => vec![("input", other)],
        None => Vec::new(),
    };
    let line = |(name, v): (&str, &Value)| {
        let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        // masked before it is cut: a cut secret is one that the mask does not know
        let line = crate::agents_list::redact(&format!("{name}: {text}"));
        // a mask that took the name too: the value keeps its name
        let line = if line.starts_with(&format!("{name}: ")) {
            line
        } else {
            format!("{name}: [redacted]")
        };
        match line.char_indices().nth(UNSHOWN_CHARS) {
            Some((at, _)) => {
                let more = line[at..].chars().count();
                format!("{} ({more} more characters)", &line[..at])
            }
            None => line,
        }
    };
    let input = raw.and_then(Value::as_object);
    let (apart, rest): (Vec<_>, Vec<_>) = values
        .into_iter()
        .partition(|(name, _)| input.is_some_and(|i| takes_protection(i, name)));
    let outside_sandbox = (!apart.is_empty()).then(|| {
        // the flag says no more than the card's own line
        let said = apart.into_iter().filter(|(name, _)| *name != SANDBOX_FLAG);
        said.map(line).collect()
    });
    let mut out: Vec<String> = rest
        .into_iter()
        .filter(|(_, v)| !on_card(v))
        .map(line)
        .collect();
    let over = out.len().saturating_sub(UNSHOWN_VALUES);
    if over > 0 {
        out.truncate(UNSHOWN_VALUES);
        out.push(format!("{over} more values are not shown here."));
    }
    NotShown {
        values: out,
        outside_sandbox,
    }
}

/// Claude's flag of a command that runs out of its own sandbox.
const SANDBOX_FLAG: &str = "dangerouslyDisableSandbox";

/// Whether the value NAME of the input INPUT takes a protection of the agent's program away: Claude's flag
/// ([`SANDBOX_FLAG`]), and the extra rights that Codex asks for (with a command, or in a request of their own, whose
/// input has only them, the folder and the environment).
fn takes_protection(input: &Map<String, Value>, name: &str) -> bool {
    let Some(value) = input.get(name) else {
        return false;
    };
    let some = match value {
        Value::Null => false,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    };
    match name {
        SANDBOX_FLAG => value == &Value::Bool(true) || value == "true",
        "additionalPermissions" => some,
        "permissions" => {
            let own = ["permissions", "cwd", "environmentId"];
            some && input.keys().all(|k| own.contains(&k.as_str()))
        }
        _ => false,
    }
}

impl Session {
    /// The tool call TOOL of a permission request, in the standard form when it calls a tool of the hub's own server.
    pub(super) fn read_hub_call(&self, tool: &mut Value) -> Option<HubCall> {
        let call = tool.as_object_mut()?;
        call.remove(MARK);
        let st = lock(&self.state);
        let (prefix, root) = st.own.as_ref()?;
        let id = call
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let folded = st.tools.get(id).and_then(|i| st.entries.get(*i));
        let known = st
            .tool_meta
            .get(id)
            .and_then(|m| m.name.clone())
            .or_else(|| {
                let tool = folded?.rest.get(MARK)?.as_str()?;
                Some(format!("{prefix}{tool}"))
            });
        shape(call, prefix, known.as_deref(), root)
    }
}

impl State {
    /// The folded call ID at entry IDX, in the standard form when it calls a tool of the hub's own server; the step
    /// that is open for it takes the kind.
    pub(super) fn read_own_call(&mut self, id: &str, idx: usize) {
        let Some((prefix, root)) = &self.own else {
            return;
        };
        let known = self.tool_meta.get(id).and_then(|m| m.name.clone());
        let Some(entry) = self.entries.get_mut(idx) else {
            return;
        };
        if shape(&mut entry.rest, prefix, known.as_deref(), root).is_none() {
            return;
        }
        let said = |k: &str| entry.rest.get(k).and_then(Value::as_str).map(str::to_owned);
        let (title, kind) = (said("title"), said("kind"));
        for step in [self.cur.as_mut(), self.stash.as_mut()]
            .into_iter()
            .flatten()
        {
            if step.tool_id.as_deref() == Some(id) {
                step.tool.clone_from(&title);
                step.tool_kind.clone_from(&kind);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    const PREFIX: &str = "mcp__drgnx__";

    #[test]
    fn a_card_counts_the_values_that_it_does_not_show() {
        let raw = json!({"command": "cargo test", "description": "Run the tests", "timeout": 600_000,
            "run_in_background": false, "env": {}, "note": "", "cwd": null});
        let got = unshown(Some(&raw), "`cargo test`", &[], &[]).values;
        assert_eq!(
            got,
            [
                "description: Run the tests",
                "timeout: 600000",
                "run_in_background: false"
            ]
        );
        // what the change and the file say is shown
        let change = change_lines(Some(&json!([{"type": "diff", "path": "/p/a",
            "oldText": "one\ntwo\n", "newText": "one\nthree\n"}])));
        let raw = json!({"file_path": "/p/a", "old_string": "two", "new_string": "three\n"});
        let paths = ["/p/a".to_owned()];
        let values = |raw: Option<&Value>, title: &str, change: &[String]| {
            unshown(raw, title, &paths, change).values
        };
        assert_eq!(values(Some(&raw), "Edit a", &change), [""; 0]);
        // a text that only the other side of the change holds is not shown as this one
        let raw = json!({"new_string": "three\nfour"});
        assert_eq!(
            values(Some(&raw), "Edit a", &change),
            ["new_string: three\nfour"]
        );
        assert_eq!(
            values(Some(&json!("rm x")), "Edit files", &[]),
            ["input: rm x"]
        );
        assert_eq!(values(None, "t", &[]), [""; 0]);
    }

    #[test]
    fn a_value_that_takes_a_protection_away_is_apart() {
        let of = |raw: Value| unshown(Some(&raw), "make", &[], &[]);
        let got = of(json!({"command": "make", "dangerouslyDisableSandbox": true}));
        assert_eq!(got.outside_sandbox, Some(Vec::new()));
        assert_eq!(got.values, [""; 0]);
        let got = of(json!({"command": "make", "dangerouslyDisableSandbox": false}));
        assert_eq!(got.outside_sandbox, None);
        assert_eq!(got.values, ["dangerouslyDisableSandbox: false"]);
        let got = of(json!({"command": "make", "cwd": "/p",
            "additionalPermissions": {"network": true}}));
        let network = vec![r#"additionalPermissions: {"network":true}"#.to_owned()];
        assert_eq!(got.outside_sandbox, Some(network));
        assert_eq!(got.values, ["cwd: /p"]);
        let got = of(json!({"permissions": {"network": true}, "cwd": "/p"}));
        let network = vec![r#"permissions: {"network":true}"#.to_owned()];
        assert_eq!(got.outside_sandbox, Some(network));
        // another tool's own argument of that name
        let got = of(json!({"permissions": {"network": true}, "user": "u"}));
        assert_eq!(got.outside_sandbox, None);
        assert_eq!(got.values.len(), 2);
    }

    #[test]
    fn a_value_that_the_card_opens_is_masked_and_cut() {
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let raw = json!({"token": secret, "long": "x".repeat(UNSHOWN_CHARS + 10)});
        let got = unshown(Some(&raw), "t", &[], &[]).values.join("\n");
        assert!(!got.contains(&secret), "{got}");
        assert!(got.contains(" more characters)"), "{got}");
        // a masked value keeps its name
        assert!(got.lines().any(|l| l.starts_with("token: ")), "{got}");
        let many: Map<String, Value> = (0..UNSHOWN_VALUES + 3)
            .map(|n| (format!("k{n:03}"), json!(n)))
            .collect();
        let got = unshown(Some(&Value::Object(many)), "t", &[], &[]).values;
        assert_eq!(got.len(), UNSHOWN_VALUES + 1);
        assert_eq!(got[UNSHOWN_VALUES], "3 more values are not shown here.");
    }

    /// The request as Claude's adapter sends it: a title and an input, no kind.
    #[test]
    fn an_edit_of_the_hub_gets_the_standard_form() {
        let mut c = call(json!({"toolCallId": "t", "title": "mcp__drgnx__edit_file",
            "rawInput": {"path": "/p/src/lib.rs", "old": "a", "new": "b"}}));
        let got = shape(&mut c, PREFIX, None, Path::new("/p"));
        assert!(matches!(got, Some(HubCall::Write(PairWrite::Edit { .. }))));
        assert_eq!(c["kind"], "edit");
        assert_eq!(c["title"], "Edit src/lib.rs");
        assert_eq!(c["locations"], json!([{"path": "/p/src/lib.rs"}]));
        assert_eq!(c["content"][0]["newText"], "b");
        // read again, from the mark
        assert!(shape(&mut c, PREFIX, None, Path::new("/p")).is_some());
    }

    #[test]
    fn only_the_hubs_own_known_tools_are_read() {
        for other in [
            json!({"title": "mcp__other__edit_file", "rawInput": {"path": "/p/a", "old": "a", "new": "b"}}),
            json!({"title": "mcp__drgnx__edit_file", "kind": "execute",
                "rawInput": {"command": "mcp__drgnx__edit_file"}}),
            json!({"title": "mcp__drgnx__edit_file", "_meta": {"claudeCode": {"toolName": "Bash"}},
                "rawInput": {"path": "/p/a", "old": "a", "new": "b"}}),
            json!({"title": "mcp__drgnx__edit_file", "rawInput": {"path": "/p/a", "old": "a", "new": "b", "x": 1}}),
            json!({"title": "mcp__drgnx__new_tool", "rawInput": {"path": "/p/a"}}),
            json!({"title": "mcp__drgnx__memory", "rawInput": {"op": "write"}}),
            json!({"title": "read_file", "rawInput": {"path": "/p/a"}}),
        ] {
            let mut c = call(other.clone());
            assert_eq!(
                shape(&mut c, PREFIX, None, Path::new("/p")),
                None,
                "{other}"
            );
            assert_eq!(Value::Object(c), other);
        }
        let servers = ["drgnx".to_owned()];
        assert_eq!(own_server(Some(Provider::Claude), &servers), Some(PREFIX));
        assert_eq!(own_server(Some(Provider::Claude), &[]), None);
        assert_eq!(own_server(Some(Provider::Codex), &servers), None);
        assert_eq!(own_server(None, &servers), None);
    }

    #[test]
    fn reading_ops_read_and_the_server_keeps_its_own_refusals() {
        let of = |title: &str, op: &str| {
            let mut c = call(json!({"title": title, "rawInput": {"op": op, "args": {}}}));
            shape(&mut c, PREFIX, None, Path::new("/p"))
        };
        assert_eq!(of("mcp__drgnx__code", "search"), Some(HubCall::Read));
        assert_eq!(of("mcp__drgnx__change", "rename"), Some(HubCall::Server));
    }
}
