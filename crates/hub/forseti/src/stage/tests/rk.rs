//! Recorded keys, phase 2: the identity of a traced stage and its fixed part.

use super::*;

fn traced(facts: &[Fact]) -> StageId {
    StageId {
        recorded: Some(facts.to_vec()),
        ..id()
    }
}

fn facts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// [D] pure: a traced stage is another stage than an untraced one, so records of the two kinds never mix; the order of
// the named facts does not matter
#[test]
fn a_traced_stage_has_another_digest() {
    assert_ne!(id().digest(), traced(&[Fact::Kernel]).digest());
    assert_ne!(
        traced(&[Fact::Kernel]).digest(),
        traced(&[Fact::Kernel, Fact::Gpu]).digest()
    );
    assert_eq!(
        traced(&[Fact::Kernel, Fact::Gpu]).digest(),
        traced(&[Fact::Gpu, Fact::Kernel]).digest()
    );
}

// [D] pure: only the facts that the stage names are in its fixed part; a stage that is not traced has none
#[test]
fn the_fixed_part_takes_only_the_named_facts() {
    let stage = traced(&[Fact::Kernel]);
    let base = facts(&[("kernel", "6.1"), ("gpu", "a")]);
    let part = stage.fixed_part(&base).expect("a traced stage has one");
    assert_eq!(
        stage.fixed_part(&facts(&[("kernel", "6.1"), ("gpu", "b")])),
        Some(part.clone()),
        "a fact the stage does not name"
    );
    assert_ne!(
        stage.fixed_part(&facts(&[("kernel", "6.2"), ("gpu", "a")])),
        Some(part),
        "a fact the stage names"
    );
    assert_eq!(id().fixed_part(&base), None);
}

// [D] pure: a fact that the machine did not say differs from one that it said empty
#[test]
fn a_missing_named_fact_differs_from_an_empty_one() {
    let stage = traced(&[Fact::Kernel]);
    let missing = stage.fixed_part(&facts(&[]));
    let empty = stage.fixed_part(&facts(&[("kernel", "")]));
    assert!(missing.is_some() && empty.is_some());
    assert_ne!(missing, empty);
}
