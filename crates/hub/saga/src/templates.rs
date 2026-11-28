//! The templates of the planning records (work tracking §5.10; `docs/develop/records.md`, "Templates and the review
//! gate"): the sections a design spec and a plan must hold before they are proposed.  A section matches when its
//! heading's slug starts with the template's word (`Goals, non-goals and anti-goals` is `goals`).

use crate::spec;
use std::path::Path;

/// A template: its name and the sections it requires, as slug words, in the order they are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    pub name: &'static str,
    pub required: &'static [&'static str],
}

/// A design spec (`*-design.md`): intent, goals (with non-goals and anti-goals), constraints, approaches, design, state
/// ownership and decisions.  State ownership names, for each entity with a lifecycle, its store, its single writer, its
/// states with their reasons and exits, and what a restart does to each.
pub const DESIGN: Template = Template {
    name: "design",
    required: &[
        "intent",
        "goals",
        "constraints",
        "approaches",
        "design",
        "state-ownership",
        "decisions",
    ],
};

/// A plan: its header, global constraints, review focus, waves, tasks (with their files and estimates) and mutations.
pub const PLAN: Template = Template {
    name: "plan",
    required: &[
        "header",
        "global-constraints",
        "review-focus",
        "wave",
        "task",
        "mutations",
    ],
};

/// The template the spec file at PATH follows: a design spec by its name (`*-design.md`); none for any other spec.
pub fn for_spec(path: &Path) -> Option<&'static Template> {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with("-design.md"))
        .then_some(&DESIGN)
}

/// The sections of T that TEXT (a spec's whole text) does not have, in the template's order.
pub fn missing(t: &Template, text: &str) -> Vec<&'static str> {
    let doc = spec::parse(text);
    t.required
        .iter()
        .copied()
        .filter(|want| {
            !doc.sections
                .iter()
                .any(|s| s.slug == *want || s.slug.starts_with(&format!("{want}-")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_matches_by_the_start_of_its_slug() {
        let text = spec::new_text(
            "D",
            "draft",
            &[
                ("Intent".into(), "x\n".into()),
                ("Goals, non-goals and anti-goals".into(), "x\n".into()),
                ("Design".into(), "x\n".into()),
            ],
        );
        assert_eq!(
            missing(&DESIGN, &text),
            ["constraints", "approaches", "state-ownership", "decisions"]
        );
        assert_eq!(
            for_spec(Path::new(
                "docs/specs/drgnx/2026-11-27-work-tracking-design.md"
            )),
            Some(&DESIGN)
        );
        assert_eq!(for_spec(Path::new("docs/specs/r/menus.md")), None);
    }
}
