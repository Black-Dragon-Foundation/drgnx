//! Recorded keys, phase 1: a traced stage's spec.

use forseti::Canon;
use forseti::recorded::{Fact, TraceTables};
use vordr::preset;

use super::super::trace_spec;

fn cargo() -> preset::Preset {
    preset::builtin("cargo").unwrap()
}

fn canon(kv: &[(&str, Canon)]) -> Canon {
    Canon::Plist(
        kv.iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect(),
    )
}

fn facts(words: &[&str]) -> Canon {
    Canon::List(words.iter().map(|w| Canon::Str((*w).into())).collect())
}

// [D] pure: `trace = true` with facts gives the spec: the named facts, sorted, and the preset's tables
#[test]
fn a_traced_stage_puts_its_trace_spec_into_the_job_spec() {
    let c = canon(&[
        ("trace", Canon::Bool(true)),
        ("facts", facts(&["gpu", "kernel", "gpu"])),
    ]);
    let p = cargo();
    let spec = trace_spec(&c, Some(&p), false).expect("a traced stage has a spec");
    assert_eq!(spec.facts, [Fact::Kernel, Fact::Gpu]);
    let tables: &TraceTables = p.trace.as_ref().unwrap();
    assert_eq!(&spec.tables, tables);
}

// [D] pure: a stage without `trace`, with `trace = false`, a timing stage, or a preset without tables has no spec
#[test]
fn an_untraced_stage_has_no_trace_spec() {
    let p = cargo();
    assert!(trace_spec(&canon(&[]), Some(&p), false).is_none());
    let off = canon(&[("trace", Canon::Bool(false))]);
    assert!(trace_spec(&off, Some(&p), false).is_none());
    let on = canon(&[("trace", Canon::Bool(true))]);
    assert!(trace_spec(&on, Some(&p), true).is_none());
    assert!(trace_spec(&on, None, false).is_none());
}
