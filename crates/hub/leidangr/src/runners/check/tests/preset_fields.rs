//! What a job gets from its stage's preset (docs/guide/job-packs.md, "Presets"): the planned jobs of the built-in presets.

mod fresh_only;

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

// [D] pure: what the hub stops the other stages of a check by is in the job: the stage's `compiles` and its preset's
// `compile-errors`; nothing of it is in what a runner gets
#[test]
fn a_stages_compiles_and_its_presets_compile_errors_are_the_jobs() {
    let run = "[\"cargo\", \"build\"]";
    let job = planned("cargo", run, "compiles = \"linux\"");
    assert_eq!(job.compiles, "linux");
    assert_eq!(job.compile_errors, ["drgnx: this tree does not compile"]);
    let without = planned("cargo", run, "");
    assert_eq!(without.compiles, "");
    assert_eq!(without.derived, job.derived);
    assert_eq!(without.stage_id, job.stage_id);
}

// [D] pure: a stage that starts from a build has the script that stops its tool at a compile; one that may build, and the
// build itself, have none
#[test]
fn a_stage_that_may_not_compile_has_its_presets_script() {
    let run = r#"["cargo", "test"]"#;
    let over = |more: &str| {
        let build =
            "[[stage]]\nname = \"b\"\npreset = \"cargo\"\ntoolchain = \"tc\"\nrun = [\"cargo\"]";
        let from = "needs = [\"b\"]\noutputs-from = \"b\"";
        planned("cargo", run, &format!("{from}\n{more}\n{build}")).fresh_only
    };
    let script = vordr::preset::builtin("cargo").unwrap().fresh_only;
    assert!(script.is_some());
    assert_eq!(over(""), script);
    assert_eq!(over("may-build = true"), None);
    assert_eq!(planned("cargo", run, "").fresh_only, None);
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

/// What the placeholders of a preset may stand for on a runner: the caches and outputs of P, its fetch's folders and the
/// artifact `a` that it uses.
fn on_a_runner(p: &vordr::preset::Preset) -> sleipnir::artifact::expand::Ctx {
    let named = |names: Vec<&String>, at: &str| {
        names
            .into_iter()
            .map(|n| (n.clone(), format!("/{at}/{n}")))
            .collect()
    };
    sleipnir::artifact::expand::Ctx {
        src: "/src".into(),
        out: Some("/out".into()),
        prev: Some("/prev".into()),
        outputs: named(p.outputs.iter().map(|o| &o.name).collect(), "o"),
        arts: [("a".to_string(), "/art/a".to_string())].into(),
        caches: named(p.caches.iter().map(|c| &c.name).collect(), "cache"),
        jobs: 2,
        ..Default::default()
    }
}

// [D] pure: a runner expands the placeholders of every command and every variable that a built-in preset gives it: no text
// of the command's own language (JavaScript's `${b}`) reads as a placeholder of ours. The listing of `npm`, `pnpm` and
// `yarn` did, and no stage of theirs with `split = "units"` could start
#[test]
fn a_runner_expands_every_command_and_variable_of_every_preset() {
    use sleipnir::artifact::expand::{expand, expand_env};
    let mut bad = vec![];
    for name in vordr::preset::builtin_names() {
        let p = vordr::preset::builtin(name).unwrap();
        let ctx = on_a_runner(&p);
        // the pack reader writes `{art}` as `{art:NAME}`
        let art = |s: &String| s.replace("{art}", "{art:a}");
        let mut commands: Vec<(&str, Vec<String>)> = vec![];
        let mut vars = p.env.clone();
        vars.extend(p.caches.iter().flat_map(|c| c.env.clone()));
        if let Some(u) = &p.units {
            commands.push(("units", u.command.clone()));
        }
        if let Some(script) = &p.used_report {
            commands.push(("used-report", vec![script.clone()]));
        }
        if let Some(script) = &p.fresh_only {
            commands.push(("fresh-only", vec![script.clone()]));
        }
        if let Some(k) = &p.unit_keys {
            commands.push(("unit-keys executables", k.executables.clone()));
            commands.push(("unit-keys lists", k.lists.iter().cloned().collect()));
        }
        if let Some(t) = &p.trace {
            commands.push(("exec-units", t.exec_units.clone()));
            commands.push(("compile-units", t.compile_units.clone()));
            commands.push(("unit-edges", t.unit_edges.clone()));
        }
        if let Some(f) = &p.fetch {
            commands.extend(f.steps.iter().map(|s| ("steps", s.clone())));
            commands.extend(f.resolve_steps.iter().map(|s| ("resolve-steps", s.clone())));
            let prepare = |s: &Vec<String>| ("prepare", s.iter().map(art).collect());
            commands.extend(f.prepare.iter().map(prepare));
            vars.extend(f.fetch_env.clone());
            vars.extend(f.use_env.iter().map(|(k, v)| (k.clone(), art(v))));
        }
        for (what, argv) in &commands {
            if let Err(e) = expand(argv, &ctx) {
                bad.push(format!("{name} {what}: {}", e.message()));
            }
        }
        if let Err(e) = expand_env(&vars, &ctx) {
            bad.push(format!("{name} variables: {}", e.message()));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// [D] pure: go gets its own template, with the braces of Go: with one pair fewer `go list` prints the template's text, the
// same line for each package, and no package has a name
#[test]
fn a_runner_gives_go_list_its_template() {
    let p = vordr::preset::builtin("go").unwrap();
    let argv =
        sleipnir::artifact::expand::expand(&p.units.clone().unwrap().command, &on_a_runner(&p))
            .unwrap();
    assert_eq!(
        argv,
        ["go", "list", "-f", "{{.ImportPath}} {{.Dir}}", "./..."]
    );
}

// [D] pure: a stage with no network keeps the packages of its image:the preset's `packages` cache, which would be an empty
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
