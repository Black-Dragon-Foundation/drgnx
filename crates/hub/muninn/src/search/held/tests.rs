//! test-pattern: pure (D): a question and its answer are values.

use super::{Asker, HeldTexts};
use crate::host::texts::{HeldBody, HeldText, hash_of, told};
use hrafn::aside::{Body, Overlaid};
use std::path::Path;
use std::sync::Arc;

fn of(session: &str) -> Asker {
    Asker::overlay("p1", session, Path::new("/r"))
}

fn holds(path: &str, text: &str) -> Overlaid {
    vec![(path.into(), Body::Text(Arc::from(text.as_bytes())))]
}

/// ASKER's question while the hub holds NOW: what it reads of the answer.
fn asked(held: &HeldTexts, asker: Asker, now: &Overlaid) -> Overlaid {
    let ask = held.ask(asker);
    let answer = told(now.clone(), &ask.known());
    ask.texts(answer, || true).unwrap()
}

/// The texts that ASKER still has are told by their hash only, and the answer is the same.
#[test]
fn a_question_reads_the_texts_that_the_hub_holds_now() {
    let held = HeldTexts::new(100);
    let mut now = holds("a", "one");
    now.push(("b".into(), Body::Gone));
    assert_eq!(asked(&held, of("s1"), &now), now);
    let ask = held.ask(of("s1"));
    let answer = told(now.clone(), &ask.known());
    let known = HeldText {
        path: "a".into(),
        body: HeldBody::Known(hash_of(b"one")),
    };
    assert_eq!(answer[0], known);
    assert_eq!(ask.texts(answer, || true).unwrap(), now);

    // the text moved to another path, and the path has another text
    let now = vec![holds("a", "two").remove(0), holds("c", "one").remove(0)];
    assert_eq!(asked(&held, of("s1"), &now), now);
}

/// A question keeps the texts that it told until its answer is read, whatever another question does meanwhile.
#[test]
fn a_question_has_the_texts_that_it_told_until_its_answer() {
    let held = HeldTexts::new(100);
    let now = holds("a", "one");
    asked(&held, of("s1"), &now);
    let first = held.ask(of("s1"));
    let answer = told(now.clone(), &first.known());
    asked(&held, of("s1"), &holds("a", "two"));
    held.clear();
    assert_eq!(first.texts(answer, || true).unwrap(), now);
}

/// The list that moved can deny what an answer has that was on its way: it is read, and not kept.
#[test]
fn an_answer_that_a_clear_passed_is_not_kept() {
    let held = HeldTexts::new(100);
    let now = holds("a", "one");
    let ask = held.ask(of("s1"));
    held.clear();
    assert_eq!(ask.texts(told(now.clone(), &[]), || true).unwrap(), now);
    assert!(held.ask(of("s1")).known().is_empty());
}

/// The texts of a project go with it, also the ones of an answer that comes after its end. Another project's stay.
#[test]
fn the_texts_of_a_project_go_with_it() {
    let held = Arc::new(HeldTexts::new(100));
    let other = Asker::overlay("p2", "s1", Path::new("/r"));
    let now = holds("a", "one");
    let open = held.texts_of("p1");
    asked(&held, of("s1"), &now);
    asked(&held, other.clone(), &now);
    let late = held.ask(of("s1"));
    drop(open);
    assert!(held.ask(of("s1")).known().is_empty());
    assert_eq!(late.texts(told(now.clone(), &[]), || false).unwrap(), now);
    assert!(held.ask(of("s1")).known().is_empty(), "it came late");
    assert_eq!(held.ask(other).known().len(), 1);
}

#[test]
fn an_answer_with_a_hash_that_the_question_did_not_tell_is_an_error() {
    let held = HeldTexts::new(100);
    let answer = vec![HeldText {
        path: "a".into(),
        body: HeldBody::Known(hash_of(b"one")),
    }];
    assert!(held.ask(of("s1")).texts(answer, || true).is_err());
}

/// The askers that asked longest ago lose their texts first, and one asker's texts are never another's.
#[test]
fn the_kept_texts_stay_under_their_limit() {
    let held = HeldTexts::new(10);
    asked(&held, of("s1"), &holds("a", "1234"));
    asked(&held, of("s2"), &holds("a", "5678"));
    assert_eq!(held.ask(of("s1")).known().len(), 1);
    asked(&held, of("s1"), &holds("a", "1234"));
    asked(&held, of("s3"), &holds("a", "9abc"));
    let kept = |s: &str| held.ask(of(s)).known().len();
    assert_eq!((kept("s1"), kept("s2"), kept("s3")), (1, 0, 1));
    let large = holds("a", "more than the limit");
    for _ in 0..2 {
        assert_eq!(asked(&held, of("s4"), &large), large, "searched, not kept");
        assert_eq!((kept("s1"), kept("s3"), kept("s4")), (1, 1, 0));
    }
    asked(&held, of("s1"), &Vec::new());
    assert_eq!(kept("s1"), 0, "nothing is held any more");
}
