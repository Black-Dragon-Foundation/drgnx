//! What an answer says about a part that did not answer (a dead part shows a state): each reason is a `VectorsWhy`, a
//! typed value with its data, and the answer's vectors line names every one, whether or not another part gave vectors.
//! The words are made from the data, never kept.
//!
//! test-pattern: pure (D): the line is a function of the answer.

use hrafn::query::Answer;
use hrafn::{Lag, NoModelWhy, NoticeKind, Part, RerankWhy, VectorsWhy};

fn answer(model: Option<&str>) -> Answer {
    Answer {
        hits: Vec::new(),
        lag: Lag::default(),
        model: model.map(str::to_owned),
        notices: Vec::new(),
    }
}

fn down(label: &str, error: &str) -> VectorsWhy {
    VectorsWhy::EmbedDown {
        part: Part::Named(label.to_owned()),
        error: error.to_owned(),
    }
}

fn rerank(error: &str) -> VectorsWhy {
    VectorsWhy::Rerank(RerankWhy::Failed(error.to_owned()))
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

/// B1. An answer that never asked for vectors (a text or regex question) says so as a typed reason, and prints no vectors
/// line: nothing was missing from it.
#[test]
fn an_answer_that_asked_for_no_vectors_prints_no_vectors_line() {
    let mut a = answer(None);
    a.say(VectorsWhy::NotAsked);
    assert_eq!(a.lag_line(), "");
    // another part's notice is still said
    a.say(rerank("reranker: refused"));
    assert_eq!(a.lag_line(), "rerank: reranker: refused");
    // an answer that asked and got none does not say "not asked"
    let mut b = answer(None);
    b.say(VectorsWhy::NoModel(NoModelWhy::Builtin(
        "the built-in model is off".into(),
    )));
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
    a.say(down("tei", "connection refused"));
    a.say(VectorsWhy::CpuFallback {
        reason: "no device".into(),
    });
    let line = a.lag_line();
    assert!(
        line.contains("; embed-down: tei: connection refused"),
        "{line}"
    );
    assert!(
        line.contains(
            "; cpu-fallback: the built-in model lost its GPU and runs on the CPU: no device"
        ),
        "{line}"
    );
}

/// With no vectors the reasons for it are in the brackets and any other notice follows with its kind.
#[test]
fn with_no_vectors_the_reasons_come_first_and_the_others_follow() {
    let mut a = answer(None);
    a.say(VectorsWhy::NoModel(NoModelWhy::Builtin(
        "built-in model not downloaded".into(),
    )));
    a.say(down("tei", "timed out"));
    a.say(rerank("reranker: refused"));
    assert_eq!(
        a.lag_line(),
        "vectors: not used (built-in model not downloaded; tei: timed out); rerank: reranker: refused"
    );
}

/// Each reason's words are made from its data, one way for each part and cause.
#[test]
fn the_words_of_a_reason_are_made_from_its_data() {
    let words = |w: VectorsWhy| w.detail();
    assert_eq!(words(VectorsWhy::NotAsked), "this mode asks for no vectors");
    assert_eq!(
        words(VectorsWhy::NoModel(NoModelWhy::EngineWaits(
            "on battery".into()
        ))),
        "the engine waits: on battery"
    );
    assert_eq!(
        words(VectorsWhy::NoModel(NoModelWhy::Builtin(
            "not downloaded".into()
        ))),
        "not downloaded"
    );
    assert_eq!(
        words(VectorsWhy::EmbedDown {
            part: Part::Gateway,
            error: "no key".into()
        }),
        "the gateway's embedders: no key"
    );
    assert_eq!(
        words(VectorsWhy::EmbedDown {
            part: Part::Builtin,
            error: "exited".into()
        }),
        "the built-in model did not answer: exited"
    );
    assert_eq!(
        words(VectorsWhy::EmbedDown {
            part: Part::NewerChunks,
            error: "tei: down".into()
        }),
        "newer chunks have no vectors: tei: down"
    );
    assert_eq!(words(down("tei", "refused")), "tei: refused");
    assert!(
        words(VectorsWhy::Rerank(RerankWhy::NotInstalled))
            .contains("search.rerank is on, but the reranker is not installed")
    );
    assert_eq!(words(rerank("refused")), "refused");
}

/// The same reason twice is said once; two reasons of one kind with other data are two; the wire names are stable.
#[test]
fn a_reason_is_said_once_and_its_kind_has_a_wire_name() {
    let mut a = answer(None);
    let n = rerank("x");
    a.say(n.clone());
    a.say(n);
    assert_eq!(a.notices.len(), 1);
    a.say(down("tei", "a"));
    a.say(down("tei", "b"));
    assert_eq!(a.notices.len(), 3);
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
