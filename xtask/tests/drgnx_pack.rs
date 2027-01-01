//! drgnx's own job pack (`.drgnx/jobs.toml`, docs/guide/job-packs.md): it lints clean, it names no machine, and it has a
//! stage for every stage `tooling/drgnx-check.sh` offered.

use vordr::jobs::{FILE, JobPack, load};

const TEXT: &str = include_str!("../../.drgnx/jobs.toml");

fn pack() -> JobPack {
    load(TEXT, FILE).unwrap_or_else(|errs| {
        panic!(
            "{}",
            errs.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
}

/// [D] pure
#[test]
fn drgnx_project_file_lints_clean() {
    let p = pack();
    assert_eq!(p.project, "drgnx");
    // every stage resolves: its defaults, toolchain and caches inlined
    for s in &p.stages {
        p.resolve(&s.name)
            .unwrap_or_else(|e| panic!("stage {}: {e}", s.name));
    }
    for a in &p.artifacts {
        p.resolve(&a.name)
            .unwrap_or_else(|e| panic!("artifact {}: {e}", a.name));
    }
}

/// [D] pure (the manager, 2026-12-15: the proof run ipf3 built about 200 crates twice): the `build` stage is one cargo step
/// over every target, at the `{jobs}` the runner sizes from the stage's runs. A first step of libraries and binaries gave the
/// dependencies other features than the step of every target (resolver 2: dev-dependencies), so the second step built them
/// again (9 minutes of 13); the all-targets step builds the binaries as well, and the test stages start from its result.
#[test]
fn drgnx_build_is_one_cargo_step_over_every_target() {
    let p = pack();
    let run = format!("{:?}", p.resolve("build").unwrap().get("run"));
    assert_eq!(run.matches("\"build\"").count(), 1, "{run}");
    assert!(
        run.contains("\"--all-targets\"") && run.contains("\"{jobs}\""),
        "{run}"
    );
    assert!(!run.contains("--lib") && !run.contains("--bins"), "{run}");
    assert_eq!(p.entry("build").unwrap().outputs_share, "compiled");
}

/// [D] pure: a stage's listing that is a pipe (`cargo metadata` into `jq`) ends with the code of the program that failed: a
/// cargo that fails is a listing that failed, never a listing of no unit.
#[test]
fn a_listing_with_a_pipe_fails_when_its_first_program_does() {
    let p = pack();
    let mut piped = vec![];
    for s in &p.stages {
        let canon = p.resolve(&s.name).unwrap();
        let Some(forseti::Canon::List(words)) = canon.get("units").and_then(|u| u.get("command"))
        else {
            continue;
        };
        let script = words
            .iter()
            .filter_map(|w| match w {
                forseti::Canon::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .find(|w| w.contains(" | jq "));
        if let Some(script) = script {
            assert!(
                script.starts_with("set -o pipefail; "),
                "{}: {script}",
                s.name
            );
            piped.push(s.name.as_str());
        }
    }
    assert_eq!(piped, ["clippy", "build", "nextest"]);
}

/// [D] pure: a stage that claims `keep-going` (a red run records the units that passed) has a program that runs every test
/// after a failure: `nextest.sh` gives nextest `--no-fail-fast`. Only the `nextest` stage may claim it.
#[test]
fn the_stage_that_keeps_going_does_so() {
    let p = pack();
    let claims: Vec<_> = p
        .stages
        .iter()
        .filter(|s| {
            p.resolve(&s.name).unwrap().get("keep-going") == Some(&forseti::Canon::Bool(true))
        })
        .map(|s| s.name.as_str())
        .collect();
    assert!(claims.iter().all(|c| *c == "nextest"), "{claims:?}");
    let run = format!("{:?}", p.resolve("nextest").unwrap().get("run"));
    assert!(run.contains("test/jobs/nextest.sh"), "{run}");
    let script = include_str!("../../test/jobs/nextest.sh");
    assert_eq!(script.matches("cargo nextest run").count(), 1);
    assert!(script.contains(" --no-fail-fast "));
}

/// [D] pure (unit keys, batch 7): the build step and the run step of an output-keyed `nextest` stage are two scripts. The
/// build step only builds the test programs (no test runs, no trace tables); the run step runs nextest from the binary
/// list and the metadata that the preset's `executables` command writes, and builds nothing; the files it reads are the
/// ones the preset's command writes.
#[test]
fn the_nextest_stage_has_a_build_step() {
    let build = include_str!("../../test/jobs/nextest-build.sh");
    let run = include_str!("../../test/jobs/nextest-run.sh");
    assert!(build.contains("cargo test --no-run --workspace"), "{build}");
    assert!(
        !build.contains("nextest run"),
        "the build step runs no test: {build}"
    );
    assert!(run.contains("--binaries-metadata"), "{run}");
    assert!(run.contains("--cargo-metadata"), "{run}");
    // nextest refuses `--workspace` with a binary list
    assert!(
        !run.lines()
            .any(|l| !l.starts_with('#') && l.contains("--workspace")),
        "{run}"
    );
    assert!(
        !run.contains("--no-run") && !run.contains("cargo test"),
        "the run step builds nothing: {run}"
    );
    assert!(!run.contains("--test-threads"), "{run}");
    assert!(run.contains("test/packs/hub-grammars.sh"), "{run}");
    // the lists it reads are the ones the cargo preset's `executables` command writes
    let preset = vordr::preset::builtin("cargo").expect("the cargo preset");
    let words = format!(
        "{:?}",
        preset.unit_keys.expect("its [unit-keys]").executables
    );
    for file in ["binaries.json", "cargo-metadata.json"] {
        assert!(
            words.contains(file),
            "{file} is not written by the preset: {words}"
        );
        assert!(
            run.contains(file),
            "{file} is not read by the run step: {run}"
        );
    }
}

/// [D] pure (audit 2026-12-18, B6): a stage with `trace = true` writes the trace tables: its program is `nextest.sh`, which
/// ends with `trace-tables.sh`. A stage without tables (the conformance shards: one `domr` process serves every group)
/// never records, pays the tracer's cost and cannot be green.
#[test]
fn the_pack_traces_no_stage_that_writes_no_tables() {
    let p = pack();
    for s in &p.stages {
        let r = p.resolve(&s.name).unwrap();
        if format!("{:?}", r.get("trace")).contains("true") {
            let run = format!("{:?}", r.get("run"));
            assert!(
                run.contains("test/jobs/nextest.sh"),
                "stage {} is traced but its program does not write the trace tables: {run}",
                s.name
            );
        }
    }
    let script = include_str!("../../test/jobs/nextest.sh");
    assert!(script.contains("test/jobs/trace-tables.sh"), "{script}");
}

/// [D] pure (runners batch 2, the manager 2026-11-28; the proof run 10e, 2026-12-13; F2, 2026-12-16): the heavy stages
/// write no memory ceiling (it is automatic: the machine's room, and the key's measured history), and no CPU bound: no
/// `cores`, and nextest has no fixed `--test-threads` (the 2026-12-21 utilization audit, M4: a job has no CPU cap).
#[test]
fn drgnx_heavy_stages_take_the_desktops_limits() {
    let p = pack();
    for name in ["clippy", "build", "nextest"] {
        let r = p.resolve(name).unwrap();
        assert!(r.get("mem").is_none(), "{name}");
        assert!(r.get("cores").is_none(), "{name}");
    }
    // the stage's program is the script, which holds the run step's flags
    let words = format!("{:?}", p.resolve("nextest").unwrap().get("run"));
    assert!(words.contains("test/jobs/nextest.sh"), "{words}");
    let run = include_str!("../../test/jobs/nextest.sh");
    assert!(
        !run.contains("--test-threads"),
        "nextest: a fixed thread count in {run}"
    );
}

/// [D] pure: the file is public, so it holds no machine's name, no path of a home folder and no address
#[test]
fn the_public_project_file_names_no_machine() {
    for bad in [
        "/home/",
        "/Users/",
        "desktop",
        "laptop",
        "tailscale",
        ".ts.net",
        "machine =",
        "192.168.",
        "ssh ",
    ] {
        assert!(!TEXT.contains(bad), "the public pack mentions {bad:?}");
    }
    // the timing stage asks for its island by placeholder: the hub fills in whichever cores the runner's island has
    assert!(TEXT.contains("{island}"));
}

/// [D] pure: what `tooling/drgnx-check.sh` offered each has its stage here; the stages that wrote into the worktree
/// (`fix`, `lock`, `schema`, `xtask-bin`, `scenes`) work in a private copy, and what they make comes
/// back through the runner's returned data (the next test)
#[test]
fn every_drgnx_check_stage_has_a_stage() {
    let p = pack();
    for stage in [
        "fmt",
        "clippy",
        "build",
        "check",
        "nextest",
        "doctest",
        "deny",
        "xtask",
        "measure",
        "workspaces",
        "fix",
        "lock",
        "schema",
        "scenes",
        "xtask-bin",
    ] {
        assert!(p.entry(stage).is_some(), "no stage `{stage}`");
    }
    let quick = p.pipelines.iter().find(|x| x.name == "quick").unwrap();
    assert_eq!(quick.stages, ["fmt", "clippy", "build"]);
    assert!(p.pipelines.iter().any(|x| x.name == "full"));
    // the nextest stage selects rows and units with args templates (one nextest filterset an item) and reads JUnit
    let n = p.entry("nextest").unwrap();
    assert_eq!(
        n.select.as_deref(),
        Some(
            "args:--filterset={?expr:{expr}:?}{?class:binary_id(={class}) & :?}{?test:test(={test}):?}"
        )
    );
    assert_eq!(n.parser.as_deref(), Some("junit"));
    assert_eq!(n.class, vordr::jobs::Class::IoHeavy);
    // the toolchain is an image artifact of the pack, whose key follows the container build's inputs
    let t = p.toolchains.iter().find(|t| t.name == "ci-rust").unwrap();
    assert_eq!(
        t.image,
        vordr::jobs::ImageSrc::Artifact("ci-rust-image".into())
    );
    // the image's inputs: the system packages, mise and its tools file and lock (the one place that names each version),
    // and no `rust-version` file or Fedora Rust any more
    let inputs = &p.entry("ci-rust-image").unwrap().inputs;
    for want in [
        "rust-packages.sh",
        "mise.sh",
        "mise-tools.sh",
        "mise.toml",
        "mise.lock",
    ] {
        assert!(
            inputs.iter().any(|i| i.ends_with(want)),
            "ci-rust-image does not name {want}"
        );
    }
    // nidhogg is retired: the image neither copies nor downloads it (its download stalled the switch proof of 2026-12-07)
    for gone in ["rust-version", "zig.sh", "nidhogg.sh"] {
        assert!(
            !inputs.iter().any(|i| i.ends_with(gone)),
            "ci-rust-image still names {gone}"
        );
    }
}

/// [D] pure (the flip has no shim: `ratatoskr jobs check` is the one way): each write-back stage says what comes back. The
/// ones that rewrite files name the globs of those files in `writes`; the ones that make files name them in `outputs`
/// (never under `target/`, which a runner never returns); `fix` and `scenes` take rows (`fix=RULE`, `scenes=NAME`); none
/// of them is in the gate or in a pipeline (they change the tree, so a gate or a plain run never starts them).
#[test]
fn the_write_back_stages_say_what_comes_back() {
    let p = pack();
    let canon = |stage: &str, key: &str| format!("{:?}", p.resolve(stage).unwrap().get(key));
    for (stage, writes) in [
        ("fix", "**/*.rs"),
        ("lock", "Cargo.lock"),
        ("schema", "crates/hub/vitni/schema/**"),
        ("schema", "crates/hub/norn/schema/**"),
    ] {
        let w = canon(stage, "writes");
        assert!(w.contains(writes), "{stage}: writes {w}");
    }
    assert!(canon("lock", "writes").contains("**/Cargo.lock"));
    for (stage, outputs) in [
        ("fix", "fix-report.json"),
        ("scenes", "scene-out/"),
        ("xtask-bin", "xtask-out/"),
        ("probe-bin", "probe-out/"),
    ] {
        let o = canon(stage, "outputs");
        assert!(o.contains(outputs), "{stage}: outputs {o}");
        assert!(!o.contains("target/"), "{stage}: outputs {o}");
    }
    for stage in ["fix", "scenes"] {
        let e = p.entry(stage).unwrap();
        assert!(
            e.select.as_deref().is_some_and(|s| s.starts_with("args:")),
            "{stage} takes rows"
        );
    }
    // `lock` writes a stale lock: its crates come from the resolving fetch; every other stage reads the locked one
    let uses = |s: &str| {
        p.entry(s)
            .unwrap()
            .uses
            .iter()
            .map(|u| u.artifact.clone())
            .collect::<Vec<_>>()
    };
    assert!(
        uses("lock").contains(&"deps-cargo-resolve".to_string())
            && !uses("lock").contains(&"deps-cargo".to_string()),
        "{:?}",
        uses("lock")
    );
    for stage in ["fix", "schema", "scenes", "xtask-bin", "nextest"] {
        assert!(
            uses(stage).contains(&"deps-cargo".to_string()),
            "{stage}: {:?}",
            uses(stage)
        );
    }
    let gate = p.gate.as_ref().unwrap();
    for stage in ["fix", "lock", "schema", "scenes", "xtask-bin", "probe-bin"] {
        assert!(
            !gate.stages.iter().any(|s| s == stage),
            "{stage} is in the gate"
        );
        assert!(
            !p.pipelines
                .iter()
                .any(|x| x.stages.iter().any(|s| s == stage)),
            "{stage} is in a pipeline"
        );
    }
}

/// Whether a Rust source under DIR calls `schema_tests!`: its crate then owns a store file.
fn schema_owners(b: &saman::Blocking, dir: &std::path::Path) -> bool {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            return e.file_name() != "target" && schema_owners(b, &p);
        }
        p.extension().is_some_and(|x| x == "rs")
            && eitri::fs::read_to_string(b, &p).is_ok_and(|t| {
                t.lines()
                    .any(|l| l.trim_start().starts_with("urdr::schema_tests!("))
            })
    })
}

/// [D] pure: the `schema` stage writes the dumps of every store: each crate that has `schema_tests!` is a package of its
/// command and its `schema/` folder is in `writes`, and no other crate is. Catches: a new store whose dump somebody must
/// then write by hand.
#[test]
fn the_schema_stage_writes_the_dumps_of_every_store() {
    let hub = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/hub");
    let mut owners: Vec<String> = saman::entry(|b| {
        eitri::fs::read_dir(b, &hub)
            .unwrap()
            .flatten()
            .filter(|e| schema_owners(b, &e.path()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    })
    .unwrap();
    owners.sort_unstable();
    assert!(owners.len() >= 7, "the scan found {owners:?}");
    let p = pack();
    let schema = p.resolve("schema").unwrap();
    let run = strs(&schema, "run");
    let mut packages: Vec<String> = run
        .windows(2)
        .filter(|w| w[0] == "-p")
        .map(|w| w[1].clone())
        .collect();
    packages.sort_unstable();
    assert_eq!(packages, owners);
    let mut writes = strs(&schema, "writes");
    writes.sort_unstable();
    let folders: Vec<String> = owners
        .iter()
        .map(|o| format!("crates/hub/{o}/schema/**"))
        .collect();
    assert_eq!(writes, folders);
}

/// [D] pure: the `scenes` stage gets the pack-built grammars, as the first word of its script and before the rows, so a
/// picture has the colours of its text; it stops when the script gives none. Catches: pictures with no colours that nobody
/// sees as a fault.
#[test]
fn the_scenes_stage_draws_with_the_grammars() {
    let p = pack();
    let e = p.entry("scenes").unwrap();
    assert!(e.uses.iter().any(|u| u.artifact == "hub-grammars"));
    let run = strs(&p.resolve("scenes").unwrap(), "run");
    // the resolved command has the pack's own words first: the script and its arguments are the end of it
    let (head, args) = run.split_at(run.len() - 3);
    assert_eq!(args, ["sh", "{art:hub-grammars}", "{rows}"]);
    let [.., flag, script] = head else {
        panic!("no script: {run:?}");
    };
    assert_eq!(flag, "-c");
    assert!(script.contains("g=$1; shift; eval"), "{script}");
    assert!(script.contains("[ -n \"$DRGNX_PACK_LOCK\" ]"), "{script}");
}

/// [D] pure: the `full` pipeline names every stage that a full run of `tooling/drgnx-check.sh` has. The shell has no
/// machine-readable stage table, so the list is fixed here: its `registry`, `ship` and `workflows` stages were missing
/// from the pack (the switch's proof 10).
#[test]
fn the_full_pipeline_has_every_stage_of_the_checks_full_run() {
    let p = pack();
    let full = p.pipelines.iter().find(|x| x.name == "full").unwrap();
    for stage in [
        "fmt",
        "clippy",
        "build",
        "nextest",
        "conformance-1",
        "conformance-2",
        "conformance-3",
        "doctest",
        "deny",
        "xtask",
        "bundle",
        "registry",
        "ship",
        "workflows",
    ] {
        assert!(p.entry(stage).is_some(), "no stage `{stage}`");
        assert!(
            full.stages.iter().any(|s| s == stage),
            "`full` lacks `{stage}`: {:?}",
            full.stages
        );
    }
    // and every stage of the gate: a green `full` leaves nothing for the gate to find
    for stage in &p.gate.as_ref().unwrap().stages {
        assert!(
            full.stages.contains(stage),
            "`full` lacks the gate's `{stage}`"
        );
    }
}

/// [D] pure (pack fetch Task 11): the stages that build read their crates from one `deps-cargo` fetch (made by `deps = true`,
/// one for all of them), the advisory data and the models are fetches too, and no stage but `fmt` keeps cargo's registry
/// cache.
#[test]
fn drgnx_fetches_its_crates_advisory_data_models_and_grammar_sources() {
    let p = pack();
    let fetch = p.entry("deps-cargo").expect("deps = true makes deps-cargo");
    assert_eq!(fetch.kind.as_deref(), Some("fetch"));
    assert_eq!(fetch.toolchain.as_deref(), Some("ci-rust"));
    assert!(fetch.hosts.iter().any(|h| h == "index.crates.io:443"));
    for name in [
        "clippy",
        "build",
        "nextest",
        "doctest",
        "deny",
        "xtask",
        "measure",
        // the shards run the build stage's cargo command in a view of its folder (it compiles nothing there), and the
        // plugin fixtures' build reads the fixtures' own crates
        "conformance-1",
        "conformance-2",
        "conformance-3",
    ] {
        let s = p.entry(name).unwrap();
        assert!(
            s.uses.iter().any(|u| u.artifact == "deps-cargo"),
            "{name} does not use deps-cargo"
        );
        assert!(
            !s.caches.iter().any(|c| c == "cargo-home"),
            "{name} keeps the registry cache"
        );
        assert!(s.hosts.is_empty(), "{name} has a network");
    }
    assert!(
        p.entry("fmt")
            .unwrap()
            .caches
            .iter()
            .any(|c| c == "cargo-home")
    );
    // the models are a `files` fetch of the list the hrafn-embed test keeps equal to its table
    let models = p.entry("test-models").unwrap();
    assert_eq!(models.kind.as_deref(), Some("fetch"));
    assert_eq!(models.preset.as_deref(), Some("files"));
    assert_eq!(models.pins, [".github/ci/models.files"]);
    // the advisory data is fresh for the day the gate counts a `deny` record
    let deny = p.entry("deny-data").unwrap();
    assert_eq!(deny.pinned.as_deref(), Some("none"));
    assert_eq!(deny.refresh.as_deref(), Some("24h"));
    // no entry that reaches a network is a stage
    for s in &p.stages {
        assert!(s.hosts.is_empty(), "stage {} has a network", s.name);
    }
    // the grammars are built from the fetched sources
    let g = p.entry("hub-grammars").unwrap();
    for a in ["grammar-sources", "deps-cargo"] {
        assert!(g.uses.iter().any(|u| u.artifact == a), "hub-grammars: {a}");
    }
}

/// The script of an entry's one `sh -c` step (the words after `-c`).
fn step_script(p: &JobPack, entry: &str) -> String {
    let steps = p.resolve(entry).unwrap().get("steps").cloned();
    let Some(forseti::Canon::List(all)) = steps else {
        panic!("{entry}: no steps");
    };
    let Some(forseti::Canon::List(words)) = all.first() else {
        panic!("{entry}: a step is a list of words");
    };
    match words.get(2) {
        Some(forseti::Canon::Str(s)) => s.clone(),
        other => panic!("{entry}: no script in {other:?}"),
    }
}

/// [D] pure: the `deny-data` step runs in a fetch job's tree, which holds only `deny.toml`, so `cargo deny` finds no
/// `Cargo.toml` there ("the directory /work doesn't contain a Cargo.toml file": the switch proof of 2026-12-07, where the
/// `deny` stage ended "infra: needed job failed"). The step must write a manifest of its own, name it with `--manifest-path`,
/// and take it away again, so `advisory-dbs` is all that `{out}` keeps.
#[test]
fn the_deny_data_step_names_its_own_manifest_and_removes_it() {
    let script = step_script(&pack(), "deny-data");
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("no {needle:?} in {script}"))
    };
    let (made, used, gone) = (
        at("/Cargo.toml"),
        at("cargo deny --manifest-path"),
        script.rfind("rm -r").expect("the stub is removed"),
    );
    assert!(
        made < used,
        "the manifest is written before cargo deny reads it: {script}"
    );
    assert!(used < gone, "and removed after: {script}");
    assert!(
        script.contains("--manifest-path \"$0/stub/Cargo.toml\""),
        "{script}"
    );
}

const RUST_IMAGE: &str = include_str!("../../test/container/Containerfile.rust");

/// [D] pure: the Rust image recipe names no Nidhogg (retired): no `nidhogg.sh` COPY or RUN, no `DRGNX_EMACS`.
#[test]
fn the_rust_image_recipe_downloads_no_nidhogg() {
    assert!(
        !RUST_IMAGE
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.to_lowercase().contains("nidhogg") || l.contains("DRGNX_EMACS")),
        "{RUST_IMAGE}"
    );
}

const RUST_PACKAGES: &str = include_str!("../../test/container/rust-packages.sh");
const MISE_TOOLS: &str = include_str!("../../test/container/mise-tools.sh");

/// [D] pure: the image's package step uses the runner's package cache (the folder the build mounts at
/// `/var/cache/drgnx-build`, kept between builds) for dnf, keeps the downloaded packages there, downloads many at once (each
/// request waits 1 to 2 s for the first byte on the desktop's link), and does not clean the cache out.
#[test]
fn the_rust_image_packages_use_the_runners_cache_and_download_in_parallel() {
    let code: Vec<&str> = RUST_PACKAGES
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect();
    let text = code.join("\n");
    for want in [
        "cachedir=/var/cache/drgnx-build/dnf",
        "keepcache=1",
        "max_parallel_downloads=20",
        "fastestmirror=1",
    ] {
        assert!(
            text.contains(want),
            "rust-packages.sh lacks {want}:\n{text}"
        );
    }
    // `dnf clean all` would empty the cache: it runs only where there is none
    let guard = text.find("[ ! -d /var/cache/drgnx-build ]");
    let clean = text.find("dnf clean all");
    assert!(
        guard.is_some() && clean.is_some() && guard < clean,
        "`dnf clean all` is not guarded:\n{text}"
    );
}

/// [D] pure: mise's downloads (Zig, the tools) go to the runner's package cache too (a link at its `downloads` folder),
/// and the image's build step holds the cache's lock while it uses it, so two builds on one cache wait for each other
/// (one lock of ours, whatever locks dnf and mise take inside their own containers).
#[test]
fn the_rust_image_keeps_mise_downloads_in_the_cache_and_locks_it() {
    let tools: String = MISE_TOOLS
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        tools.contains("/var/cache/drgnx-build/mise") && tools.contains("ln -s"),
        "{tools}"
    );
    let recipe: String = RUST_IMAGE
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        recipe.contains("flock /var/cache/drgnx-build/lock"),
        "the recipe takes no lock:\n{recipe}"
    );
    // a build with no cache folder (CI's own image build) runs the same steps unlocked
    assert!(recipe.contains("[ -d /var/cache/drgnx-build ]"), "{recipe}");
}

