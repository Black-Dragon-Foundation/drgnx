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

// [D] pure (R6): a named fact that the machine did not say gives no fixed part (so no record and no hit): an arm64 host
// with no `cpu` fact must not share one key with every other such host. One that it said empty is a value.
#[test]
fn a_missing_named_fact_gives_no_fixed_part() {
    let stage = traced(&[Fact::Kernel]);
    assert_eq!(stage.fixed_part(&facts(&[])), None);
    assert!(stage.fixed_part(&facts(&[("kernel", "")])).is_some());
}

// [D] pure (F4): the runner's recorder version is in the fixed part without the stage naming it; so are the preset's
// trace patterns. A fix of either makes every old manifest a miss.
#[test]
fn a_new_recorder_version_misses_every_old_manifest() {
    let stage = traced(&[Fact::Kernel]);
    let part = |r: &str| stage.fixed_part(&facts(&[("kernel", "6.1"), ("recorder", r)]));
    assert_ne!(part("r1"), part("r2"));
    assert_eq!(part("r1"), part("r1"));
    let other = StageId {
        recorder_tables: "patterns-2".into(),
        ..traced(&[Fact::Kernel])
    };
    assert_ne!(
        stage.fixed_part(&facts(&[("kernel", "6.1")])),
        other.fixed_part(&facts(&[("kernel", "6.1")]))
    );
}
