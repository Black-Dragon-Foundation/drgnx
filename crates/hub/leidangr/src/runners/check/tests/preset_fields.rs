//! What a job gets from its stage's preset (docs/guide/job-packs.md, "Presets"): the planned jobs of the built-in presets.

use super::*;

/// The planned job of a pack's one stage `s` on PRESET: its command RUN and its lines EXTRA.
fn planned(preset: &str, run: &str, extra: &str) -> PackJob {
    let text = format!(
        "jobs = 1\nproject = \"hello\"\ntools = [\"sh\"]\n\n[toolchains.tc]\nimage = \"registry.example/x:1@sha256:{D}\"\n\n\
         [[stage]]\nname = \"s\"\npreset = \"{preset}\"\ntoolchain = \"tc\"\nrun = {run}\n{extra}\n"
    );
    let mut out = None;
    saman::entry(|b| {
        let f = jobpack::discover(b, Role::Author, &Text(text))
            .unwrap()
            .unwrap();
        out = plan_with(b, &f, Role::Author, false, "stamp-a", &["s"])
            .unwrap()
            .into_iter()
            .find(|p| p.stage == "s")
            .map(|p| p.job);
    })
    .unwrap();
    out.expect("the stage's job")
}

fn var<'a>(job: &'a PackJob, name: &str) -> Option<&'a str> {
    job.derived
        .env
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

// [D] pure: a go project that writes only `go build`: its build cache is mounted and named to the tool, the count of the
// grant is in go's variable, its image is looked at for `go`, and its module cache is not put over the image's
#[test]
fn a_go_stage_gets_its_cache_its_count_and_the_look_for_go() {
    let job = planned("go", "[\"go\", \"build\", \"./...\"]", "");
    let caches: Vec<_> = job
        .derived
        .caches
        .iter()
        .map(|c| (c.name.as_str(), c.env.clone()))
        .collect();
    assert_eq!(
        caches,
        [(
            "gocache",
            vec![("GOCACHE".to_string(), "/cache/gocache".to_string())]
        )]
    );
    assert_eq!(var(&job, "GOMAXPROCS"), Some("{jobs}"));
    assert_eq!(job.derived.tools, ["go", "sh"]);
}

// [D] pure: a cargo project that names no cache, in an image with no sccache: nothing makes sccache its compiler, so it
// builds; its units have names in `jobs peaks`; it has the tokens of the jobserver and no count of its own
#[test]
fn a_cargo_stage_needs_no_sccache_until_it_names_it() {
    let run = "[\"cargo\", \"build\"]";
    let job = planned("cargo", run, "");
    assert!(job.derived.caches.is_empty(), "{:?}", job.derived.caches);
    assert_eq!(job.derived.tools, ["cargo", "sh"]);
    assert!(job.derived.unit_from_argv.is_some());
    assert!(job.derived.jobserver);
    assert_eq!(var(&job, "CARGO_BUILD_JOBS"), None);
    let job = planned("cargo", run, "caches = [\"sccache\"]");
    assert_eq!(job.derived.tools, ["cargo", "sccache", "sh"]);
    let c = &job.derived.caches[0];
    assert!(
        c.env.contains(&("RUSTC_WRAPPER".into(), "sccache".into())),
        "{c:?}"
    );
    assert_eq!(c.size_env.as_deref(), Some("SCCACHE_CACHE_SIZE"));
}

// [D] pure: a stage with no network keeps the packages of its image: the preset's `packages` cache, which would be an empty
// folder over them, is mounted only when the stage names it; Gradle's and Maven's then go to one job at a time
#[test]
fn a_packages_cache_is_mounted_only_by_name() {
    for (preset, cache, sharing) in [
        ("cargo", "cargo-home", forseti::Sharing::Shared),
        ("npm", "npm", forseti::Sharing::Shared),
        ("python", "pip", forseti::Sharing::Shared),
        ("gradle", "gradle-home", forseti::Sharing::Locked),
        ("maven", "m2", forseti::Sharing::Locked),
    ] {
        let job = planned(preset, "[\"true\"]", "");
        assert!(job.derived.caches.is_empty(), "{preset}");
        let job = planned(preset, "[\"true\"]", &format!("caches = [\"{cache}\"]"));
        let got: Vec<_> = job
            .derived
            .caches
            .iter()
            .map(|c| (c.name.as_str(), c.sharing))
            .collect();
        assert_eq!(got, [(cache, sharing)], "{preset}");
    }
}