/// [D] pure: every `curl` of the scripts the pack runs (the image's `mise.sh`, the `ghostty-vt-tarballs` fetch) has a connect
/// timeout and a total time limit, so a stalled link fails with a reason instead of hanging a job (the image build of the
/// switch proof of 2026-12-07 sat 14 minutes in one download).
#[test]
fn every_curl_of_the_packs_scripts_has_time_limits() {
    let scripts = [
        ("mise.sh", include_str!("../../test/container/mise.sh")),
        (
            "fetch.sh",
            include_str!("../../crates/hub/ghostty-vt-sys/fetch.sh"),
        ),
    ];
    for (name, text) in scripts {
        let curls: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#') && l.contains("curl -"))
            .collect();
        assert!(!curls.is_empty(), "{name} has no curl: the test is stale");
        for l in curls {
            assert!(
                l.contains("--max-time") && l.contains("--connect-timeout"),
                "{name}: no time limits in `{l}`"
            );
        }
    }
}

/// [D] pure: the conformance runner writes no JUnit report, and it prints one line per row (`PASS group/name`,
/// `FAIL group/name: why`, `SKIP group/name (why)`): the `conformance` shards read those lines with one `regex:` parser, so
/// the check counts their rows exactly (the stage takes the `cargo` preset for its build, whose report is nextest's
/// file, which the shard never writes; the pattern is the stage's own, the runner knows no row format).
#[test]
fn the_conformance_shards_read_the_runners_row_lines_with_a_regex_parser() {
    let p = pack();
    let first = p.entry(SHARDS[0]).unwrap().parser.clone().unwrap();
    assert!(first.starts_with("regex:"), "{first}");
    for needle in ["(?P<verdict>", "(?P<name>", "PASS", "FAIL", "SKIP"] {
        assert!(first.contains(needle), "{needle} not in {first}");
    }
    for shard in SHARDS {
        assert_eq!(
            p.entry(shard).unwrap().parser.as_deref(),
            Some(first.as_str()),
            "{shard}"
        );
    }
}

