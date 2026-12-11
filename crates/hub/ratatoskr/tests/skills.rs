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

#[test]
fn each_skill_names_only_tools_the_process_tier_serves() {
    let listed = norn::tools::tools();
    let served: BTreeSet<&str> = norn::tools::outside_tool_names()
        .into_iter()
        .chain(norn::tools::CORE_TOOLS)
        .chain(listed.iter().map(|t| t.name()))
        .collect();
    let all = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    for (name, source) in all {
        // a tool is a snake_case word in backticks
        for (i, part) in source.split('`').enumerate() {
            let is_tool = i % 2 == 1
                && part.contains('_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit());
            // words of the loop that are not tools: the statuses of a report, the gates and the fields of `work_next`
            let word = matches!(
                part,
                "done_with_concerns"
                    | "needs_context"
                    | "spec_approved"
                    | "plan_approved"
                    | "findings_closed"
                    | "branch_green"
                    | "gate_waiting"
                    | "last_run"
            );
            if is_tool && !word {
                assert!(
                    served.contains(part),
                    "{name} names the tool {part}, the tier does not serve it"
                );
            }
        }
    }
}
