//! What an answer says about a part that did not answer (a dead part shows a state): each notice has a typed kind, and
//! the answer's vectors line names every one, whether or not another part gave vectors.
//!
//! test-pattern: pure (D): the line is a function of the answer.

use hrafn::query::Answer;
use hrafn::{Lag, Notice, NoticeKind};

fn answer(model: Option<&str>) -> Answer {
    Answer {
        hits: Vec::new(),
        lag: Lag::default(),
        model: model.map(str::to_owned),
        notices: Vec::new(),
    }
}

/// With no notice and no model the line states the fact and invents no reason; with a model and nothing wrong it gives no
/// notice.
#[test]
fn an_answer_with_nothing_to_say_says_nothing_extra() {
    let line = answer(None).lag_line();
    assert_eq!(line, "vectors: not used");
    assert!(!line.contains("no embedding model answered"), "{line}");
    assert_eq!(answer(Some("m1")).lag_line(), "vectors: current (m1)");
}

/// B1. An answer that never asked for vectors (a text or regex question) says so as a typed notice, and prints no vectors
/// line: nothing was missing from it.
#[test]
fn an_answer_that_asked_for_no_vectors_prints_no_vectors_line() {
    let mut a = answer(None);
    a.say(Notice::new(
        NoticeKind::NotAsked,
        "text mode asks for no vectors",
    ));
    assert_eq!(a.lag_line(), "");
    // another part's notice is still said
    a.say(Notice::new(NoticeKind::Rerank, "reranker: refused"));
    assert_eq!(a.lag_line(), "rerank: reranker: refused");
    // an answer that asked and got none does not say "not asked"
    let mut b = answer(None);
    b.say(Notice::new(
        NoticeKind::NoModel,
        "the built-in model is off",
    ));
    assert_eq!(
        b.lag_line(),
        "vectors: not used (the built-in model is off)"
    );
}

/// A model answered and another embedder did not: the line says which, with its reason. Before, the second was dropped
/// because the first gave vectors.
#[test]
fn a_part_that_did_not_answer_is_in_the_line_when_another_part_did() {
    let mut a = answer(Some("m1"));
    a.say(Notice::new(
        NoticeKind::EmbedDown,
        "tei: connection refused",
    ));
    a.say(Notice::new(
        NoticeKind::CpuFallback,
        "the built-in model lost its GPU",
    ));
    let line = a.lag_line();
    assert!(
        line.contains("; embed-down: tei: connection refused"),
        "{line}"
    );
    assert!(
        line.contains("; cpu-fallback: the built-in model lost its GPU"),
        "{line}"
    );
}

/// With no vectors the reasons for it are in the brackets and any other notice follows with its kind.
#[test]
fn with_no_vectors_the_reasons_come_first_and_the_others_follow() {
    let mut a = answer(None);
    a.say(Notice::new(
        NoticeKind::NoModel,
        "built-in model not downloaded",
    ));
    a.say(Notice::new(NoticeKind::EmbedDown, "tei: timed out"));
    a.say(Notice::new(NoticeKind::Rerank, "reranker: refused"));
    assert_eq!(
        a.lag_line(),
        "vectors: not used (built-in model not downloaded; tei: timed out); rerank: reranker: refused"
    );
}

/// The same notice twice is said once; the wire names are stable.
#[test]
fn a_notice_is_said_once_and_its_kind_has_a_wire_name() {
    let mut a = answer(None);
    let n = Notice::new(NoticeKind::Rerank, "x");
    a.say(n.clone());
    a.say(n);
    assert_eq!(a.notices.len(), 1);
    let names: Vec<&str> = [
        NoticeKind::NoModel,
        NoticeKind::EmbedDown,
        NoticeKind::Rerank,
        NoticeKind::CpuFallback,
        NoticeKind::NotAsked,
    ]
    .iter()
    .map(|k| k.as_str())
    .collect();
    assert_eq!(
        names,
        [
            "no-model",
            "embed-down",
            "rerank",
            "cpu-fallback",
            "not-asked"
        ]
    );
}