/// The conformance shards, in the order of the share `K/3` each one takes.
const SHARDS: [&str; 3] = ["conformance-1", "conformance-2", "conformance-3"];

/// [D] pure (the manager, 2026-12-15: the warm conformance stage was the critical path, nine minutes of rows one after
/// another): the conformance rows run in three shards. The three entries are one entry: they differ in their name and in the
/// share (`CONFORMANCE_SHARD`, `K/3`) their command takes to `domr --shard K/3 --timings test/conformance/timings.json`, so
/// no shard can drift from another, and each row is in exactly one shard (a run of the whole suite gives no selection, and
/// a shard with no `--shard` ran every row: the gate of 2026-12-19 ran 798 rows three times). The pipeline `conformance`
/// runs all three, the gate needs each, and each shard starts from build's result (`outputs-from`), as nextest does.
#[test]
fn the_conformance_rows_run_in_three_shards_that_are_one_entry() {
    let p = pack();
    let text = |name: &str, k: usize| {
        let mut canon = format!("{:?}", p.resolve(name).unwrap());
        canon = canon.replace(name, "SHARD");
        canon.replace(&format!("\"{k}/3\""), "\"N/3\"")
    };
    let first = text(SHARDS[0], 1);
    assert!(first.contains("\"N/3\""), "no shard share in {first}");
    // the shard runs its script, which gives domr the share (`CONFORMANCE_SHARD`) and the timings
    assert!(
        first.contains("test/jobs/conformance.sh") && first.contains("CONFORMANCE_SHARD"),
        "the shard does not run its script with its share: {first}"
    );
    let script = include_str!("../../test/jobs/conformance.sh");
    for flag in [
        "--shard \"$CONFORMANCE_SHARD\"",
        "--timings",
        "test/conformance/timings.json",
    ] {
        assert!(
            script.contains(flag),
            "no {flag} in test/jobs/conformance.sh"
        );
    }
    assert!(
        !first.contains("units") && !first.contains("split"),
        "a shard split into units runs every row when no unit is selected: {first}"
    );
    for (i, shard) in SHARDS.iter().enumerate() {
        assert_eq!(
            text(shard, i + 1),
            first,
            "{shard} differs from {}",
            SHARDS[0]
        );
        let e = p.entry(shard).unwrap();
        assert_eq!(e.needs, ["build"], "{shard}");
        assert!(e.split.is_none(), "{shard} is split into units");
    }
    assert!(p.entry("conformance").is_none(), "the word is a pipeline");
    let word = p
        .pipelines
        .iter()
        .find(|x| x.name == "conformance")
        .unwrap();
    assert_eq!(word.stages, SHARDS);
    let gate = p.gate.as_ref().unwrap();
    for shard in SHARDS {
        assert!(
            gate.stages.iter().any(|s| s == shard),
            "the gate lacks {shard}"
        );
    }
}

/// The conformance shards' program (`test/jobs/conformance.sh`, which each shard's `run` names).
const CONFORMANCE_SH: &str = include_str!("../../test/jobs/conformance.sh");

/// [D] pure (held-inputs findings 2026-12-20: the artifact `conformance-bin` compiled the workspace a second time, about
/// 330 s and 11 GB for each tree, and the shards waited for it up to 996 s in a gate; proof run ipf6: shards that ran
/// `cargo build` from another pooled folder compiled the hub three times at once): the shards run the binaries that the
/// `build` stage of their check built, over its result (`outputs-from = "build"`). The shard's program runs `build`'s own
/// cargo command first, which compiles no unit there; it counts the units that were not fresh and prints the count. No
/// artifact builds the binaries any more.
#[test]
fn the_conformance_shards_run_the_build_stages_binaries_over_its_result() {
    let p = pack();
    assert!(
        p.entry("conformance-bin").is_none(),
        "the artifact conformance-bin is a second compile of the workspace"
    );
    for shard in SHARDS {
        let e = p.entry(shard).unwrap();
        let run = format!("{:?}", p.resolve(shard).unwrap().get("run"));
        assert!(
            run.contains("test/jobs/conformance.sh"),
            "{shard} does not run the shard program: {run}"
        );
        assert!(
            !e.uses.iter().any(|u| u.artifact == "conformance-bin"),
            "{shard} uses conformance-bin: {:?}",
            e.uses
        );
        assert_eq!(e.outputs_from.as_deref(), Some("build"), "{shard}");
    }
    let code: String = CONFORMANCE_SH
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for want in [
        // build's own command: over this tree's build it compiles nothing
        "cargo build --workspace --all-targets",
        // the units that were not fresh are counted and said
        ".fresh == false",
        "not fresh",
        // the fixtures that the `hooks/*` rows install
        "--features ratatoskr/test-hooks,ferja/test-hooks,brokkr/test-support --test host",
        // the rows run from the folder the cargo command used
        "debug/domr",
        "debug/drgnx",
        "--shard \"$CONFORMANCE_SHARD\"",
        "--timings test/conformance/timings.json",
        "--require-all",
    ] {
        assert!(
            code.contains(want),
            "conformance.sh lacks {want:?}:\n{code}"
        );
    }
    let built = code.find("cargo build").unwrap();
    let rows = code.find("debug/domr").unwrap();
    assert!(
        built < rows,
        "the rows start before the cargo command:\n{code}"
    );
}

/// [D] pure (pack fetch Task 11): `.gitlinks` is the `name`, `repo` and `commit` of every grammar of the built-in packs,
/// line for line (PATH is `NAME/COMMIT`, as `packs sync --sources` reads it), so a pin change that skips it fails here.
#[test]
fn gitlinks_equal_the_packs_grammar_pins() {
    let packs = [
        include_str!("../../packs/c/pack.toml"),
        include_str!("../../packs/cpp/pack.toml"),
        include_str!("../../packs/csharp/pack.toml"),
        include_str!("../../packs/elisp/pack.toml"),
        include_str!("../../packs/dart/pack.toml"),
        include_str!("../../packs/luau/pack.toml"),
        include_str!("../../packs/go/pack.toml"),
        include_str!("../../packs/java/pack.toml"),
        include_str!("../../packs/javascript/pack.toml"),
        include_str!("../../packs/json/pack.toml"),
        include_str!("../../packs/markdown/pack.toml"),
        include_str!("../../packs/dockerfile/pack.toml"),
        include_str!("../../packs/toml/pack.toml"),
        include_str!("../../packs/yaml/pack.toml"),
        include_str!("../../packs/python/pack.toml"),
        include_str!("../../packs/rust/pack.toml"),
        include_str!("../../packs/shell/pack.toml"),
        include_str!("../../packs/tsx/pack.toml"),
        include_str!("../../packs/typescript/pack.toml"),
    ];
    let mut want: Vec<String> = vec![];
    for text in packs {
        let pack: toml::Table = toml::from_str(text).unwrap();
        let grammars = pack.get("grammars").and_then(toml::Value::as_array);
        for g in grammars.into_iter().flatten() {
            let field = |key: &str| g.get(key).and_then(toml::Value::as_str);
            // a grammar another pack owns (`from_pack`) has no pin of its own
            let (Some(name), Some(repo), Some(commit)) =
                (field("name"), field("repo"), field("commit"))
            else {
                continue;
            };
            want.push(format!("{name}/{commit} {repo} {commit}"));
        }
    }
    want.sort();
    let mut have: Vec<String> = include_str!("../../.gitlinks")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    have.sort();
    assert_eq!(have, want);
}

