//! What a caller is served has one owner (`norn::tools::surface`). Outside it, no file names a body in tool position and no
//! test counts the tools of a list:
//!
//! - a conformance row's `tools/call` names a tool the agent sees (`work`, `memory`, `code`, a hub-only tool), never the
//!   body of an op (`task_read`): exact, since the table says which names are bodies;
//! - a Rust assert over the length of a tools list holds no literal number: a heuristic (a line that asserts, reads
//!   `tools` and `.len()`, and compares with a digit), because a type-free scan cannot tell a hub list from another list.
//!   `mimir`'s own tests are out of its reach: they count the fixture tools of the server library, not what the hub serves.
//!
//! - a doc of `docs/develop`, `docs/guide` or the README names a retired tool only as an op or a body (`work op=plan_write`,
//!   the body `plan_write`): `norn::tools::table::retired_names` is the list.
//!
//! test-pattern: pure (A). Files in, a list of problems out.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// The files under DIR with the extension EXT, in path order.
fn files(b: &saman::Blocking, dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            files(b, &p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
    out.sort();
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn no_conformance_row_calls_a_body_by_its_name() {
    saman::entry(|b| {
        let mut rows = Vec::new();
        files(b, &root().join("test/conformance"), "jsonl", &mut rows);
        assert!(rows.len() > 100, "{} rows", rows.len());
        let mut hits = Vec::new();
        for path in rows {
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            for (n, line) in text.lines().enumerate() {
                let Ok(step) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let call = step
                    .pointer("/json/params")
                    .filter(|_| step.pointer("/json/method") == Some(&Value::from("tools/call")));
                let Some(name) = call.and_then(|p| p.get("name")).and_then(Value::as_str) else {
                    continue;
                };
                if let Some(row) = norn::tools::table::row_of(name)
                    && row.name != row.tool
                {
                    hits.push(format!(
                        "{}:{}: `{name}` is the body of `{}`",
                        path.display(),
                        n + 1,
                        row.served_as()
                    ));
                }
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
    })
    .unwrap();
}

/// Whether TEXT holds a script call in the old `call:TOOL!OP` form (`call:` or `callbg:`, a tool word, then `!`).
fn has_bang_call(text: &str) -> bool {
    text.match_indices("call").any(|(at, _)| {
        let rest = &text[at + "call".len()..];
        let rest = rest.strip_prefix("bg").unwrap_or(rest);
        rest.strip_prefix(':').is_some_and(|r| {
            let end = r
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(r.len());
            end > 0 && r[end..].starts_with('!')
        })
    })
}

#[test]
fn a_script_calls_a_tool_in_the_text_an_agent_sees() {
    assert!(has_bang_call("call:work!decide {}"));
    assert!(has_bang_call("a\\ncallbg:debug!read {}"));
    assert!(!has_bang_call("call:work op=decide args={}"));
    assert!(!has_bang_call("call: ok!"));
}

#[test]
fn no_row_or_fixture_calls_a_tool_as_tool_bang_op() {
    saman::entry(|b| {
        let mut data = Vec::new();
        for (dir, ext) in [
            ("test/conformance", "jsonl"),
            ("test/fixtures", "jsonl"),
            ("test/fixtures", "json"),
        ] {
            files(b, &root().join(dir), ext, &mut data);
        }
        assert!(data.len() > 100, "{} files", data.len());
        let hits: Vec<String> = data
            .iter()
            .filter(|p| has_bang_call(&eitri::fs::read_to_string(b, p).unwrap()))
            .map(|p| p.display().to_string())
            .collect();
        assert!(hits.is_empty(), "{hits:#?}");
    })
    .unwrap();
}

/// The retired tool names that TEXT writes as the name of a tool: a mention is fine after `op=` (an op that has its body's
/// name), after `op ` (`the op `task_write``), after `body ` (`the body `task_write``) and after `::` (a Rust path) and
/// after `mcp:` (the label of a write's `tx` row, which names the body).
fn retired_in(text: &str, retired: &std::collections::BTreeSet<String>) -> Vec<String> {
    let mut hits = Vec::new();
    let mut at = 0;
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        let start = text[at..].find(word).map_or(at, |i| at + i);
        at = start + word.len();
        // Claude's spelling of a tool of the drgnx server is a tool position, whatever comes before it
        if !retired.contains(word.strip_prefix("mcp__drgnx__").unwrap_or(word)) {
            continue;
        }
        let before = text[..start].trim_end_matches('`');
        if ["op=", "::", "mcp:"]
            .iter()
            .any(|p| text[..start].ends_with(p))
            || ["op", "body", "bodies"]
                .iter()
                .any(|p| before.ends_with(&format!(" {p} ")) || before.ends_with(&format!(" {p}")))
        {
            continue;
        }
        let line = text[..start].matches('\n').count() + 1;
        hits.push(format!("line {line}: {word}"));
    }
    hits
}

#[test]
fn a_retired_name_is_told_as_an_op_or_a_body() {
    let retired = norn::tools::table::retired_names();
    assert!(retired_in("call `task_write` now", &retired).len() == 1);
    assert!(retired_in("`mcp__drgnx__task_write`", &retired).len() == 1);
    assert!(retired_in("work op=task_write", &retired).is_empty());
    assert!(retired_in("the op `task_write` runs", &retired).is_empty());
    assert!(retired_in("the body `task_write` runs", &retired).is_empty());
    assert!(retired_in("map::repo_map(store)", &retired).is_empty());
    assert!(retired_in("find_usages", &retired).len() == 1);
}

#[test]
fn no_doc_tells_an_agent_a_retired_tool_name() {
    saman::entry(|b| {
        let mut docs = Vec::new();
        files(b, &root().join("docs/develop"), "md", &mut docs);
        files(b, &root().join("docs/guide"), "md", &mut docs);
        docs.push(root().join("README.md"));
        assert!(docs.len() > 20, "{} docs", docs.len());
        let retired = norn::tools::table::retired_names();
        let mut hits = Vec::new();
        for path in docs {
            // the guide's table of rows names every body on purpose
            if path.ends_with("docs/guide/outside-agents.md") {
                continue;
            }
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            for hit in retired_in(&text, &retired) {
                hits.push(format!("{}: {hit}", path.display()));
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
    })
    .unwrap();
}

/// Whether LINE asserts a literal count over the length of a tools list.
fn counts_tools(line: &str) -> bool {
    let code = line.trim_start();
    if code.starts_with("//") || !code.contains("assert") || !code.contains("tools") {
        return false;
    }
    let Some(at) = code.find(".len()") else {
        return false;
    };
    let after = code[at + ".len()".len()..].trim_start_matches([' ', ',', '=', '<', '>', '!']);
    after.starts_with(|c: char| c.is_ascii_digit())
}

#[test]
fn no_rust_test_counts_the_tools_of_a_list() {
    saman::entry(|b| {
        let mut sources = Vec::new();
        for krate in [
            "ratatoskr",
            "kvedja",
            "norn",
            "runstav",
            "starf",
            "einherjar",
        ] {
            files(
                b,
                &root().join("crates/hub").join(krate),
                "rs",
                &mut sources,
            );
        }
        let mut hits = Vec::new();
        for path in sources {
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            for (n, line) in text.lines().enumerate() {
                if counts_tools(line) {
                    hits.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                }
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
        // the rule sees a count, and not a comparison with another list
        // (the samples are made here, so this file's own lines are no count)
        assert!(counts_tools(
            &["    assert_eq!(tools.len(), ", "13);"].concat()
        ));
        assert!(counts_tools(
            &["assert!(list_of_tools.len() == ", "4)"].concat()
        ));
        assert!(!counts_tools("    assert_eq!(tools.len(), other.len());"));
        assert!(!counts_tools(
            &["    // assert_eq!(tools.len(), ", "13);"].concat()
        ));
    })
    .unwrap();
}
