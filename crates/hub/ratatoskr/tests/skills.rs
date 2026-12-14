//! The eight process skills (`agents_kit::process`): small, in the open skill format, free of a person's paths, and they
//! name only tools the process tier serves.
//!
//! test-pattern: pure (A). Texts built into the binary in, a list of problems out.

use ratatoskr::agents_kit::process::{EXTRAS, MAX_BYTES, PROCESS, problems};
use std::collections::BTreeSet;

#[test]
fn each_skill_is_under_20000_bytes_and_its_description_starts_use_when() {
    assert_eq!(PROCESS.len(), 8);
    for t in PROCESS {
        assert!(
            t.source.len() <= MAX_BYTES,
            "{}: {} bytes",
            t.name,
            t.source.len()
        );
        assert!(t.description().starts_with("Use when"), "{}", t.name);
    }
    // a fixture of 25 kB is refused, with its size named
    let big = format!(
        "---\nname: drgnx-big\ndescription: Use when a skill is big\n---\n{}",
        "x".repeat(25_000)
    );
    let found = problems("drgnx-big", &big);
    assert!(found.iter().any(|p| p.contains("bytes, over")), "{found:?}");
}

#[test]
fn each_skill_name_matches_its_folder_and_the_open_format() {
    for t in PROCESS {
        let found = problems(t.name, t.source);
        assert!(found.is_empty(), "{found:?}");
    }
    // a name that is not the folder's, and one that is not of the open format
    let wrong = "---\nname: other\ndescription: Use when x\n---\n";
    assert!(!problems("drgnx-x", wrong).is_empty());
    let upper = "---\nname: Drgnx_X\ndescription: Use when x\n---\n";
    assert!(!problems("Drgnx_X", upper).is_empty());
}

#[test]
fn no_skill_names_a_personal_path() {
    let all = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    for (name, source) in all {
        for bad in ["/home/", "/Users/", "~/", "black-dragon", "@gmail"] {
            assert!(!source.contains(bad), "{name} names {bad}");
        }
    }
    // the path is made here, so this file names none
    let leaky = format!(
        "---\nname: drgnx-x\ndescription: Use when x\n---\nsee {}{}notes\n",
        "/ho", "me/x/"
    );
    assert!(!problems("drgnx-x", &leaky).is_empty());
}

/// The text between the backticks of SOURCE, in order.
fn backticked(source: &str) -> impl Iterator<Item = &str> {
    source
        .split('`')
        .enumerate()
        .filter_map(|(i, p)| (i % 2 == 1).then_some(p))
}

#[test]
fn each_skill_names_only_ops_the_process_tier_serves() {
    let process = norn::tools::surface::Surface::of(&norn::tools::surface::Caller::bound(
        norn::tools::ToolTier::Process,
        false,
    ));
    let all = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    for (name, source) in all {
        // a call is `TOOL op=OP`, with its args after it
        for part in backticked(source) {
            let Some((tool, rest)) = part.split_once(" op=") else {
                continue;
            };
            let op: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            // the ops of `tools` are its own (help, list, load)
            // the surface of a process bridge says whether it serves the call; a rare tool not loaded yet is served
            if let Err(e) = process.resolve(tool, &op)
                && e.why != norn::tools::surface::Why::NotServedNow
            {
                panic!("{name} names `{part}`, the process tier does not serve it: {e}");
            }
        }
    }
}

/// The names the hub served before its tools had ops: a text that tells an agent what to call says `tool op=NAME`.
fn old_tool_names() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = norn::tools::table::TOOL_TABLE
        .iter()
        // a body with an op is called through its tool now; a hub-only tool keeps its name
        .filter(|r| !r.op.is_empty() && r.name != r.tool && r.name.contains('_'))
        .map(|r| r.name.to_owned())
        .collect();
    for n in [
        "find_usages",
        "repo_map",
        "symbol_at",
        "index_list",
        "index_status",
        "scope_bases",
        "stream_read",
        "stream_edit",
        "stream_write",
        "hub_status",
        "hub_stacks",
    ] {
        names.insert(n.to_owned());
    }
    names
}

#[test]
fn no_shipped_text_names_an_old_tool() {
    use ratatoskr::agents_kit::events::{ASK, BOOTSTRAP, CAPTURE_ASK};
    let old = old_tool_names();
    let skills = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    let texts = [
        ("BOOTSTRAP", BOOTSTRAP),
        ("CAPTURE_ASK", CAPTURE_ASK),
        ("ASK", ASK),
        (
            "agents/kit/search-and-read.md",
            include_str!("../../../../agents/kit/search-and-read.md"),
        ),
        (
            "agents/kit/knowledge.md",
            include_str!("../../../../agents/kit/knowledge.md"),
        ),
        (
            "docs/guide/memory.md",
            include_str!("../../../../docs/guide/memory.md"),
        ),
        (
            "docs/guide/agents.md",
            include_str!("../../../../docs/guide/agents.md"),
        ),
    ];
    let mut hits: Vec<String> = Vec::new();
    for (name, source) in skills.chain(texts) {
        // a word after `op=` is an op that has its body's name (`work op=plan_write`), not an old tool
        let mut at = 0;
        for word in source.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            let start = source[at..].find(word).map_or(at, |i| at + i);
            at = start + word.len();
            if old.contains(word) && !source[..start].ends_with("op=") {
                hits.push(format!("{name}: {word}"));
            }
        }
        for server in [
            "mcp__drgnx-search__",
            "mcp__drgnx-code__",
            "mcp__drgnx-work__",
        ] {
            if source.contains(server) {
                hits.push(format!("{name}: {server}"));
            }
        }
    }
    assert!(hits.is_empty(), "{hits:#?}");
}
