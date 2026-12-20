//! A check's priorities (runners repair, batch 1): what each stage of a check goes with, from the words of the request,
//! the request's `--priority`, the stage's own `priority` in the pack, and the check's role.
//!
//! Order, the first that is set: the stage's own word (`STAGE@PRIORITY`, or the word of a pipeline that holds it), the
//! request's `--priority`, the stage's `priority` in the pack (its own, else the project's `[defaults]`), then the
//! role's: `gate` for a gate's check, `author` for an author's. A request is an act of the person who asks, so it goes
//! over a file's default. A stage that another stage needs is lifted by the scheduler to the priority of the stage that
//! needs it ([`forseti::effective_priorities`]), so a word on one stage speeds the stages before it too.

use runstav::methods::runners::CheckPriority;

use forseti::Role;

/// `STAGE`, `STAGE=SELECTOR` or a pipeline's name, with or without a `@PRIORITY` after it: the word and the priority.
/// A `@` that no priority follows is part of the word (a selector may hold one).
pub fn split_word(w: &str) -> (&str, Option<CheckPriority>) {
    match w.rsplit_once('@') {
        Some((word, p)) => match CheckPriority::parse(p) {
            Some(p) => (word, Some(p)),
            None => (w, None),
        },
        None => (w, None),
    }
}

/// What a stage goes with: EXPLICIT is its own word's (or its pipeline's), REQUEST the request's `--priority`, PACK the
/// stage's `priority` in the pack (a word of it that is no priority is none: the lint refuses it), ROLE the check's.
pub fn resolve(
    explicit: Option<CheckPriority>,
    request: Option<CheckPriority>,
    pack: Option<&str>,
    role: Role,
) -> CheckPriority {
    explicit
        .or(request)
        .or_else(|| pack.and_then(CheckPriority::parse))
        .unwrap_or(match role {
            Role::Gate => CheckPriority::Gate,
            Role::Author => CheckPriority::Author,
        })
}

/// What a stage's job keeps of its check in its placement: its priority (a check's job takes it, whoever started it: the
/// request was authorized), and the worktree and the tag that `jobs --once` shows with it.
pub fn stamp(
    place: &mut super::queue::Placement,
    priority: CheckPriority,
    worktree: &std::path::Path,
    tag: Option<&str>,
) {
    place.asked_priority = Some(priority.number());
    place.worktree = Some(worktree.display().to_string());
    place.tag = tag.map(str::to_string);
}

/// The priority of each stage that a word names: a stage's own word, else the word of a pipeline that holds it (the
/// first). WORDS are `(word, priority)` of the request; PIPELINES are `(name, stages)` of the pack.
pub fn named_stages(
    words: &[(String, CheckPriority)],
    pipelines: &[(String, Vec<String>)],
) -> std::collections::BTreeMap<String, CheckPriority> {
    let mut out = std::collections::BTreeMap::new();
    for (word, p) in words {
        if let Some((_, stages)) = pipelines.iter().find(|(n, _)| n == word) {
            for s in stages {
                out.entry(s.clone()).or_insert(*p);
            }
        }
    }
    // a stage's own word beats its pipeline's
    for (word, p) in words {
        if !pipelines.iter().any(|(n, _)| n == word) {
            out.insert(word.clone(), *p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] pure: a word keeps its selector, takes a priority after the last `@`, and leaves an `@` that no priority
    /// follows alone.
    #[test]
    fn a_word_splits_off_its_priority() {
        assert_eq!(split_word("nextest"), ("nextest", None));
        assert_eq!(
            split_word("conformance@urgent"),
            ("conformance", Some(CheckPriority::Urgent))
        );
        assert_eq!(
            split_word("nextest=a,b@background"),
            ("nextest=a,b", Some(CheckPriority::Background))
        );
        assert_eq!(split_word("nextest=a@b"), ("nextest=a@b", None));
        assert_eq!(split_word("fmt@gate"), ("fmt", Some(CheckPriority::Gate)));
    }

    /// [D] pure: the stage's own word beats the request's, the request's beats the pack's, and the pack's beats the
    /// role's default.
    #[test]
    fn a_stage_value_beats_the_checks_and_the_checks_the_packs() {
        use CheckPriority::*;
        assert_eq!(
            resolve(Some(Urgent), Some(Background), Some("gate"), Role::Author),
            Urgent
        );
        assert_eq!(
            resolve(None, Some(Background), Some("gate"), Role::Author),
            Background
        );
        assert_eq!(resolve(None, None, Some("gate"), Role::Author), Gate);
        assert_eq!(resolve(None, None, None, Role::Author), Author);
        assert_eq!(resolve(None, None, None, Role::Gate), Gate);
        // a pack word that is no priority counts for nothing
        assert_eq!(resolve(None, None, Some("soon"), Role::Author), Author);
    }

    /// [D] pure: a stage's placement keeps its priority number, its worktree and its tag
    #[test]
    fn a_stage_keeps_its_priority_its_worktree_and_its_tag() {
        let mut place = super::super::queue::Placement::default();
        stamp(
            &mut place,
            CheckPriority::Gate,
            std::path::Path::new("/w/wt/runners2"),
            Some("ad-gate"),
        );
        assert_eq!(
            (
                place.asked_priority,
                place.worktree.as_deref(),
                place.tag.as_deref()
            ),
            (Some(2), Some("/w/wt/runners2"), Some("ad-gate"))
        );
        stamp(
            &mut place,
            CheckPriority::Background,
            std::path::Path::new("/w"),
            None,
        );
        assert_eq!((place.asked_priority, place.tag), (Some(5), None));
    }

    /// [D] pure: a pipeline's word goes to its stages; a stage's own word beats it.
    #[test]
    fn a_pipelines_word_goes_to_its_stages_and_a_stage_word_beats_it() {
        use CheckPriority::*;
        let pipes = vec![(
            "quick".to_string(),
            vec!["fmt".to_string(), "clippy".to_string()],
        )];
        let words = vec![("quick".to_string(), Gate), ("clippy".to_string(), Urgent)];
        let named = named_stages(&words, &pipes);
        assert_eq!(named.get("fmt"), Some(&Gate));
        assert_eq!(named.get("clippy"), Some(&Urgent));
        assert_eq!(named.get("quick"), None);
        assert_eq!(named.len(), 2);
    }
}