/// [D] pure: drgnx's `[gate]` is `tooling/drgnx-green.sh`'s list: the shell asks for `fmt clippy build nextest offline
/// ship conformance deny workflows`, and `deny` counts for 24 hours. The shell's `offline` stage is one test
/// (`ghostty-vt-sys` `builds_offline`) that its `nextest` left out; this file's `nextest` stage runs it, so the gate's
/// `nextest` covers it. `xtask` is the shell gate's standards scan (`cargo xtask standards`). `workspaces` is this file's
/// own: no other gate stage compiles the workspaces of their own (the fuzz targets, the plugin fixtures).
#[test]
fn drgnx_gate_lists_drgnx_greens_stages_and_workspaces() {
    let p = pack();
    let gate = p.gate.as_ref().expect("drgnx's file has a [gate]");
    let mut names: Vec<&str> = gate.stages.iter().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "build",
            "clippy",
            "clippy-macos",
            "conformance-1",
            "conformance-2",
            "conformance-3",
            "deny",
            "fmt",
            "nextest",
            "packs-check",
            "ship",
            "workflows",
            "workspaces",
            "xtask"
        ]
    );
    assert_eq!(gate.max_age, [("deny".to_string(), 24 * 3600)]);
}

/// [D] pure (R1, the user, 2026-12-14: no slot scripts; "build only needed targets"): `ratatoskr update --commit C` builds
/// the hub and the runner bundles of the architectures in use with the runners' `install-bundle` stage, whose output
/// folder is what `update --from` takes. The stage names no architecture: its rows are the ones the update asks for
/// (`install-bundle=x86_64,aarch64`), each one `--arch=ARCH` for the script. It is no gate stage and no pipeline's: only an
/// update runs it.
#[test]
fn drgnx_has_an_install_stage_for_the_update() {
    let p = pack();
    let e = p
        .entry("install-bundle")
        .expect("the pack has an `install-bundle` stage");
    assert_eq!(e.outputs, ["install-build/"]);
    let run = format!("{:?}", p.resolve("install-bundle").unwrap().get("run"));
    for needle in [
        "xtask/runner-bundle.sh",
        "--install install-build",
        "{rows}",
    ] {
        assert!(run.contains(needle), "no {needle:?} in {run}");
    }
    assert!(
        !run.contains("x86_64") && !run.contains("aarch64"),
        "the stage names an architecture: {run}"
    );
    assert_eq!(
        format!("{:?}", p.resolve("install-bundle").unwrap().get("select")),
        "Some(Str(\"args:--arch={name}\"))"
    );
    assert!(
        !p.gate
            .as_ref()
            .is_some_and(|g| g.stages.iter().any(|s| s == "install-bundle"))
    );
    assert!(
        !p.pipelines
            .iter()
            .any(|pl| pl.stages.iter().any(|s| s == "install-bundle"))
    );
}

/// The path dependencies of the manifest at ROOT/DIR/Cargo.toml (normal and build dependencies, as `cargo build -p`
/// compiles them), as folders relative to ROOT, and theirs in turn; the workspace's own table names the path of a
/// `x.workspace = true` entry.
fn path_closure(
    b: &saman::Blocking,
    root: &std::path::Path,
    dir: &str,
) -> std::collections::BTreeSet<String> {
    let read = |d: &str| -> toml_edit::DocumentMut {
        eitri::fs::read_to_string(b, root.join(d).join("Cargo.toml"))
            .unwrap_or_else(|e| panic!("{d}/Cargo.toml: {e}"))
            .parse()
            .unwrap()
    };
    let top = read(".");
    let mut seen = std::collections::BTreeSet::new();
    let mut todo = vec![dir.to_string()];
    while let Some(d) = todo.pop() {
        if !seen.insert(d.clone()) {
            continue;
        }
        let m = read(&d);
        for table in ["dependencies", "build-dependencies"] {
            let Some(t) = m.get(table).and_then(|t| t.as_table_like()) else {
                continue;
            };
            for (name, v) in t.iter() {
                let own = v.get("path").and_then(|p| p.as_str());
                let via = v.get("workspace").and_then(|w| w.as_bool()) == Some(true);
                // a path of the member's own manifest is relative to the member; the workspace table's is to the root
                let path = match (own, via) {
                    (Some(p), _) => Some(std::path::Path::new(&d).join(p)),
                    (None, true) => top["workspace"]["dependencies"]
                        .get(name)
                        .and_then(|w| w.get("path"))
                        .and_then(|p| p.as_str())
                        .map(std::path::PathBuf::from),
                    _ => None,
                };
                if let Some(abs) = path {
                    let mut parts: Vec<String> = vec![];
                    for c in abs.components() {
                        match c.as_os_str().to_str().unwrap() {
                            "." => {}
                            ".." => {
                                parts.pop();
                            }
                            s => parts.push(s.to_string()),
                        }
                    }
                    todo.push(parts.join("/"));
                }
            }
        }
    }
    seen
}

/// [D] pure (R2, the user, 2026-12-14): the `xtask-bin` stage is keyed by what its binary is built from: xtask and every
/// path crate it depends on (the closure of its manifest), the workspace manifest and lock, and the Rust version. A pass
/// at one key gives its output to `ratatoskr jobs output WORKTREE xtask-bin`, so an input that is missing here is a stale
/// binary run by the commit hook.
#[test]
fn drgnx_xtask_bin_is_keyed_by_its_whole_dependency_closure() {
    let p = pack();
    let e = p.entry("xtask-bin").expect("xtask-bin");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    saman::entry(|b| {
        let closure = path_closure(b, &root, "xtask");
        assert!(closure.len() > 3, "the closure is read: {closure:?}");
        for dir in &closure {
            let glob = format!("{dir}/**");
            assert!(
                e.inputs.contains(&glob),
                "xtask depends on {dir}: `inputs` has no {glob:?}: {:?}",
                e.inputs
            );
        }
        for f in ["Cargo.toml", "Cargo.lock", ".cargo/**"] {
            assert!(e.inputs.iter().any(|i| i == f), "no {f} in {:?}", e.inputs);
        }
    })
    .unwrap();
}

/// [D] pure (the user, 2026-12-14: "the job runs are taking too long just because of cache hit issues"): the stages that
/// build the workspace in the dev profile build ONE variant of each crate: the same debug setting, the same incremental
/// setting, the same cargo features and the fingerprint log that tells why a unit was dirty. Two variants of a crate in one
/// folder are two builds, and two compiler-cache keys for one compile (conformance hit 49 % of its compiles, build 86 %).
#[test]
fn drgnx_dev_stages_build_one_variant_of_each_crate() {
    let p = pack();
    for name in [
        "clippy",
        "build",
        "check",
        "nextest",
        "doctest",
        "conformance-1",
        "conformance-2",
        "conformance-3",
        "xtask",
    ] {
        let r = p.resolve(name).unwrap();
        let env = format!("{:?}", r.get("env"));
        // (an artifact's command is its `steps`)
        let run = format!("{:?}", r.get("run").or_else(|| r.get("steps")));
        for want in [
            "CARGO_PROFILE_DEV_DEBUG",
            "line-tables-only",
            "CARGO_INCREMENTAL",
        ] {
            assert!(env.contains(want), "{name}: no {want} in env {env}");
        }
        // the stages that compile say why a unit was dirty (the stages that run tests do not: a test that runs cargo reads
        // its output)
        if !["nextest", "xtask"].contains(&name) {
            assert!(
                env.contains("CARGO_LOG")
                    && env.contains("cargo::core::compiler::fingerprint=debug"),
                "{name}: no fingerprint log in env {env}"
            );
        }
        // every `--features` of a stage that has one is the same
        for (i, _) in run.match_indices("--features") {
            let after = &run[i + "--features".len()..];
            // (the next word, in the debug text of the list or of a shell line)
            let next: String = after.chars().take(48).collect();
            assert!(
                next.contains("ratatoskr/test-hooks,ferja/test-hooks"),
                "{name}: features differ: {run}"
            );
        }
    }
    // the conformance shards run cargo with features: they name the same ones as the others
    let run = format!("{:?}", p.resolve("conformance-1").unwrap().get("run"));
    assert!(run.contains("ferja/test-hooks"), "conformance: {run}");
    // the one type-check (the user, 2026-12-15: "the typecheck hould be the same on all runners"): clippy checks every
    // feature, and the local tools read this line, so no machine checks a smaller set
    let run = format!("{:?}", p.resolve("clippy").unwrap().get("run"));
    assert!(
        run.contains("--all-features") && !run.contains("\"--features\""),
        "clippy: not every feature: {run}"
    );
}

/// [D] pure (the user, 2026-12-14: "set debug false for dependencies"): the workspace's dev profile gives no debug
/// information to the crates that are not its members (a package override wins over the stages' `CARGO_PROFILE_DEV_DEBUG`),
/// and the one stage that builds the nested workspaces only runs clippy there (metadata, no debug information), so they
/// need no setting.
#[test]
fn drgnx_dev_profile_has_no_debug_for_dependencies() {
    let root = include_str!("../../Cargo.toml");
    let at = root
        .find("[profile.dev.package.\"*\"]")
        .expect("the dependencies' profile table");
    let table: String = root[at..].lines().take(2).collect::<Vec<_>>().join("\n");
    assert!(table.contains("debug = false"), "{table}");
    let run = format!("{:?}", pack().resolve("workspaces").unwrap().get("run"));
    assert!(run.contains("cargo clippy"), "{run}");
    assert!(
        !run.contains("cargo build") && !run.contains("cargo test"),
        "{run}"
    );
}

/// [D] pure (the user, 2026-12-20: "line tables only for the workspace's own test builds"): the dev profile gives the
/// workspace's own crates line tables only, in every build, not only in the stages that set `CARGO_PROFILE_DEV_DEBUG`. A
/// backtrace still names each function, file and line (`build_profile.rs` proves it); full debug information is one
/// variable away (docs/develop/debugging.md).
#[test]
fn drgnx_dev_profile_gives_the_workspace_line_tables_only() {
    let root = include_str!("../../Cargo.toml");
    let at = root.find("[profile.dev]\n").expect("the dev profile table");
    let table: Vec<&str> = root[at..]
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .collect();
    assert!(
        table
            .iter()
            .any(|l| l.trim() == "debug = \"line-tables-only\""),
        "{table:?}"
    );
}

/// [D] pure (the user, 2026-12-20: "clippy on the changed crates in builder checks"): the type-check of a check whose
/// `nextest=FILTER` names its packages checks those packages only (`{scope}` from the `nextest` selector, docs/develop/ci.md,
/// "Build scope"); a gate and a check with no filter check the whole workspace, as before. Every feature in both.
#[test]
fn drgnx_clippy_takes_the_scope_of_the_nextest_filter() {
    let p = pack();
    let r = p.resolve("clippy").unwrap();
    assert!(
        matches!(r.get("scope-from"), Some(forseti::Canon::Str(s)) if s == "nextest"),
        "clippy has no scope-from \"nextest\""
    );
    let run = format!("{:?}", r.get("run"));
    assert!(
        run.contains("\"{scope}\"") && !run.contains("\"--workspace\""),
        "clippy: {run}"
    );
    assert!(run.contains("--all-features"), "clippy: {run}");
}

