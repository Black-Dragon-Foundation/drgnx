//! Recorded keys, phase 1: the pack's format version (the hub reads the present format and the one before it).

use super::*;

fn pack(first: &str) -> String {
    format!("{first}\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\n")
}

// [D] pure: formats 1 and 2 both load
#[test]
fn a_version_1_and_a_version_2_pack_both_load() {
    for v in [1, 2] {
        let p = load(&pack(&format!("jobs = {v}")), "jobs.toml").unwrap();
        assert_eq!(p.version, v);
    }
}

// [D] pure: a newer format is refused by name, with the way out; never `unknown key`
#[test]
fn a_version_3_pack_names_the_hub_it_needs() {
    let e = lint(&pack("jobs = 3"), "jobs.toml");
    assert_eq!(e.len(), 1);
    assert!(
        e[0].msg.contains("needs format 3")
            && e[0].msg.contains("formats 1 and 2")
            && e[0].msg.contains("ratatoskr update"),
        "{}",
        e[0].msg
    );
}

// [D] pure: a missing or a zero version keeps the old message
#[test]
fn a_pack_without_a_version_is_refused() {
    for first in ["", "jobs = 0"] {
        let e = lint(&pack(first), "jobs.toml");
        assert!(
            e.iter().any(|x| x.msg.contains("is the pack's first line")),
            "{first}: {e:?}"
        );
    }
}

fn with_stage(first: &str, extra: &str) -> String {
    format!(
        "{first}\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\n{extra}\n"
    )
}

// [D] pure: `trace` and `facts` parse on a stage of a preset with a trace table
#[test]
fn trace_and_facts_parse_on_a_stage() {
    let text = with_stage(
        "jobs = 2",
        "preset = \"cargo\"\ntrace = true\nfacts = [\"kernel\", \"gpu\"]",
    );
    let p = load(&text, "jobs.toml").unwrap();
    let e = p.entry("s").unwrap();
    assert_eq!(e.raw.get("trace"), Some(&Canon::Bool(true)));
    let mut words = vec![];
    leaves(e.raw.get("facts").unwrap(), &mut words);
    assert_eq!(words, ["kernel", "gpu"]);
}

// [D] pure: a key of format 2 in a format 1 pack is refused by name, with the number it needs
#[test]
fn a_version_2_key_in_a_version_1_pack_is_refused() {
    let e = lint(
        &with_stage("jobs = 1", "preset = \"cargo\"\ntrace = true"),
        "jobs.toml",
    );
    assert!(
        e.iter().any(|x| x.msg.contains("`trace` needs `jobs = 2`")),
        "{e:?}"
    );
}

// [D] pure: a fact the hub does not know is refused with the list
#[test]
fn an_unknown_fact_is_refused() {
    let e = lint(
        &with_stage(
            "jobs = 2",
            "preset = \"cargo\"\ntrace = true\nfacts = [\"clock\"]",
        ),
        "jobs.toml",
    );
    assert!(
        e.iter().any(|x| x
            .msg
            .contains("no fact \"clock\" (the facts are kernel, cpu, memory, gpu)")),
        "{e:?}"
    );
}

// [D] pure: a timing stage is never traced
#[test]
fn a_traced_stage_on_the_timing_lane_is_refused() {
    let e = lint(
        &with_stage(
            "jobs = 2",
            "preset = \"cargo\"\ntrace = true\nlane = \"timing\"",
        ),
        "jobs.toml",
    );
    assert!(
        e.iter().any(|x| x
            .msg
            .contains("a timing stage is never traced: the recorder's cost is in its numbers")),
        "{e:?}"
    );
}

// [D] pure: a traced stage needs a preset, and the preset a `[trace]` table
#[test]
fn a_traced_stage_needs_a_preset_with_a_trace_table() {
    for extra in ["trace = true", "preset = \"plain\"\ntrace = true"] {
        let e = lint(&with_stage("jobs = 2", extra), "jobs.toml");
        assert!(
            e.iter().any(|x| x.msg.contains("needs a `[trace]` table")),
            "{extra}: {e:?}"
        );
    }
}

// [D] pure: the cargo preset has a trace table that parses
#[test]
fn the_cargo_preset_has_a_trace_table() {
    let t = crate::preset::builtin("cargo").unwrap().trace.unwrap();
    assert!(t.build_step.contains("nextest archive"));
    assert!(!t.exec_units.is_empty() && !t.compile_units.is_empty() && !t.unit_edges.is_empty());
    assert!(t.compile_from_argv.contains("metadata"));
}

// [D] pure: a trace table that lacks a key is refused at its line
#[test]
fn a_trace_table_needs_every_key() {
    let text = "name = \"x\"\n[trace]\nbuild-step = \"b\"\n";
    let e = crate::preset::parse(text, "x.toml", "x").unwrap_err();
    assert!(
        e.iter()
            .any(|x| x.msg.contains("`[trace]` needs every key")),
        "{e:?}"
    );
}
