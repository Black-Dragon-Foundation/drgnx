//! The scene files of the window bench driver (`app/benches/ui/scenes/*.jsonl`) and their parser
//! (`app/benches/ui/scene.rs`). test-pattern: the shipped files are read from the source tree; a bad line is a text.

#[path = "../benches/ui/scene.rs"]
mod scene;

use scene::{Expect, Measure, Step, parse};

const IDLE: &str = include_str!("../benches/ui/scenes/ui_idle.jsonl");
const SCROLL: &str = include_str!("../benches/ui/scenes/ui_scroll_120.jsonl");
const SCROLL_TEXT: &str = include_str!("../benches/ui/scenes/ui_scroll_text_120.jsonl");

#[test]
fn ui_idle_has_three_phases_of_a_minute_with_no_wakeups() {
    let steps = parse(IDLE).expect("the shipped scene parses");
    let measures: Vec<_> = steps
        .iter()
        .filter(|s| matches!(s, Step::Measure { .. }))
        .collect();
    assert_eq!(measures.len(), 3, "three phases");
    for m in measures {
        assert_eq!(
            *m,
            Step::Measure {
                what: Measure::Wakeups,
                secs: 60
            }
        );
    }
    let bars: Vec<_> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Expect(Expect::AtMost { max, .. }) => Some(*max),
            _ => None,
        })
        .collect();
    assert_eq!(bars, [0.0, 0.0, 0.0], "the bar of each phase is 0");
}

#[test]
fn ui_scroll_120_scrolls_the_wheel_for_600_frames() {
    let steps = parse(SCROLL).expect("the shipped scene parses");
    let rep = steps
        .iter()
        .find_map(|s| match s {
            Step::Repeat {
                count,
                every,
                steps,
            } => Some((*count, *every, steps.len())),
            _ => None,
        })
        .expect("a repeat");
    assert_eq!(rep, (600, 1, 1));
}

#[test]
fn ui_scroll_text_120_scrolls_the_wheel_over_the_text_for_600_frames() {
    let steps = parse(SCROLL_TEXT).expect("the shipped scene parses");
    let Some(Step::Command(first)) = steps.first() else {
        panic!("the scene does not start with the pointer: {steps:?}");
    };
    // the pointer is past the Explorer's dock, over the file's text
    assert_eq!(first["cmd"], "pointer");
    assert!(first["pos"][0].as_i64().is_some_and(|x| x > 400), "{first}");
    let rep = steps.iter().find_map(|s| match s {
        Step::Repeat {
            count,
            every,
            steps,
        } => Some((*count, *every, steps.len())),
        _ => None,
    });
    assert_eq!(rep, Some((600, 1, 1)));
}

#[test]
fn every_kind_of_step_keeps_what_the_line_says() {
    let steps = parse(concat!(
        "{\"cmd\": \"axis\", \"v120\": -120}\n",
        "{\"wait_frames\": 7}\n",
        "{\"repeat\": 2, \"do\": [{\"cmd\": \"key\", \"text\": \"a\"}]}\n",
        "{\"measure\": \"wakeups\", \"secs\": 5}\n",
        "{\"expect\": {\"measure\": \"wakeups\", \"at_most\": 1.5}}\n",
    ))
    .expect("parses");
    let Step::Command(c) = &steps[0] else {
        panic!("not a command: {:?}", steps[0]);
    };
    assert_eq!(c["cmd"], "axis");
    assert_eq!(c["v120"], -120);
    let Step::WaitFrames(n) = &steps[1] else {
        panic!("not a wait: {:?}", steps[1]);
    };
    assert_eq!(*n, 7);
    let Step::Repeat {
        every,
        steps: inner,
        ..
    } = &steps[2]
    else {
        panic!("not a repeat: {:?}", steps[2]);
    };
    assert_eq!(*every, 1, "every frame is the default");
    assert_eq!(inner.len(), 1);
    let Step::Expect(Expect::AtMost { what, max }) = &steps[4] else {
        panic!("not an expectation: {:?}", steps[4]);
    };
    assert_eq!((what.as_str(), *max), ("wakeups", 1.5));
}

#[test]
fn a_bad_line_names_its_number_and_why() {
    for (text, want) in [
        ("{\"cmd\": \"pointer\"}\nnot json", "Scene line 2"),
        (
            "{\"wait_frames\": 0}",
            "`wait_frames` is a whole number above 0.",
        ),
        (
            "{\"measure\": \"heat\", \"secs\": 1}",
            "`measure` is `wakeups`.",
        ),
        ("{\"repeat\": 3}", "`repeat` needs a `do` list."),
        ("{\"nothing\": 1}", "a step is a `cmd`"),
        ("[1]", "a step is an object."),
    ] {
        let e = parse(text).expect_err(text).to_string();
        assert!(e.contains(want), "{text:?} gave {e:?}, not {want:?}");
    }
    assert_eq!(parse("# a note\n\n").unwrap(), []);
}