/// [D] pure (the user, 2026-12-14: "also do the unused units removal in this batch"): the cargo preset names what a pass
/// removes (the list the job writes, the unit key, the folders), and the two stages that build the whole workspace write
/// that list through the preset's `used-report` (the pack holds no script of its own): cargo's own report of every unit
/// they used, fresh ones included, and cargo's exit code (`pipefail`).
#[test]
fn drgnx_build_and_clippy_write_the_list_of_units_they_used() {
    let cargo = vordr::preset::builtin("cargo").unwrap();
    let prune = cargo.outputs[0].trim.prune.clone().expect("a prune rule");
    assert_eq!(prune.used, "used-units");
    assert_eq!(prune.key, "-[0-9a-f]{16}");
    for d in ["debug/deps", "debug/build", "debug/.fingerprint"] {
        assert!(
            prune.dirs.iter().any(|x| x == d),
            "no {d} in {:?}",
            prune.dirs
        );
    }
    let p = pack();
    for name in ["build", "clippy"] {
        let run = format!("{:?}", p.resolve(name).unwrap().get("run"));
        for want in [
            "pipefail",
            "json-render-diagnostics",
            "compiler-artifact",
            "build-script-executed",
            "used-units",
        ] {
            assert!(run.contains(want), "{name}: no {want} in {run}");
        }
    }
    // the script is the preset's: the pack's own text names none of it (its `pipefail` is the listings'), and the two
    // reports it asks cargo for are `probe-bin`'s and `hand-proof`'s, which read the path of their binary there
    let raw = include_str!("../../.drgnx/jobs.toml");
    let asks: Vec<&str> = raw
        .lines()
        .filter(|l| l.contains("json-render-diagnostics"))
        .collect();
    assert!(
        !raw.contains("used-units")
            && asks.iter().all(|l| l.contains("probe-out/einherjar-probe")
                || l.contains("drgnx-hand-proof/target")),
        "the pack carries the report script: {asks:?}"
    );
    assert!(
        raw.matches("prune = true").count() >= 2,
        "build and clippy set `prune = true`"
    );
}

/// [D] pure (the user, 2026-12-14: a 904 MiB fetch ran five times in three days, each time after an image change): the
/// fetches whose data the image cannot change (a pinned commit, a checked sha256) leave the image out of their key.
#[test]
fn drgnx_fetches_of_pinned_data_leave_the_image_out_of_their_key() {
    let p = pack();
    for name in [
        "grammar-sources",
        "ghostty-vt-tarballs",
        "agents-codex-acp",
        "agents-dsh-src",
        "test-models",
        "deny-data",
        "prev-src",
    ] {
        let r = p.resolve(name).unwrap();
        assert_eq!(
            format!("{:?}", r.get("key-toolchain")),
            "Some(Bool(false))",
            "{name}"
        );
    }
}

/// [D] pure (the manager, 2026-12-22: a red fetch is final for its key, so a network fault must say so): every fetch of the
/// pack names the lines its tools write when the network failed it, its own (`net-errors`) or its preset's. A fetch job
/// reaches its hosts through the runner's proxy, which answers 502 when a listed host does not resolve or connect, and
/// 403 when a host is not listed: each list knows its tool's words for the first and none for the second.
#[test]
fn every_fetch_of_the_pack_names_its_network_lines() {
    let p = pack();
    let lines = |name: &str| {
        let own = strs(&p.resolve(name).unwrap(), "net-errors");
        if !own.is_empty() {
            return own;
        }
        p.entry(name)
            .and_then(|e| e.preset.clone())
            .and_then(|x| vordr::preset::builtin(&x))
            .and_then(|x| x.fetch)
            .map_or_else(Vec::new, |f| f.net_errors)
    };
    let fetches: Vec<&str> = p
        .artifacts
        .iter()
        .filter(|a| a.kind.as_deref() == Some("fetch"))
        .map(|a| a.name.as_str())
        .collect();
    for (name, says) in [
        (
            "grammar-sources",
            "fatal: unable to access 'https://github.com/x/': CONNECT tunnel failed, response 502",
        ),
        (
            "deny-data",
            "fatal: unable to access 'https://github.com/x/': CONNECT tunnel failed, response 502",
        ),
        (
            "prev-src",
            "fatal: unable to access 'https://github.com/x/': CONNECT tunnel failed, response 502",
        ),
        (
            "ghostty-vt-tarballs",
            "curl: (56) CONNECT tunnel failed, response 502",
        ),
        (
            "agents-codex-acp",
            "curl: (56) CONNECT tunnel failed, response 502",
        ),
        ("agents-codex-acp", "npm error code ETIMEDOUT"),
        (
            "agents-dsh-src",
            "curl: (56) CONNECT tunnel failed, response 502",
        ),
        (
            "fleet-base",
            "pinging container registry registry.fedoraproject.org: Get \"https://registry.fedoraproject.org/v2/\": Bad Gateway",
        ),
        ("workflows-tools", "dns error: failed to lookup address"),
    ] {
        assert!(fetches.contains(&name), "{name} is a fetch: {fetches:?}");
        assert!(
            lines(name).iter().any(|l| says.contains(l.as_str())),
            "{name} does not know {says:?}: {:?}",
            lines(name)
        );
    }
    for name in fetches {
        let l = lines(name);
        assert!(!l.is_empty(), "{name}: no net-errors");
        for red in [
            "curl: (56) CONNECT tunnel failed, response 403",
            "Forbidden",
            "curl: (22) The requested URL returned error: 404",
            "fetch.sh: x is not the pinned file",
        ] {
            assert!(
                !l.iter().any(|w| red.contains(w.as_str())),
                "{name}: {red:?} is no fault of the network: {l:?}"
            );
        }
    }
}

/// [D] pure: the stages the shell's result cache split per package split per unit here: clippy, build and nextest, with
/// clippy and build run whole (feature unification) and the shell's ignore list as `key-ignore` (also on `nextest`, while
/// it is not traced)
#[test]
fn drgnx_splits_clippy_build_and_nextest_per_unit() {
    let p = pack();
    for name in ["clippy", "build", "nextest"] {
        let e = p.entry(name).unwrap();
        assert_eq!(e.split.as_deref(), Some("units"), "{name}");
        let c = p.resolve(name).unwrap();
        for g in ["docs/**", "*.md", "crates/*/*.md"] {
            assert_eq!(
                e.key_ignore.iter().any(|k| k == g),
                !traced(&p, name),
                "{name}: key-ignore {g}"
            );
        }
        let all = matches!(
            c.get("split-select"),
            Some(forseti::Canon::Str(s)) if s == "all"
        );
        assert_eq!(all, name != "nextest", "{name}: split-select");
    }
    // fmt always runs and records: no split
    assert_eq!(p.entry("fmt").unwrap().split, None);
}

