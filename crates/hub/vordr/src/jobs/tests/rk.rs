//! Recorded keys, phase 1: the pack's format version (the hub reads the present format and the one before it).

use super::*;

/// The rows below are of the feature itself, so they read a pack with recorded keys on; [`recorded_keys_are_off`] reads one
/// as the product does.
fn load(text: &str, file: &str) -> Result<JobPack, Vec<LintError>> {
    load_with_output_keys(text, file)
}

fn lint(text: &str, file: &str) -> Vec<LintError> {
    match load(text, file) {
        Ok(p) => p.refusals.into_iter().map(|r| r.error).collect(),
        Err(all) => all,
    }
}

fn pack(first: &str) -> String {
    format!("{first}\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\n")
}

// [D] pure: recorded keys are off until after v1: a stage or an artifact with `trace = true` is refused with its name and the
// reason, and with nothing else (no other rule of a traced stage counts, as the preset it lacks); the pack is read and its
// other entries work. `trace = false` and `facts` stay right
#[test]
fn recorded_keys_are_off() {
    let text = |trace: bool| {
        format!(
            "{}\n[[stage]]\nname = \"other\"\nhost = true\nrun = [\"true\"]\n\n[[artifact]]\nname = \"a\"\nkind = \"command\"\nhost = true\ninputs = [\"src/**\"]\nsteps = [[\"true\"]]\nkeep = {{ from = \"{{build}}\", paths = [\"x\"] }}\ntrace = {trace}\n",
            with_stage(
                "jobs = 2",
                &format!("trace = {trace}\nfacts = [\"kernel\"]")
            )
        )
    };
    let p = super::super::load(&text(true), "jobs.toml").unwrap_or_else(|e| panic!("{e:?}"));
    let why = |name: &str| -> Vec<String> {
        let canon = p.resolve(name).expect("the entry");
        p.refused(name, &canon)
            .iter()
            .map(|e| e.msg.clone())
            .collect()
    };
    for name in ["s", "a"] {
        assert_eq!(
            why(name),
            [format!(
                "`{name}`: recorded keys are off until after v1: remove `trace = true`"
            )]
        );
    }
    assert_eq!(why("other"), Vec::<String>::new());
    assert_eq!(super::super::lint(&text(true), "jobs.toml").len(), 2);
    assert_eq!(super::super::lint(&text(false), "jobs.toml"), []);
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
    // the build step is cargo's own build of the test programs (`cargo test --no-run`); the run step runs them from the
    // target folder, so no archive is made (the nextest stage wrote one and extracted it, three copies of the programs)
    assert!(t.build_step.contains("--no-run"), "{}", t.build_step);
    assert!(!t.build_step.contains("archive"), "{}", t.build_step);
    assert!(!t.exec_units.is_empty() && !t.compile_units.is_empty() && !t.unit_edges.is_empty());
    // the hash of a unit's file names, and only a rustc is a compile (an sccache client has the same argv)
    assert!(t.compile_from_argv.contains("extra-filename"));
    assert!(!t.compile_exe.is_empty());
}

// [D] pure: the places that rustup, rustc and libselinux look in at `/` (live run live6) are probe roots of the generic
// cargo preset: the stat of an absent path there is no escape
#[test]
fn the_cargo_preset_probes_what_rustup_rustc_and_libselinux_look_for() {
    let t = crate::preset::builtin("cargo").unwrap().trace.unwrap();
    for p in [
        "/.cargo",
        "/+stable",
        "/rust-toolchain",
        "/rust-toolchain.toml",
        "/x86_64-unknown-linux-gnu.json",
        "/selinux",
        "/rustc",
    ] {
        assert!(
            t.probe_roots.iter().any(|r| r == p),
            "{p}: {:?}",
            t.probe_roots
        );
    }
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

// ---- recorded keys, phase 2: the declared-key settings that a recording replaces are gone -----------------------------

/// The one refusal that a pack with the key KEY on its stage gets, as its message.
fn gone(key: &str, value: &str) -> Vec<String> {
    lint(
        &with_stage("jobs = 1", &format!("{key} = {value}")),
        "jobs.toml",
    )
    .into_iter()
    .map(|e| e.msg)
    .collect()
}

// [D] pure (the user, 2026-12-18, decision 1): `key-paths` and `key-whole-tree` are accepted on an untraced stage, until the
// first traced gate passes; on a traced stage they are refused (the test below)
#[test]
fn key_paths_and_key_whole_tree_load_on_an_untraced_stage() {
    assert_eq!(
        gone("key-paths", "{ records = [\"docs/\"] }"),
        Vec::<String>::new()
    );
    assert_eq!(gone("key-whole-tree", "[\"x\"]"), Vec::<String>::new());
}

// [D] pure: `record-max-age` is refused and names `[gate] max-age`
#[test]
fn record_max_age_is_refused_with_its_replacement() {
    assert_eq!(
        gone("record-max-age", "\"24h\""),
        [
            "`record-max-age` is gone: a pass record has no age limit; for a gate stage whose inputs are not files, use `[gate] max-age`"
        ]
    );
}

// [D] pure: the declared-key settings are refused on a traced stage and stay allowed on an untraced one; an artifact's
// `inputs` stay
#[test]
fn key_ignore_on_a_traced_stage_is_refused_and_allowed_on_an_untraced_one() {
    let traced = "preset = \"cargo\"\ntrace = true\n";
    for (key, value) in [
        ("key-ignore", "[\"**/*.md\"]"),
        ("inputs", "[\"x\"]"),
        ("key-extra-deps", "[[\"a\", \"b\"]]"),
        ("key-extra-files", "[\"f\"]"),
        ("key-global-dirs", "[\"d\"]"),
        ("key-paths", "{ records = [\"docs/\"] }"),
        ("key-whole-tree", "[\"x\"]"),
    ] {
        let msg = format!(
            "`{key}` has no use on a traced stage: its keys are the files that each unit read"
        );
        let on = lint(
            &with_stage("jobs = 2", &format!("{traced}{key} = {value}")),
            "jobs.toml",
        );
        assert!(on.iter().any(|e| e.msg == msg), "{key} traced: {on:?}");
        let off = lint(
            &with_stage("jobs = 2", &format!("{key} = {value}")),
            "jobs.toml",
        );
        assert!(off.iter().all(|e| e.msg != msg), "{key} untraced: {off:?}");
    }
}

// [D] pure: a `[gate] max-age` that names a traced stage is refused; one that names an untraced stage stays
#[test]
fn a_gate_max_age_of_a_traced_stage_is_refused() {
    let text = |traced: &str| {
        format!(
            "jobs = 2\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\npreset = \"cargo\"\n{traced}\n[gate]\nstages = [\"s\"]\nmax-age = {{ s = \"24h\" }}\n"
        )
    };
    let on = lint(&text("trace = true"), "jobs.toml");
    let msg = "`max-age` of `s`: a traced stage's record holds until a file that it read changes; remove it";
    assert!(on.iter().any(|e| e.msg == msg), "{on:?}");
    let off = lint(&text(""), "jobs.toml");
    assert!(off.iter().all(|e| e.msg != msg), "{off:?}");
}
