//! Unit keys: the stage keys `keys`, `build`, `view-extra`, `view-extra-all` and `view-git`, and what the pack reader
//! refuses on a stage of each kind.

use super::*;

/// The rows below are of the feature itself, so they read a pack with output keys on; [`output_keys_are_off`] reads one as
/// the product does.
fn load(text: &str, file: &str) -> Result<JobPack, Vec<LintError>> {
    load_with_output_keys(text, file)
}

fn lint(text: &str, file: &str) -> Vec<LintError> {
    load(text, file).err().unwrap_or_default()
}

// [D] pure: output keys are off until after v1: a stage with `keys = "output"` is refused with its name and the reason, and
// with nothing else (no other rule of a stage that may not exist); `declared` stays right
#[test]
fn output_keys_are_off() {
    let e = super::super::lint(&output("lane = \"timing\""), "jobs.toml");
    let words: Vec<_> = e.iter().map(|e| e.msg.as_str()).collect();
    assert!(
        matches!(words.as_slice(), [one] if one.contains("`s`")
            && one.contains("output keys are off until after v1")),
        "{words:?}"
    );
    let e = super::super::lint(&pack("build = [\"true\"]", ""), "jobs.toml");
    assert!(
        e.iter()
            .any(|e| e.msg.contains("`build`") && e.msg.contains("off until after v1")),
        "{e:?}"
    );
    assert!(super::super::load(&pack("keys = \"declared\"", ""), "jobs.toml").is_ok());
}

// [D] pure: `keep-going` is a claim of the stage, `true` or `false`: another word is refused by the stage's name
#[test]
fn keep_going_is_true_or_false() {
    let of = |v: &str| super::super::load(&pack(&format!("keep-going = {v}"), ""), "jobs.toml");
    assert!(of("true").is_ok() && of("false").is_ok());
    let e = of("\"yes\"").err().unwrap_or_default();
    assert!(
        e.iter()
            .any(|e| e.msg == "`keep-going` in `s` is `true` or `false`"),
        "{e:?}"
    );
}

fn pack(stage_extra: &str, tail: &str) -> String {
    format!(
        "jobs = 2\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\n{stage_extra}\n{tail}"
    )
}

/// A stage that is output-keyed and complete: the other tests add one refused key to it.
fn output(extra: &str) -> String {
    pack(
        &format!("preset = \"cargo\"\nkeys = \"output\"\nbuild = [\"true\"]\n{extra}"),
        "",
    )
}

// [D] pure: an output-keyed stage with its build and its preset loads, and its keys are in its entry
#[test]
fn an_output_stage_loads_with_its_view_keys() {
    let text = output(
        "view-extra = { xtask = [\".\"] }\nview-extra-all = [\"docs\"]\nview-git = [\"xtask\"]",
    );
    let p = load(&text, "jobs.toml").unwrap_or_else(|e| panic!("{e:?}"));
    let e = p.entry("s").expect("the stage");
    assert_eq!(e.raw.get("keys"), Some(&Canon::Str("output".into())));
    assert!(e.raw.get("view-extra").is_some());
}

// [D] pure: each declared key, `max-age` and `trace` has no use on an output-keyed stage; each refusal names the key
#[test]
fn an_output_stage_refuses_declared_keys() {
    for line in [
        "key-paths = { x = [\"a\"] }",
        "key-whole-tree = [\"x\"]",
        "key-ignore = [\"docs/**\"]",
        "inputs = [\"src/**\"]",
        "key-extra-deps = [[\"a\", \"b\"]]",
        "key-extra-files = [\"a\"]",
        "key-global-dirs = [\"a\"]",
        "trace = true",
    ] {
        let key = line.split(' ').next().expect("a key");
        let e = lint(&output(line), "jobs.toml");
        assert!(
            e.iter()
                .any(|x| x.msg.contains(&format!("`{key}`"))
                    && x.msg.contains("`keys = \"output\"`")),
            "{line}: {e:?}"
        );
    }
    let gate = pack(
        "preset = \"cargo\"\nkeys = \"output\"\nbuild = [\"true\"]",
        "[gate]\nstages = [\"s\"]\nmax-age = { s = \"24h\" }\n",
    );
    let e = lint(&gate, "jobs.toml");
    assert!(
        e.iter()
            .any(|x| x.msg.contains("`max-age` of `s`") && x.msg.contains("`keys = \"output\"`")),
        "{e:?}"
    );
}