/// The words of a stage's or artifact's command (`run` or `steps`): the debug text of the list, cut at quotes, spaces,
/// brackets and the `\n` of a shell script, with the commas between list items and the names of the value types
/// dropped.
fn command_words(p: &JobPack, name: &str) -> Vec<String> {
    let r = p.resolve(name).unwrap();
    let mut text = format!("{:?}", r.get("run").or_else(|| r.get("steps"))).replace("\\n", " ");
    // a program of the tree that the command names (`test/jobs/<stage>.sh`) is part of the command: its words follow
    if text.contains("test/jobs/conformance.sh") {
        text.push(' ');
        text.push_str(
            &CONFORMANCE_SH
                .lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    text.split(|c: char| c.is_whitespace() || "\"'[]()".contains(c))
        .map(|w| w.trim_matches(',').to_string())
        .filter(|w| !w.is_empty() && !["Str", "List", "Some"].contains(&w.as_str()))
        .collect()
}

/// A target with `required-features`: its kind, its name, those features and its package.
type Required = (String, String, Vec<String>, String);

/// The [`Required`] of every `[[test]]`, `[[bin]]` and `[[example]]` in the manifests under DIR.
fn required_features(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<Required>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        if eitri::fs::is_dir(b, &path) {
            if e.file_name() != "target" {
                required_features(b, &path, out);
            }
        } else if e.file_name() == "Cargo.toml" {
            let doc: toml_edit::DocumentMut = eitri::fs::read_to_string(b, &path)
                .unwrap()
                .parse()
                .unwrap();
            for kind in ["test", "bin", "example"] {
                let Some(targets) = doc.get(kind).and_then(|t| t.as_array_of_tables()) else {
                    continue;
                };
                for t in targets {
                    let (Some(name), Some(req)) = (
                        t.get("name").and_then(|n| n.as_str()),
                        t.get("required-features").and_then(|r| r.as_array()),
                    ) else {
                        continue;
                    };
                    let feats = req.iter().filter_map(|f| f.as_str()).map(String::from);
                    let package = doc
                        .get("package")
                        .and_then(|p| p.get("name"))
                        .and_then(|n| n.as_str())
                        .unwrap_or_default();
                    out.push((kind.into(), name.into(), feats.collect(), package.into()));
                }
            }
        }
    }
}

/// [D] pure (proof run ipf7: `conformance-bin` ended `error: target `host` in package `brokkr` requires the features:
/// `test-support``): a cargo command of the pack that names a target (`--test`, `--bin`, `--example`) with
/// `required-features` enables every one of them, by `--features` (bare or `crate/feature`) or `--all-features`. Cargo
/// skips such a target silently when it builds all targets, and refuses it when a command names it.
#[test]
fn every_cargo_command_that_names_a_target_enables_its_required_features() {
    let p = pack();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut required = vec![];
    saman::entry(|b| {
        required_features(b, &root.join("crates"), &mut required);
        required_features(b, &root.join("app"), &mut required);
    })
    .unwrap();
    assert!(
        required.iter().any(|(k, n, ..)| k == "test" && n == "host"),
        "the manifests are read: {required:?}"
    );
    let mut named = 0;
    let names: Vec<String> = p
        .stages
        .iter()
        .map(|s| s.name.clone())
        .chain(p.artifacts.iter().map(|a| a.name.clone()))
        .collect();
    for name in names {
        let words = command_words(&p, &name);
        // a command runs from a `cargo` word to the next one, or to a `&&` or `;`
        for (at, w) in words.iter().enumerate() {
            if w != "cargo" {
                continue;
            }
            let cmd: Vec<&String> = words[at + 1..]
                .iter()
                .take_while(|w| *w != "cargo" && *w != "&&" && !w.ends_with(';'))
                .collect();
            let all = cmd.iter().any(|w| *w == "--all-features");
            let enabled: Vec<&str> = cmd
                .iter()
                .zip(cmd.iter().skip(1))
                .filter(|(f, _)| **f == "--features")
                .flat_map(|(_, v)| v.split(','))
                .map(|f| f.rsplit('/').next().unwrap())
                .collect();
            for (i, flag) in cmd.iter().enumerate() {
                let kind = match flag.as_str() {
                    "--test" => "test",
                    "--bin" => "bin",
                    "--example" => "example",
                    _ => continue,
                };
                let Some(target) = cmd.get(i + 1) else {
                    continue;
                };
                // a target of the same name in a package that the command does not take is another target
                let packages: Vec<&str> = cmd
                    .iter()
                    .zip(cmd.iter().skip(1))
                    .filter(|(f, _)| **f == "-p" || **f == "--package")
                    .map(|(_, p)| p.as_str())
                    .collect();
                for (k, n, feats, package) in &required {
                    let other = !packages.is_empty() && !packages.contains(&package.as_str());
                    if k != kind || n != *target || other {
                        continue;
                    }
                    named += 1;
                    for f in feats {
                        assert!(
                            all || enabled.contains(&f.as_str()),
                            "{name}: `cargo {}` names {kind} `{target}`, which requires the feature `{f}`, and no \
                             `--features` enables it (enabled: {enabled:?})",
                            cmd.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(" ")
                        );
                    }
                }
            }
        }
    }
    assert!(named > 0, "the test finds the brokkr host test in the pack");
}

/// [D] pure (proof run ipf7: the old artifact `conformance-bin` compiled 675 crates cold in 14 minutes after `build` had
/// passed): a conformance shard runs, in its view of `build`'s folder, the same cargo command as `build` (the same targets
/// and `--features`, so the same unit hashes) in the same environment (the variables that change a compile, the compiler
/// cache), so each unit is fresh there and cargo compiles nothing.
#[test]
fn the_conformance_shards_run_what_build_compiles() {
    let p = pack();
    let build = command_words(&p, "build");
    // the build stage's command without the parallelism word
    // (the last `cargo build`: the cargo preset puts a wrapper script, which names cargo, before the stage's own command)
    let at = build
        .windows(2)
        .rposition(|w| w[0] == "cargo" && w[1] == "build")
        .unwrap();
    let mut want: Vec<&str> = vec![];
    let mut skip = false;
    for w in &build[at..] {
        if skip {
            skip = false;
        } else if w == "-j" {
            skip = true;
        } else {
            want.push(w);
        }
    }
    // the shard program's cargo command is `cargo build --workspace --all-targets` with the flags its `run` hands it (the
    // words of the run before `--`): together they are build's command
    assert_eq!(
        &want[..4],
        ["cargo", "build", "--locked", "--workspace"].as_slice(),
        "the build stage's command changed: {want:?}"
    );
    let flags: Vec<&str> = want
        .iter()
        .copied()
        .filter(|w| !["cargo", "build", "--workspace", "--all-targets"].contains(w))
        .collect();
    assert!(
        want.contains(&"--all-targets"),
        "build builds every target: {want:?}"
    );
    assert!(
        CONFORMANCE_SH.contains("cargo build --workspace --all-targets \"${cargo_flags[@]}\""),
        "conformance.sh does not run build's cargo command with the flags of its run"
    );
    for shard in SHARDS {
        let run = command_words(&p, shard);
        let to = run.iter().position(|w| w == "--").unwrap_or(run.len());
        let found = run[..to]
            .windows(flags.len())
            .any(|win| win.iter().map(String::as_str).eq(flags.iter().copied()));
        assert!(
            found,
            "{shard} does not hand the shard program build's flags `{}`: {run:?}",
            flags.join(" ")
        );
    }
    // the variables that change a compile (the cargo home and the offline flag are where the crates are read from, not
    // what rustc is given: `deps = true` sets them for both)
    let env = |name: &str, var: &str| {
        let r = p.resolve(name).unwrap();
        format!("{:?}", r.get("env").and_then(|e| e.get(var)))
    };
    for var in [
        "CARGO_INCREMENTAL",
        "CARGO_PROFILE_DEV_DEBUG",
        "GHOSTTY_VT_TARBALLS",
    ] {
        assert_ne!(env("build", var), "None", "build sets {var}");
        for shard in SHARDS {
            assert_eq!(env("build", var), env(shard, var), "{shard}: {var}");
        }
    }
    for name in ["build", "conformance-1", "conformance-2", "conformance-3"] {
        let e = p.entry(name).unwrap();
        assert!(
            e.caches.iter().any(|c| c == "sccache"),
            "{name} has no compiler cache (its wrapper is part of a unit's fingerprint)"
        );
        assert!(
            e.uses.iter().any(|u| u.artifact == "ghostty-vt-tarballs"),
            "{name} lacks the tarballs that ghostty-vt-sys's build script reads"
        );
    }
}

/// [D] pure (proof run ipf8: the job of the old artifact `conformance-bin` got one core): a stage or an artifact that runs
/// cargo gets the cores the machine gives, as `build` does: the pack names no `cores` range for it, or a range as wide as a
/// build's (4 and more).
#[test]
fn an_entry_that_runs_cargo_is_not_held_to_few_cores() {
    let p = pack();
    let mut seen = 0;
    let names: Vec<String> = p
        .stages
        .iter()
        .map(|s| s.name.clone())
        .chain(p.artifacts.iter().map(|a| a.name.clone()))
        .collect();
    for name in names {
        let r = p.resolve(&name).unwrap();
        if !command_words(&p, &name).iter().any(|w| w == "cargo") {
            continue;
        }
        seen += 1;
        if let Some(forseti::Canon::List(c)) = r.get("cores") {
            let max = match c.last() {
                Some(forseti::Canon::Int(n)) => *n,
                other => panic!("{name}: cores {other:?}"),
            };
            assert!(max >= 4, "{name}: cores {c:?} holds a cargo build down");
        }
    }
    assert!(seen > 0, "the pack's stages run cargo");
}

/// The keys of a declared key, which a traced stage may not set (`pack lint` refuses them: its keys are the files that
/// each unit read).
const DECLARED_KEYS: [&str; 7] = [
    "key-ignore",
    "inputs",
    "key-extra-deps",
    "key-extra-files",
    "key-global-dirs",
    "key-paths",
    "key-whole-tree",
];

/// Whether entry NAME of P sets `trace = true`.
fn traced(p: &JobPack, name: &str) -> bool {
    format!("{:?}", p.resolve(name).unwrap().get("trace")).contains("true")
}

/// [D] pure (recorded keys, Task 22 on the code of c41: the conformance shards write no trace tables, so `nextest` is the
/// one stage that may be traced): the pack is format 2, and `nextest` names the facts its tests depend on. In c43 no
/// entry is traced (the stage-wide loss rule records nothing, and the tests with their own seccomp listener fail under
/// the recorder's: the pack names both), so `nextest` keeps its declared key, with the xtask unit keyed by the whole tree
/// (its tests read the hub crates' sources and the pack file, outside its closure). A traced `nextest` sets no declared
/// key. The timing rows run in the untraced `timing-rust` stage on the `timing` lane, `measure` is untraced, and the
/// `nextest` stage never runs the ignored (timing) rows. (Cache audit A1, A3.)
#[test]
fn the_pack_traces_nextest_only_and_never_timing() {
    assert!(
        TEXT.lines().any(|l| l.trim() == "jobs = 2"),
        "the pack is format 2"
    );
    let p = pack();
    let all: Vec<String> = p
        .stages
        .iter()
        .chain(p.artifacts.iter())
        .map(|e| e.name.clone())
        .collect();
    let on: Vec<&String> = all.iter().filter(|n| traced(&p, n)).collect();
    assert!(on.is_empty(), "the traced entries: {on:?}");
    let nextest = p.resolve("nextest").unwrap();
    let facts = format!("{:?}", nextest.get("facts"));
    assert!(
        facts.contains("\"kernel\"") && facts.contains("\"gpu\""),
        "facts are {facts}"
    );
    let whole = format!("{:?}", nextest.get("key-whole-tree"));
    assert!(whole.contains("\"xtask\""), "key-whole-tree is {whole}");
    if traced(&p, "nextest") {
        for key in DECLARED_KEYS {
            assert!(
                nextest.get(key).is_none(),
                "the traced nextest stage sets {key}"
            );
        }
    }
    let run = format!("{:?}", nextest.get("run"));
    assert!(!run.contains("--run-ignored"), "{run}");
    let timing = p
        .resolve("timing-rust")
        .unwrap_or_else(|e| panic!("a timing-rust stage: {e}"));
    assert!(format!("{:?}", timing.get("lane")).contains("timing"));
    assert!(format!("{:?}", timing.get("run")).contains("test/timing-rust.sh"));
    assert!(!traced(&p, "timing-rust") && !traced(&p, "measure"));
}

/// The packages whose sources read the repository's own pack file by path (an `include_str!` of it, outside the test
/// fixtures), under DIR: the crate that holds the file is the unit whose tests read it.
fn pack_readers(
    b: &saman::Blocking,
    dir: &std::path::Path,
    package: Option<&str>,
    out: &mut std::collections::BTreeSet<String>,
) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    // the macro and the path are written in two parts: this file is not found by its own scan
    let (mac, path) = (
        concat!("include_", "str!("),
        concat!("/.drgnx/", "jobs.toml\""),
    );
    let mut here = package.map(str::to_string);
    if let Ok(text) = eitri::fs::read_to_string(b, dir.join("Cargo.toml"))
        && let Ok(doc) = text.parse::<toml_edit::DocumentMut>()
        && let Some(name) = doc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
    {
        here = Some(name.to_string());
    }
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if eitri::fs::is_dir(b, &p) {
            if name != "target" {
                pack_readers(b, &p, here.as_deref(), out);
            }
        } else if name.ends_with(".rs")
            && let Ok(text) = eitri::fs::read_to_string(b, &p)
            && text
                .lines()
                .any(|l| l.contains(mac) && l.contains(path) && !l.contains("fixtures"))
            && let Some(pkg) = &here
        {
            out.insert(pkg.clone());
        }
    }
}

/// [D] pure (cache audit, A3; recorded keys): the pack file is in no declared key, so a unit whose tests read the file by
/// path would keep a pass record after an edit of it. A traced `nextest` stage holds the read in such a unit's record, so
/// an edit of the file reruns it; an untraced one (c43) keys each such unit by the whole tree. The scan finds the readers,
/// so a new one fails here and not in a gate.
#[test]
fn every_unit_whose_tests_read_the_pack_file_is_traced_or_keyed_by_the_whole_tree() {
    let p = pack();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut readers = std::collections::BTreeSet::new();
    saman::entry(|b| {
        for top in ["crates", "app", "xtask"] {
            pack_readers(b, &root.join(top), None, &mut readers);
        }
    })
    .unwrap();
    // the scan reads the sources: this crate's pack tests are readers (the runner crates read no project's pack)
    assert!(readers.contains("xtask"), "the scan found {readers:?}");
    if traced(&p, "nextest") {
        return;
    }
    let key = format!("{:?}", p.resolve("nextest").unwrap().get("key-whole-tree"));
    for r in &readers {
        assert!(
            key.contains(&format!("\"{r}\"")),
            "{r} reads the pack file and nextest is not traced: it belongs in key-whole-tree of nextest ({key})"
        );
    }
}

/// [D] pure (cache audit, A4): `cargo deny` writes no build output, so the stage takes no pool folder
#[test]
fn the_deny_stage_takes_no_pool_folder() {
    let p = pack();
    let r = format!("{:?}", p.resolve("deny").unwrap().get("outputs-pool"));
    assert!(r.contains("false"), "outputs-pool is {r}");
}

