//! A stage that a runner would refuse (docs/guide/job-packs.md, "A command in a language with braces of its own"): a check
//! that uses it is refused before anything runs, and every other check of the same pack goes on.

use super::*;

/// The files of a project: its pack, its overlay's pack and its presets.
struct Files {
    pack: String,
    overlay: Option<String>,
    presets: Vec<(String, String)>,
}

impl Source for Files {
    fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(Some(self.pack.clone()))
    }
    fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(Some(self.pack.clone()))
    }
    fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(self.overlay.clone())
    }
    fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
        Ok(self.presets.clone())
    }
    fn base_files(&self) -> &dyn crate::runners::netid::Files {
        &NoFiles
    }
}

/// The words of the refusal of a check of WORD over FILES, by ROLE; none: the check is planned.
fn refusal(files: &Files, role: Role, word: &str) -> Option<String> {
    let mut out = None;
    saman::entry(|b| {
        out = jobpack::discover(b, role, files)
            .and_then(|f| plan_with(b, &f.unwrap(), role, false, "stamp-a", &[word]))
            .err()
            .map(|e| e.message().to_string());
    })
    .unwrap();
    out
}

/// The test pack with the stages and the tables of EXTRA before its pipelines, and the pipeline `with-bad`.
fn pack_with(extra: &str) -> String {
    pack_text(D).replace(
        "[pipelines]\n",
        &format!("{extra}\n[pipelines]\nwith-bad = [\"lint\", \"bad\"]\n"),
    )
}

/// The stage `bad`, whose command has BRACE.
fn bad_stage(brace: &str) -> String {
    format!(
        "[[stage]]\nname = \"bad\"\ntoolchain = \"gcc\"\nrun = [\"sh\", \"-c\", \"echo {brace}\"]\n"
    )
}

// [D] pure: one stage with a brace that the runner refuses stops only the checks that use it: by its name, by `needs`, through
// a pipeline, by an artifact, a toolchain or a cache that has the brace; an author's and a gate's
#[test]
fn a_check_is_refused_for_a_brace_only_when_it_uses_the_stage() {
    for brace in ["{nope}", "${nope}"] {
        let bad = bad_stage(brace);
        let files = Files {
            pack: pack_with(&format!(
                r#"{bad}
[[stage]]
name = "on-bad"
toolchain = "gcc"
needs = ["bad"]
run = ["true"]

[[artifact]]
name = "broken"
kind = "command"
toolchain = "gcc"
inputs = ["src/**"]
steps = [["sh", "-c", "echo {brace}"]]
keep = {{ from = "{{build}}", paths = ["x"] }}

[[stage]]
name = "uses-broken"
toolchain = "gcc"
uses = [{{ artifact = "broken", use = "ro" }}]
run = ["true"]

[toolchains.odd]
image = "registry.example/fedora:45@sha256:{D}"
env = {{ T = "{brace}" }}

[[stage]]
name = "odd-tool"
toolchain = "odd"
run = ["true"]

[caches.odd]
env = {{ C = "{{cache:odd}}/{brace}" }}

[[stage]]
name = "odd-cache"
toolchain = "gcc"
caches = ["odd"]
run = ["true"]
"#
            )),
            overlay: None,
            presets: vec![],
        };
        for role in [Role::Author, Role::Gate] {
            for word in ["lint", "after", "unit", "quick", "full"] {
                assert_eq!(refusal(&files, role, word), None, "{brace} {word}");
            }
            for word in [
                "bad",
                "on-bad",
                "with-bad",
                "uses-broken",
                "odd-tool",
                "odd-cache",
            ] {
                let e = refusal(&files, role, word).unwrap_or_default();
                assert!(
                    e.contains(".drgnx/jobs.toml:") && e.contains("`{{nope}}`"),
                    "{brace} {word}: {e:?}"
                );
            }
        }
    }
}

// [D] pure: the overlay's stage is the one that counts: a good one takes the refusal away, a bad one brings its own file's line
#[test]
fn the_overlays_stage_decides_whether_a_check_is_refused() {
    let overlay = |brace: &str| {
        let pack = pack_text(D);
        let head = pack.split("[caches.ccache]").next().unwrap_or_default();
        Some(format!("{head}{}", bad_stage(brace)))
    };
    let files = |own: &str, over: &str| Files {
        pack: pack_with(&bad_stage(own)),
        overlay: overlay(over),
        presets: vec![],
    };
    assert_eq!(refusal(&files("{nope}", "x"), Role::Author, "bad"), None);
    let e = refusal(&files("x", "{nope}"), Role::Author, "bad").unwrap_or_default();
    assert!(e.contains("jobs-overlay/jobs.toml:"), "{e:?}");
    assert_eq!(refusal(&files("x", "{nope}"), Role::Author, "lint"), None);
}

// [D] pure: the same for a stage with recorded keys, which are off until after v1: a check that uses it is refused, by its name
// or through a pipeline, and every other check of the pack goes on
#[test]
fn a_check_is_refused_for_recorded_keys_only_when_it_uses_the_stage() {
    let traced = "[[stage]]\nname = \"bad\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ntrace = true\nrun = [\"true\"]\n";
    let files = Files {
        pack: pack_with(traced).replace("jobs = 1\n", "jobs = 2\n"),
        overlay: None,
        presets: vec![],
    };
    for role in [Role::Author, Role::Gate] {
        assert_eq!(refusal(&files, role, "lint"), None);
        for word in ["bad", "with-bad"] {
            let e = refusal(&files, role, word).unwrap_or_default();
            assert!(
                e.contains("`bad`: recorded keys are off until after v1"),
                "{word}: {e:?}"
            );
        }
    }
}

// [D] pure: the same for a preset of the project: its commands count for the stages that name it
#[test]
fn a_projects_preset_with_a_brace_refuses_only_its_own_stages() {
    let units = "[units]\nreader = \"lines\"\ncommand = [\"sh\", \"-c\", \"echo ${nope}\"]\n";
    let files = Files {
        pack: pack_with(
            "[[stage]]\nname = \"bad\"\ntoolchain = \"gcc\"\npreset = \"mine\"\nrun = [\"true\"]\n",
        ),
        overlay: None,
        presets: vec![("mine".into(), units.into())],
    };
    assert_eq!(refusal(&files, Role::Author, "lint"), None);
    let e = refusal(&files, Role::Author, "bad").unwrap_or_default();
    assert!(
        e.contains(".drgnx/presets/mine.toml:3:") && e.contains("`{{nope}}`"),
        "{e:?}"
    );
}
