//! What the answer to a refused commit says, for each reason.
//!
//! test-pattern: pure (P).

use super::*;

fn files() -> Vec<String> {
    vec!["a.rs".to_owned()]
}

/// Each reason, whether the overlay still holds files, what the words hold and what they do not.
#[test]
fn every_refused_commit_says_the_step_that_goes_on() {
    const AGAIN: &str = "Then `tx check` again.";
    let not_written = |written: Vec<String>| Refusal::NotWritten {
        files: vec!["b.rs".to_owned()],
        written,
        why: Vec::new(),
    };
    let rows: [(Refusal, bool, &[&str]); 12] = [
        (
            Refusal::StaleToken,
            true,
            &["run `tx check` again", "is kept"],
        ),
        (Refusal::StaleToken, false, &["The overlay is empty."]),
        (
            Refusal::Unsaved { files: files() },
            true,
            &["save or drop it", AGAIN],
        ),
        (
            Refusal::NotKnown { files: files() },
            true,
            &["is not known", AGAIN],
        ),
        (
            Refusal::DiskDiffers { files: files() },
            true,
            &["the disk changed", "THE WAY"],
        ),
        (not_written(Vec::new()), true, &["not written: b.rs", AGAIN]),
        (
            not_written(files()),
            true,
            &[
                "commit them with git",
                "`tx check` again for the files that were not written",
            ],
        ),
        (
            not_written(files()),
            false,
            &["commit them with git", "The overlay is empty."],
        ),
        (Refusal::Running, true, &["Wait for it to end"]),
        (
            Refusal::Denied("a.rs is denied".to_owned()),
            true,
            &["nothing is written: a.rs is denied"],
        ),
        (
            Refusal::GitFailed {
                files: files(),
                why: "no hook".to_owned(),
            },
            true,
            &[
                "commit them with git",
                "only for a file that stayed",
                "git said: no hook",
            ],
        ),
        (
            Refusal::Unsure {
                files: files(),
                why: "cut".to_owned(),
            },
            true,
            &["compare the disk"],
        ),
    ];
    for (why, kept, words) in rows {
        let said = refusal_words(&why, kept, "THE WAY", &[]);
        for word in words {
            assert!(said.contains(word), "{why:?} {kept}: no {word}: {said}");
        }
        let checks = said.contains(AGAIN);
        assert_eq!(checks, words.contains(&AGAIN), "{why:?} {kept}: {said}");
    }
}

/// Written files that the store could not take off the overlay are named, with the step that takes them off.
#[test]
fn written_files_that_stay_in_the_overlay_are_said_to_stay() {
    let why = Refusal::NotWritten {
        files: vec!["b.rs".to_owned()],
        written: files(),
        why: Vec::new(),
    };
    let said = refusal_words(&why, true, "", &files());
    assert!(
        said.contains("`tx discard` with `paths` [\"a.rs\"]"),
        "{said}"
    );
    assert!(!said.contains("left the overlay"), "{said}");
}