/// The strings of the list KEY in a resolved entry.
fn strs(c: &forseti::Canon, key: &str) -> Vec<String> {
    match c.get(key) {
        Some(forseti::Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                forseti::Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// [D] pure (proof run 2026-12-13: a runner's container refuses the parse worker's sandbox unless the job asked for the
/// `sandbox` feature): only the `hub-grammars` artifact, the `packs-check` and `ready-parsers` stages, the `fsmatrix` stage (with `fs-matrix`) and the `agent-sandbox`
/// stage (real sandboxes and mounts; no pipeline and no gate starts it) of the pack ask for it.
/// The `install-gate` stage asks only for the runner's own `installed-bundle` (the runner faults of 2026-12-20), and the
/// `debug` stage, which no pipeline and no gate starts, for `ptrace`.
#[test]
fn only_the_hub_grammars_artifact_and_the_fsmatrix_stage_ask_for_the_sandbox() {
    let p = pack();
    for e in p.artifacts.iter().chain(p.stages.iter()) {
        let asked = strs(&p.resolve(&e.name).unwrap(), "features");
        let want: &[&str] = match e.name.as_str() {
            "hub-grammars" | "packs-check" | "ready-parsers" => &["sandbox"],
            "fsmatrix" => &["sandbox", "fs-matrix"],
            "agent-sandbox" => &["sandbox", "fuse"],
            "debug" => &["ptrace"],
            "install-gate" => &["installed-bundle"],
            "fleet" | "fleet-fixtures" | "fleet-update" => &["nested-containers"],
            _ => &[],
        };
        assert_eq!(asked, want, "`{}`", e.name);
    }
}

/// The files of DIR and below that end in `.rs`.
fn sources(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        if eitri::fs::is_dir(b, &path) {
            sources(b, &path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Catches: a test that needs the real sandbox and runs in no stage (the proof that a stranger's parser cannot write,
/// read a secret or connect ran on no runner until 2026-12-31), or that passes without running. Each module with a test
/// of "the sandbox lane", or with a test that returns early for a missing layer (`stig::layer_missing`), is named in
/// the `agent-sandbox` stage, the one stage with the real sandbox: a file of `tests/` by its name, a module of a
/// library by its path. A test that says "SKIP" calls that function.
#[test]
fn each_module_of_the_sandbox_lane_runs_in_the_agent_sandbox_stage() {
    let run = strs(&pack().resolve("agent-sandbox").unwrap(), "run").join("\n");
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/hub");
    let lane = |l: &str| {
        let l = l.trim_start();
        l.starts_with("#[ignore = \"") && l.contains("the sandbox lane")
    };
    // `out_line` is a program's own report, not a test that gives up
    let says_skip =
        |l: &str| (l.contains("\"SKIP ") || l.contains("\"SKIP:")) && !l.contains("out_line(");
    let mut missing = Vec::new();
    let mut unsaid = Vec::new();
    let mut seen = 0;
    saman::entry(|b| {
        let mut files = Vec::new();
        sources(b, &crates, &mut files);
        for file in files {
            let text = eitri::fs::read_to_string(b, &file).unwrap_or_default();
            let gives_up = text.contains("layer_missing(");
            if !gives_up && text.contains("#[test]") && text.lines().any(says_skip) {
                unsaid.push(file.clone());
            }
            if !gives_up && !text.lines().any(lane) {
                continue;
            }
            seen += 1;
            let relative = file.strip_prefix(&crates).unwrap().with_extension("");
            // PACKAGE/src/A/B or PACKAGE/tests/NAME
            let parts: Vec<&str> = relative.iter().filter_map(|p| p.to_str()).collect();
            // a file of `tests/` is its own binary's name, also in a folder; a `platform` folder of a library is not
            // in the stage's filter, which matches a part of a test's path
            let (package, module) = if parts[1] == "tests" {
                (parts[0], parts[parts.len() - 1].to_owned())
            } else {
                let named: Vec<&str> = (parts[2..].iter().copied())
                    .filter(|p| *p != "platform")
                    .collect();
                (parts[0], named.join("::"))
            };
            let line = run.lines().any(|l| {
                l.contains(&format!(" {module}::"))
                    && (l.contains(&format!("-p {package} "))
                        || package == "ratatoskr" && l.contains("$hub "))
            });
            if !line {
                missing.push(format!("{package}: {module}"));
            }
        }
    })
    .unwrap();
    assert!(
        seen > 3,
        "only {seen} modules of the sandbox lane were found"
    );
    assert!(missing.is_empty(), "in no stage: {missing:?}");
    assert!(
        unsaid.is_empty(),
        "a test says SKIP without stig::layer_missing: {unsaid:?}"
    );
}

/// [D] pure (the switch proof run of 2026-12-11: conformance ran without the pack grammars that nextest got, and `deny` got
/// a flag that cargo-deny 0.20 no longer has, and a report it never writes) each stage has the inputs and the arguments that
/// its command needs:
/// - a stage that runs the hub's search rows (`nextest`, `conformance`) uses the `hub-grammars` and `test-models`
///   artifacts, reads the grammars' variables from the one script and names the artifact's folder to it;
/// - the `deny` stage's command is `cargo deny` with the flags of the version the image pins, and its job reads no report;
/// - the `hub-grammars` artifact, a compile of the hub, has the compiler cache and the tarballs the build script reads.
#[test]
fn every_stage_has_the_inputs_and_arguments_its_command_needs() {
    let p = pack();
    let stage = |n: &str| p.entry(n).unwrap();
    let runs = |n: &str| strs(&p.resolve(n).unwrap(), "run");
    for n in ["nextest", "conformance-1", "conformance-2", "conformance-3"] {
        let uses: Vec<&str> = stage(n).uses.iter().map(|u| u.artifact.as_str()).collect();
        for a in ["hub-grammars", "test-models"] {
            assert!(uses.contains(&a), "stage {n} does not use `{a}`: {uses:?}");
        }
        let run = runs(n);
        // the stage's own script reads them, when the command runs one
        let scripts = [
            (
                "test/jobs/nextest.sh",
                include_str!("../../test/jobs/nextest.sh"),
            ),
            (
                "test/jobs/conformance.sh",
                include_str!("../../test/jobs/conformance.sh"),
            ),
        ];
        let reads = run.iter().any(|a| a.contains("test/packs/hub-grammars.sh"))
            || scripts.iter().any(|(path, text)| {
                run.iter().any(|a| a == path) && text.contains("test/packs/hub-grammars.sh")
            });
        assert!(
            reads && run.iter().any(|a| a == "{art:hub-grammars}"),
            "stage {n} does not read the grammars' variables: {run:?}"
        );
    }
    // cargo-deny 0.20: the flags before `check` are the global ones; `check` takes no `--disable-fetch`
    let deny = runs("deny").join(" ");
    assert!(
        deny.contains("cargo deny --locked --offline check"),
        "{deny}"
    );
    assert!(!deny.contains("--disable-fetch"), "{deny}");
    // a stage keeps its preset's report unless its parser is `exit`
    let report = |n: &str| p.resolved(n).unwrap().report;
    assert_eq!(report("deny"), None, "the deny stage reads no report");
    assert_eq!(
        report("nextest").as_deref(),
        Some("target/nextest/ci/junit.xml")
    );
    // `hub-grammars` runs `cargo run -p ratatoskr`: the hub's build script needs the tarballs
    let g = p
        .artifacts
        .iter()
        .find(|a| a.name == "hub-grammars")
        .unwrap();
    let uses: Vec<&str> = g.uses.iter().map(|u| u.artifact.as_str()).collect();
    assert!(uses.contains(&"ghostty-vt-tarballs"), "{uses:?}");
    let canon = p.resolve("hub-grammars").unwrap();
    assert!(format!("{:?}", canon.get("caches")).contains("sccache"));
}

/// [D] pure: what the `cargo` preset adds to a stage of drgnx is the look for its programs in the image and nothing else: no
/// word of the command, no variable, no cache and no jobs count that the pack does not write itself (cargo follows the
/// machine's jobserver). Each program that a stage asks for is one that the recipe of its image installs.
#[test]
fn a_preset_adds_only_the_look_for_its_programs_to_drgnxs_stages() {
    let p = pack();
    assert_eq!(p.stages.len(), 40);
    let without_preset = |c: forseti::Canon| match c {
        forseti::Canon::Plist(mut kv) => {
            kv.retain(|(k, _)| k != "preset");
            forseti::Canon::Plist(kv)
        }
        other => other,
    };
    let recipe = |t: &str| {
        t.split_whitespace()
            .any(|w| RUST_PACKAGES.split_whitespace().any(|x| x == w))
    };
    for s in &p.stages {
        let r = p.resolved(&s.name).unwrap();
        assert_eq!(
            without_preset(r.entry.clone()),
            without_preset(p.merged(&s.name).unwrap()),
            "`{}`",
            s.name
        );
        assert!(
            !r.env.iter().any(|(k, _)| k == "CARGO_BUILD_JOBS"),
            "`{}` has a count of its own beside the jobserver",
            s.name
        );
        let caches = s.caches.iter().any(|c| c == "sccache");
        let mut want = vec!["sh"];
        if s.preset.as_deref() == Some("cargo") {
            want.push(if s.name.starts_with("conformance-") {
                "bash"
            } else {
                "cargo"
            });
            if caches {
                want.push("sccache");
            }
        }
        want.sort();
        assert_eq!(r.tools, want, "`{}`", s.name);
        // each toolchain's image is made from the same package list and the same tools; `debug` alone has lldb too
        assert!(
            matches!(s.toolchain.as_deref(), Some("ci-rust" | "ci-fleet"))
                || (s.name == "debug" && s.toolchain.as_deref() == Some("ci-debug")),
            "`{}` runs in an image that this row does not know",
            s.name
        );
        for t in &r.tools {
            let made = match t.as_str() {
                "cargo" | "sccache" => MISE_TOOLS.contains(t.as_str()),
                // Fedora's base image
                "sh" | "bash" => true,
                other => recipe(other),
            };
            assert!(made, "`{}`: its image has no `{t}`", s.name);
        }
    }
}

/// [D] (the switch proof run of 2026-12-12: `deny` copied the advisory database with `cp -a`, which keeps the artifact
/// store's read-only modes, and cargo-deny could not take its lock) the files a job reads exist, and a script of the pack
/// never copies an input with its modes:
/// - every file an artifact's `inputs` and `pins` name is in the tree (a glob: its folder is);
/// - no step or `run` of the pack keeps modes in a copy (`cp -a`, `cp -p`, `--preserve`).
#[test]
fn the_pack_reads_files_that_exist_and_never_copies_an_input_with_its_modes() {
    let p = pack();
    let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    saman::entry(|b| {
        for a in &p.artifacts {
            for f in a.inputs.iter().chain(a.pins.iter()) {
                // the folder before the first wildcard, or the file itself
                let fixed: std::path::PathBuf = f
                    .split('/')
                    .take_while(|c| !c.contains(['*', '?', '[']))
                    .collect();
                assert!(
                    eitri::fs::present(b, top.join(&fixed)),
                    "artifact {}: `{f}` names nothing in the tree",
                    a.name
                );
            }
        }
    })
    .unwrap();
    for e in p.artifacts.iter().chain(p.stages.iter()) {
        let script = format!("{:?}", p.resolve(&e.name).unwrap());
        for kept in ["cp -a", "cp -p", "--preserve"] {
            assert!(
                !script.contains(kept),
                "`{}` copies with `{kept}`: an input's modes are read-only, so the copy is too",
                e.name
            );
        }
    }
}

/// [D] pure (update design, rule 1): drgnx's install stage keeps to the contract the repository holds (the previous
/// release's schema, `test/jobs/install-contract.json`; docs/guide/update.md says when it is written again)
#[test]
fn drgnx_s_install_stage_keeps_to_its_install_contract() {
    let prior: vordr::contract::PackSchema =
        serde_json::from_str(include_str!("../../test/jobs/install-contract.json")).unwrap();
    assert!(prior.version >= 1 && !prior.stage.is_empty(), "{prior:?}");
    assert_eq!(
        vordr::contract::install_contract(TEXT, "install-bundle", &prior),
        Vec::<String>::new()
    );
}

const IMAGES_PIN: &str = include_str!("../../test/runners/images.pin");
const FAKE_RUNNER: &str = include_str!("../../test/runners/fake-runner/Containerfile");
const FIXTURE_TOOLS: &str = include_str!("../../test/runners/fixture-tools/Containerfile");
const MISE_LOCK: &str = include_str!("../../test/container/mise.lock");
const PREV_RELEASE: &str = include_str!("../../test/runners/prev-release.pin");

/// [D] pure (nested-containers design, sections 4 and 7; the user, 2026-12-21: Q4 a separate `ci-fleet` toolchain, Q5
/// the stage goes into `[gate]` only on the user's word): the `fleet` stage runs the fake fleet in its own containers,
/// offline. It asks for `nested-containers` and nothing else, runs in the `ci-fleet` image, has `/tmp` on disk (the
/// nested storage), and gets its two images as artifacts: the base archive (`fleet-base`, a fetch keyed by the pin and
/// not by the image) and the fake runner's image (`fleet-runner-image`, built from its Containerfile). It is in no
/// pipeline and not in `[gate]`. The fake runner's Containerfile starts from the pinned digest.
#[test]
fn the_fleet_stage_runs_offline_in_its_own_toolchain_and_in_no_gate() {
    let p = pack();
    let r = p.resolve("fleet").expect("the pack has a `fleet` stage");
    assert_eq!(strs(&r, "features"), ["nested-containers"]);
    assert_eq!(
        format!("{:?}", r.get("tmp")),
        "Some(Str(\"disk\"))",
        "the nested storage is on the job's disk"
    );
    let tc = p
        .toolchains
        .iter()
        .find(|t| t.name == "ci-fleet")
        .expect("the pack has a `ci-fleet` toolchain");
    assert_eq!(
        tc.image,
        vordr::jobs::ImageSrc::Artifact("ci-fleet-image".into())
    );
    assert!(
        format!("{:?}", r.get("toolchain")).contains("ci-fleet"),
        "{:?}",
        r.get("toolchain")
    );
    let mut uses: Vec<(&str, &str)> = p
        .entry("fleet")
        .unwrap()
        .uses
        .iter()
        .map(|u| (u.artifact.as_str(), u.how.as_str()))
        .collect();
    uses.sort_unstable();
    // (and the crates and the tarballs that the hub's build script reads: the stage builds the fleet rows)
    assert_eq!(
        uses,
        [
            ("deps-cargo", "cow"),
            ("fleet-base", "ro"),
            ("fleet-runner-image", "ro"),
            ("ghostty-vt-tarballs", "ro")
        ]
    );
    assert!(
        strs(&r, "run")
            .iter()
            .any(|w| w == "test/runners/fleet-stage.sh")
    );
    let base = p.resolve("fleet-base").unwrap();
    assert_eq!(
        format!("{:?}", base.get("key-toolchain")),
        "Some(Bool(false))"
    );
    assert!(strs(&base, "pins").contains(&"test/runners/images.pin".to_string()));
    // the registry and the CDN host it redirects each blob to (the fleet proof of 2026-12-21: "Forbidden" on the CDN)
    assert_eq!(
        strs(&base, "hosts"),
        [
            "registry.fedoraproject.org:443",
            "cdn.registry.fedoraproject.org:443"
        ]
    );
    let runner = p.entry("fleet-runner-image").unwrap();
    assert_eq!(runner.kind.as_deref(), Some("image"));
    // the plain job's row (design test 10) runs in a stage of its own without the feature
    let plain = p
        .resolve("nested-plain")
        .expect("the pack has a `nested-plain` stage");
    assert_eq!(strs(&plain, "features"), Vec::<String>::new());
    let words = strs(&plain, "run");
    assert!(
        words.iter().any(|w| w == "nested_job") && words.iter().any(|w| w == "plain::"),
        "{words:?}"
    );
    let gate = p.gate.as_ref().unwrap();
    for stage in ["fleet", "nested-plain"] {
        assert!(
            !gate.stages.iter().any(|s| s == stage),
            "{stage} is in [gate]"
        );
        for pl in &p.pipelines {
            assert!(
                !pl.stages.iter().any(|s| s == stage),
                "{stage} is in {}",
                pl.name
            );
        }
    }
    let pin = IMAGES_PIN
        .lines()
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .expect("images.pin names the base");
    assert!(pin.contains("@sha256:"), "{pin}");
    assert_eq!(
        FAKE_RUNNER.lines().find_map(|l| l.strip_prefix("FROM ")),
        Some(pin),
        "the fake runner starts from the pinned base"
    );
}

/// [D] pure: the `fleet-fixtures` stage is the `fleet` stage with one more input, the image of the fixture projects' tools,
/// so only its rows pay for that image: `fleet` does not use it. It asks for no feature and no host that `fleet` does
/// not, and is in no pipeline and not in `[gate]`. The image starts from the pinned digest, each of its downloads has time
/// limits, and its cargo-nextest is the release file that the lock of our own image pins.
#[test]
fn the_fleet_fixtures_stage_is_the_fleet_stage_and_one_image() {
    let p = pack();
    let stages: Vec<&str> = p.stages.iter().map(|s| s.name.as_str()).collect();
    assert!(stages.contains(&"fleet-fixtures"), "{stages:?}");
    let (fleet, ours) = (
        p.resolve("fleet").unwrap(),
        p.resolve("fleet-fixtures").unwrap(),
    );
    for field in ["features", "hosts", "caches", "key-ignore"] {
        assert_eq!(strs(&ours, field), strs(&fleet, field), "{field}");
    }
    for field in ["toolchain", "tmp", "git", "select", "parser", "env"] {
        assert_eq!(
            format!("{:?}", ours.get(field)),
            format!("{:?}", fleet.get(field)),
            "{field}"
        );
    }
    let uses = |name: &str| -> Vec<(String, String)> {
        let entry = p.entry(name).unwrap();
        let mut all: Vec<_> = entry
            .uses
            .iter()
            .map(|u| (u.artifact.clone(), u.how.clone()))
            .collect();
        all.sort_unstable();
        all
    };
    let mut want = uses("fleet");
    want.push(("fixture-tools".into(), "ro".into()));
    want.sort_unstable();
    assert_eq!(uses("fleet-fixtures"), want);
    let mut run = strs(&fleet, "run");
    run.insert(
        1,
        "DRGNX_FLEET_FIXTURE_TOOLS={art:fixture-tools}".to_string(),
    );
    assert_eq!(strs(&ours, "run"), run);
    let gate = p.gate.as_ref().unwrap();
    assert!(!gate.stages.iter().any(|s| s == "fleet-fixtures"));
    for pl in &p.pipelines {
        assert!(
            !pl.stages.iter().any(|s| s == "fleet-fixtures"),
            "{}",
            pl.name
        );
    }
    assert_eq!(
        p.entry("fixture-tools").unwrap().kind.as_deref(),
        Some("image")
    );
    let from = |t: &str| {
        t.lines()
            .find_map(|l| l.strip_prefix("FROM ").map(String::from))
    };
    assert_eq!(from(FIXTURE_TOOLS), from(FAKE_RUNNER));
    for l in FIXTURE_TOOLS.lines().filter(|l| l.contains("curl -")) {
        assert!(
            l.contains("--max-time") && l.contains("--connect-timeout"),
            "no time limits in `{l}`"
        );
    }
    let mut lock = MISE_LOCK
        .lines()
        .skip_while(|l| !l.starts_with("[tools.\"aqua:nextest-rs/nextest/cargo-nextest\""));
    for arch in ["linux-arm64", "linux-x64"] {
        let sum = lock
            .by_ref()
            .skip_while(|l| !l.contains(arch))
            .find_map(|l| l.strip_prefix("checksum = \"sha256:"))
            .unwrap_or_else(|| panic!("the lock pins no cargo-nextest for {arch}"))
            .trim_end_matches('"');
        assert!(
            FIXTURE_TOOLS.contains(sum),
            "{arch}: the image has another cargo-nextest than the lock's {sum}"
        );
    }
}

/// [D] pure (the update design's rule 2: the update path is tested end to end before a release): the `fleet-update` stage
/// runs on the fake fleet as the `fleet` stage does: offline (no `hosts`), with `nested-containers` and nothing else, in
/// the `ci-fleet` image, with `/tmp` on disk and the fleet's two images as artifacts. It is in no pipeline and not in
/// `[gate]`.
#[test]
fn the_fleet_update_stage_runs_offline_on_the_fleet_and_in_no_gate() {
    let p = pack();
    let r = p
        .resolve("fleet-update")
        .expect("the pack has a `fleet-update` stage");
    assert_eq!(strs(&r, "features"), ["nested-containers"]);
    assert_eq!(strs(&r, "hosts"), Vec::<String>::new());
    assert_eq!(format!("{:?}", r.get("tmp")), "Some(Str(\"disk\"))");
    assert!(
        format!("{:?}", r.get("toolchain")).contains("ci-fleet"),
        "{:?}",
        r.get("toolchain")
    );
    assert!(
        strs(&r, "run")
            .iter()
            .any(|w| w == "test/runners/fleet-update.sh")
    );
    let uses: Vec<(&str, &str)> = p
        .entry("fleet-update")
        .unwrap()
        .uses
        .iter()
        .map(|u| (u.artifact.as_str(), u.how.as_str()))
        .collect();
    for want in [
        ("fleet-base", "ro"),
        ("fleet-runner-image", "ro"),
        ("bundle-prev", "ro"),
        ("bundle-next", "ro"),
    ] {
        assert!(uses.contains(&want), "{want:?} is not in {uses:?}");
    }
    // the last release: its source at the pinned commit, from the one host, and a build that only the pin and its script key
    let src = p.resolve("prev-src").unwrap();
    assert_eq!(strs(&src, "hosts"), ["github.com:443"]);
    assert_eq!(strs(&src, "pins"), ["test/runners/prev-release.pin"]);
    assert_eq!(
        p.entry("bundle-prev").unwrap().inputs,
        [
            "test/runners/prev-release.pin",
            "test/runners/fleet-bundle.sh"
        ]
    );
    let commit: Vec<&str> = PREV_RELEASE
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert!(
        matches!(commit[..], [c] if c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())),
        "prev-release.pin names one full commit id: {commit:?}"
    );
    let gate = p.gate.as_ref().unwrap();
    assert!(!gate.stages.iter().any(|s| s == "fleet-update"));
    for pl in &p.pipelines {
        assert!(
            !pl.stages.iter().any(|s| s == "fleet-update"),
            "{}",
            pl.name
        );
    }
}