// [D] pure: a stage of the timing lane has no output keys (a view in front of each test is in its numbers)
#[test]
fn a_timing_stage_is_not_output_keyed() {
    let e = lint(&output("lane = \"timing\""), "jobs.toml");
    assert!(
        e.iter()
            .any(|x| x.msg.contains("a timing stage has no `keys = \"output\"`")),
        "{e:?}"
    );
}

// [D] pure: the fetch's `prepare` goes before the stage's `run`, and an output-keyed stage's entry keeps the same words
// for the commands of its build phase; a declared stage's entry has no such key (its hash is in every key)
#[test]
fn an_output_stage_keeps_the_words_of_its_prepare() {
    let stage = |keys: &str| {
        let text = with_stages(&format!(
            "\n[[stage]]\nname = \"u\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nrun = [\"true\"]\n{keys}\n"
        ));
        load(&text, "jobs.toml")
            .unwrap_or_else(|e| panic!("{e:?}"))
            .entry("u")
            .expect("the stage")
            .raw
            .clone()
    };
    let raw = stage("keys = \"output\"\nbuild = [\"true\"]");
    let (prepare, run) = (strs_of(field(&raw, "prepare")), strs_of(field(&raw, "run")));
    assert_eq!(prepare.len(), 4, "sh, -c, its script, sh: {prepare:?}");
    assert_eq!(run[..4], prepare);
    assert_eq!(run[4..], ["true"]);
    let declared = stage("");
    assert!(field(&declared, "prepare").is_none());
    assert_eq!(strs_of(field(&declared, "run")), run);
}

// [D] pure: an output-keyed stage needs a `build` and a preset with a `[unit-keys]` table; `keys` has two values
#[test]
fn an_output_stage_needs_a_build_and_a_preset_with_unit_keys() {
    let no_build = pack("preset = \"cargo\"\nkeys = \"output\"", "");
    let no_preset = pack("keys = \"output\"\nbuild = [\"true\"]", "");
    let plain = pack(
        "preset = \"plain\"\nkeys = \"output\"\nbuild = [\"true\"]",
        "",
    );
    let word = pack(
        "preset = \"cargo\"\nkeys = \"exact\"\nbuild = [\"true\"]",
        "",
    );
    for (what, text, needle) in [
        ("no build", no_build, "needs a `build`"),
        ("no preset", no_preset, "`[unit-keys]`"),
        ("a preset without the table", plain, "`[unit-keys]`"),
        ("another word", word, "\"declared\" or \"output\""),
    ] {
        let e = lint(&text, "jobs.toml");
        assert!(e.iter().any(|x| x.msg.contains(needle)), "{what}: {e:?}");
    }
}

// [D] pure: the view keys mean nothing on a stage whose keys are declared (the default); each refusal names the key and
// says to set `keys = "output"`
#[test]
fn a_declared_stage_refuses_view_keys() {
    for line in [
        "view-extra = { x = [\"a\"] }",
        "view-extra-all = [\"a\"]",
        "view-git = [\"x\"]",
        "build = [\"true\"]",
    ] {
        let key = line.split(' ').next().expect("a key");
        for keys in ["", "keys = \"declared\"\n"] {
            let e = lint(&pack(&format!("{keys}{line}"), ""), "jobs.toml");
            assert!(
                e.iter().any(|x| x.msg.contains(&format!("`{key}`"))
                    && x.msg.contains("`keys = \"output\"`")),
                "{keys}{line}: {e:?}"
            );
        }
    }
    let plain = lint(&pack("keys = \"declared\"", ""), "jobs.toml");
    assert!(plain.is_empty(), "{plain:?}");
}
