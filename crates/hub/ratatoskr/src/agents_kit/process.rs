//! The process skills, built in from the repository's `skills/`: drgnx's eight skills of the work loop. Each `SKILL.md`
//! has a `name` (its folder) and a `description` that starts "Use when". Their tools are the ones the process tier serves
//! (`norn::tools`); the rest of a process is enforced by the hub, so a skill holds only what an agent must do and the
//! stop reasons.

use super::texts::Text;

/// The eight skills, in the order the instructions block lists them.
pub const PROCESS: &[Text] = &[
    Text {
        name: "drgnx-next",
        source: include_str!("../../../../../skills/drgnx-next/SKILL.md"),
    },
    Text {
        name: "drgnx-brainstorm",
        source: include_str!("../../../../../skills/drgnx-brainstorm/SKILL.md"),
    },
    Text {
        name: "drgnx-plan",
        source: include_str!("../../../../../skills/drgnx-plan/SKILL.md"),
    },
    Text {
        name: "drgnx-build",
        source: include_str!("../../../../../skills/drgnx-build/SKILL.md"),
    },
    Text {
        name: "drgnx-debug",
        source: include_str!("../../../../../skills/drgnx-debug/SKILL.md"),
    },
    Text {
        name: "drgnx-review",
        source: include_str!("../../../../../skills/drgnx-review/SKILL.md"),
    },
    Text {
        name: "drgnx-finish",
        source: include_str!("../../../../../skills/drgnx-finish/SKILL.md"),
    },
    Text {
        name: "drgnx-remember",
        source: include_str!("../../../../../skills/drgnx-remember/SKILL.md"),
    },
];

/// The most bytes a skill's file may have (the open skill format's size advice, 20 kB).
pub const MAX_BYTES: usize = 20_000;

/// What is wrong with the skill SOURCE named NAME (empty: nothing): its size, the front matter's `name` (the open
/// format: lower case letters, digits and single hyphens, at most 64 characters, the folder's name) and `description`
/// (starts "Use when"), and any path of a person's machine in it.
pub fn problems(name: &str, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    if source.len() > MAX_BYTES {
        out.push(format!("{name}: {} bytes, over {MAX_BYTES}", source.len()));
    }
    let head: Vec<&str> = source
        .strip_prefix("---\n")
        .and_then(|rest| rest.split("\n---").next())
        .map(|h| h.lines().collect())
        .unwrap_or_default();
    let front = |key: &str| head.iter().find_map(|l| l.strip_prefix(key));
    match front("name: ") {
        Some(n) if n == name => {}
        Some(n) => out.push(format!("{name}: its name is {n}")),
        None => out.push(format!("{name}: no name")),
    }
    let open = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !open {
        out.push(format!("{name}: not a name of the open skill format"));
    }
    if !front("description: ").is_some_and(|d| d.starts_with("Use when")) {
        out.push(format!(
            "{name}: its description does not start with \"Use when\""
        ));
    }
    for bad in ["/home/", "/Users/", "~/", "@gmail.", "black-dragon"] {
        if source.contains(bad) {
            out.push(format!("{name}: names {bad}"));
        }
    }
    out
}

/// The files that sit beside a skill's `SKILL.md`: the skill's folder, the file's name and its text.
pub const EXTRAS: &[(&str, &str, &str)] = &[
    (
        "drgnx-build",
        "implementer.md",
        include_str!("../../../../../skills/drgnx-build/implementer.md"),
    ),
    (
        "drgnx-build",
        "writing-good-tests.md",
        include_str!("../../../../../skills/drgnx-build/writing-good-tests.md"),
    ),
    (
        "drgnx-review",
        "reviewer.md",
        include_str!("../../../../../skills/drgnx-review/reviewer.md"),
    ),
    (
        "drgnx-review",
        "re-reviewer.md",
        include_str!("../../../../../skills/drgnx-review/re-reviewer.md"),
    ),
];
