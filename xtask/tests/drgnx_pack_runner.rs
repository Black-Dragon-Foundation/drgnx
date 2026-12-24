//! drgnx's own job pack (`.drgnx/jobs.toml`) through the runner: the pack is planned as the hub plans a check, and each
//! attempt and artifact build goes to the runner's own placeholder expansion and container argument list. The runner
//! crates hold no project's rules, so what is true of this pack alone is checked here (xtask is drgnx's own tooling), with the
//! runner's public planner; `drgnx_pack.rs` holds the checks that need the pack's text only.
//!
//! test-pattern: pure (D), no hub, no clock: the planner and the argument builders are pure; the pack text is read at
//! build time.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::{ArtifactUse, Role};
use leidangr::runners::check::{Planned, Request, TreeFacts, graph, parse_word};
use leidangr::runners::images::{Registry, TagDigests};
use leidangr::runners::jobpack::{self, Found, Source};
use sleipnir::artifact::image::MapTree;

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Text(String);

impl Source for Text {
    fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(Some(self.0.clone()))
    }
    fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(Some(self.0.clone()))
    }
    fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(None)
    }
    fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
        Ok(vec![])
    }
}

struct NoRegistry;

impl Registry for NoRegistry {
    fn digest(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

/// The repository's pack, with each toolchain's image (an artifact the runner builds from a Containerfile that the test's
/// tree does not hold) replaced by a digest: the planner needs no registry.
fn found(b: &saman::Blocking) -> Found {
    let mut text = include_str!("../../.drgnx/jobs.toml").to_string();
    for image in ["ci-rust-image", "ci-fleet-image"] {
        text = text.replace(
            &format!("image = {{ artifact = \"{image}\" }}"),
            &format!("image = \"registry.example/ci@sha256:{D}\""),
        );
    }
    jobpack::discover(b, Role::Author, &Text(text))
        .unwrap()
        .unwrap()
}

/// The folders of the images that the fleet's stages use (`fleet-runner-image` and `fixture-tools`), as the tree holds them.
const FLEET_IMAGES: [(&str, &[u8]); 9] = [
    (
        "test/runners/fixture-tools/Containerfile",
        include_bytes!("../../test/runners/fixture-tools/Containerfile"),
    ),
    (
        "test/runners/fake-runner/Containerfile",
        include_bytes!("../../test/runners/fake-runner/Containerfile"),
    ),
    (
        "test/runners/fake-runner/fleet-cloud-init",
        include_bytes!("../../test/runners/fake-runner/fleet-cloud-init"),
    ),
    (
        "test/runners/fake-runner/fleet-cloud-init.service",
        include_bytes!("../../test/runners/fake-runner/fleet-cloud-init.service"),
    ),
    (
        "test/runners/fake-runner/fleet-linger.path",
        include_bytes!("../../test/runners/fake-runner/fleet-linger.path"),
    ),
    (
        "test/runners/fake-runner/fleet-linger.service",
        include_bytes!("../../test/runners/fake-runner/fleet-linger.service"),
    ),
    (
        "test/runners/fake-runner/fleet-load-base.service",
        include_bytes!("../../test/runners/fake-runner/fleet-load-base.service"),
    ),
    (
        "test/runners/fake-runner/fleet-nolinger.path",
        include_bytes!("../../test/runners/fake-runner/fleet-nolinger.path"),
    ),
    (
        "test/runners/fake-runner/fleet-nolinger.service",
        include_bytes!("../../test/runners/fake-runner/fleet-nolinger.service"),
    ),
];

fn plan(b: &saman::Blocking, f: &Found, role: Role, names: &[&str]) -> Vec<Planned> {
    // a lock with one registry package: a fetch of the cargo preset reads it for its download list
    let lock = "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"1.0.0\"\n\
                source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"abcd\"\n";
    let mut tree = MapTree(BTreeMap::from([
        ("src/a.c".to_string(), b"int main(){}".to_vec()),
        ("Cargo.lock".to_string(), lock.as_bytes().to_vec()),
    ]));
    let mut listing = vec![
        ("src/a.c".to_string(), "b1".to_string()),
        ("Cargo.lock".to_string(), "b2".to_string()),
    ];
    // the image artifacts that a stage uses (not a toolchain's, which `found` gives as a digest) are keyed by their
    // Containerfile and what it copies: the real files
    for (path, bytes) in FLEET_IMAGES {
        tree.0.insert(path.to_string(), bytes.to_vec());
        listing.push((path.to_string(), format!("f{}", listing.len())));
    }
    let files: Vec<TreeFile> = listing
        .iter()
        .map(|(p, h)| TreeFile::new(p.clone(), 0o100644, h.clone()))
        .collect();
    let facts = TreeFacts {
        tree_key: "tree-1",
        listing: &listing,
        files: &files,
        base_listing: None,
        now: 0,
        overlay: &[],
        env_stamp: "stamp",
        mac: None,
        mac_needs: &[],
        image: None,
        project: "p",
        arch: &|declared, _| declared.unwrap_or("x86_64").to_string(),
        tree: &tree,
    };
    let words: Vec<_> = names.iter().map(|x| parse_word(x)).collect();
    graph(
        b,
        f,
        &Request {
            check: "c1",
            role,
            fresh: false,
            words: &words,
            image: None,
        },
        &facts,
        &NoRegistry,
        &mut TagDigests::default(),
        vec![],
    )
    .unwrap()
}

/// The runner's refusal of one attempt, or none: ARGV (or the artifact's STEPS) and the variables of D, with the
/// placeholders expanded as `prepare` expands them (the same `sleipnir::artifact::expand`), then the container's
/// argument list as `sleipnir serve` builds it (`podman::argv`, which refuses a variable of its own kind).
fn runner_refusal(
    argv: &[String],
    steps: Option<&[Vec<String>]>,
    d: &forseti::Derived,
    arts: &[ArtifactUse],
) -> Option<String> {
    use sleipnir::artifact::{art_inside, command, expand};
    use sleipnir::linux::podman::{
        CacheMount, Caps, ContainerImage, ContainerReq, OutputMount, RunnerArgs, RunnerMounts,
    };
    use sleipnir::linux::{overlay, podman};
    let mut ctx = expand::Ctx {
        src: "/work".into(),
        jobs: 4,
        island: Some("0-3".into()),
        ..expand::Ctx::default()
    };
    if steps.is_some() {
        ctx.out = Some("/out".into());
        ctx.build = "/outputs/build".into();
    }
    // a fetch build has its earlier folder (`{prev}`), as `prepare` gives it
    if d.build.as_ref().is_some_and(|b| b.kind == "fetch") {
        ctx.prev = Some(art_inside("_prev"));
    }
    for o in &d.outputs {
        let inside = overlay::output_inside(std::path::Path::new(""), o);
        ctx.outputs.insert(o.name.clone(), inside);
    }
    for u in arts {
        let inside = match &u.at {
            Some(at) => format!("/work/{at}"),
            None => art_inside(&u.name),
        };
        ctx.arts.insert(u.name.clone(), inside);
    }
    for c in &d.caches {
        ctx.caches.insert(c.name.clone(), c.inside.clone());
    }
    let argv = match steps {
        Some(s) => command::container_argv(s, &ctx),
        None => expand::expand(argv, &ctx),
    };
    let argv = match argv {
        Ok(a) => a,
        Err(e) => return Some(e.message().to_string()),
    };
    let mut pairs: Vec<(String, String)> = vec![];
    for c in &d.caches {
        pairs.extend(c.env.iter().cloned());
    }
    pairs.extend(d.env.iter().cloned());
    let vars = match expand::expand_env(&pairs, &ctx) {
        Ok(e) => e.vars,
        Err(e) => return Some(e.message().to_string()),
    };
    let outputs: Vec<OutputMount> = d
        .outputs
        .iter()
        .map(|o| OutputMount {
            layer: None,
            host: format!("/r/attempt/{}", o.name).into(),
            inside: overlay::output_inside(std::path::Path::new(""), o),
        })
        .collect();
    let req = ContainerReq {
        features: vec![],
        image: "tools".into(),
        argv,
        worktree: "/r/slots/k1".into(),
        subdir: Default::default(),
        job: "x1a".into(),
        net: false,
        keys: None,
        runner: Some(RunnerMounts {
            writes_tree: false,
            overlay: None,
            outputs,
            caches: d
                .caches
                .iter()
                .map(|c| CacheMount {
                    host: format!("/r/cache/{}", c.name).into(),
                    inside: c.inside.clone(),
                    gate_ro: None,
                })
                .collect(),
            git_ro: None,
            jobserver: None,
            trace: None,
            uses: vec![],
            out: None,
            env: vars,
        }),
    };
    let caps = Caps {
        images: vec![ContainerImage {
            name: "tools".into(),
            image: format!("registry.example/tools@sha256:{D}"),
        }],
        memory: "4G".into(),
        cpus: None,
        pins: vec![],
        pids: podman::PIDS,
        proxy: None,
        net_hosts: vec![],
    };
    let ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    podman::argv(&req, &caps, &ra).err().map(|r| r.message)
}

/// [D] (the switch proof run of 2026-12-11: clippy, build, xtask and bundle ended `infra: setup` on the pack's `stats`
/// output, and no test had run the repository's own pack through a runner's setup) every container stage of the pack,
/// planned as the hub plans it, passes the setup checks of `podman::argv`, the function `sleipnir serve` builds a job's
/// container with: its outputs and caches, and the folder of its stats command's output, which the runner adds as `launch`
/// does (`cachestats::attach`).
#[test]
fn every_stage_of_the_pack_passes_the_runners_setup() {
    use sleipnir::linux::podman::{
        CacheMount, Caps, ContainerImage, ContainerReq, OutputMount, RunnerArgs, RunnerMounts,
    };
    use sleipnir::{
        jobs::cachestats,
        linux::{overlay, podman},
    };
    saman::entry(|b| {
        let f = found(b);
        let names: Vec<&str> = f.pack.stages.iter().map(|s| s.name.as_str()).collect();
        let caps = Caps {
            images: vec![ContainerImage {
                name: "tools".into(),
                image: format!("registry.example/tools@sha256:{D}"),
            }],
            memory: "4G".into(),
            cpus: None,
            pids: podman::PIDS,
            proxy: None,
            net_hosts: vec![],
            pins: vec![],
        };
        let ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
        let mut with_stats = 0;
        for pl in plan(b, &f, Role::Author, &names).iter().filter(|p| !p.host) {
            let d = &pl.job.derived;
            let mut outputs: Vec<OutputMount> = d
                .outputs
                .iter()
                .map(|o| OutputMount {
                    layer: None,
                    host: format!("/r/attempt/{}", o.name).into(),
                    inside: overlay::output_inside(std::path::Path::new(""), o),
                })
                .collect();
            let mut argv = vec!["true".to_string()];
            let stats = cachestats::attach(
                &d.caches,
                std::path::Path::new("/r/attempt/cache-stats"),
                &mut argv,
                &mut outputs,
            );
            let wants = d.caches.iter().any(|c| c.stats.is_some());
            assert_eq!(stats.is_some(), wants, "stage {}: its stats file", pl.stage);
            with_stats += usize::from(wants);
            let req = ContainerReq {
                features: vec![],
                image: "tools".into(),
                argv,
                worktree: "/r/slots/k1".into(),
                subdir: Default::default(),
                job: "x1a".into(),
                net: false,
                keys: None,
                runner: Some(RunnerMounts {
                    writes_tree: false,
                    overlay: None,
                    outputs,
                    caches: d
                        .caches
                        .iter()
                        .map(|c| CacheMount {
                            host: format!("/r/cache/{}", c.name).into(),
                            inside: c.inside.clone(),
                            gate_ro: None,
                        })
                        .collect(),
                    git_ro: None,
                    jobserver: None,
                    trace: None,
                    uses: vec![],
                    out: None,
                    env: vec![],
                }),
            };
            if let Err(r) = podman::argv(&req, &caps, &ra) {
                panic!("stage {}: the runner refuses it: {}", pl.stage, r.message);
            }
        }
        assert!(with_stats > 0, "no stage of the pack has a stats command");
    })
    .unwrap();
}

/// [D] (the switch proof run of 2026-12-12: a pack that every text check passed ended `infra: pack` in the runner, on a
/// `DRGNX_` variable of its own and on a `{rows}` that no selection filled) the pack, planned as the hub plans a check
/// (both roles, every stage), gives each stage's attempt and each artifact's build to the runner's own placeholder
/// expansion and container argument list; and the stages have what the drgnx tree needs of them.
#[test]
fn every_attempt_of_the_pack_starts_in_the_runner() {
    saman::entry(|b| {
        let f = found(b);
        let names: Vec<&str> = f.pack.stages.iter().map(|s| s.name.as_str()).collect();
        let mut seen = 0;
        // every fault, so one run shows them all
        let mut faults: Vec<String> = vec![];
        // the share that each conformance shard of a role views, and the share the build stage of that role keeps
        let mut bins: BTreeMap<String, Vec<String>> = Default::default();
        let mut shares: BTreeMap<String, Vec<String>> = Default::default();
        // the plugin tests of brokkr and stjorn build WASM fixtures: the stages have no network, so the image has the
        // target, and the offline crates (`deps-cargo`) hold the dependencies of every workspace of its own below the tree
        if !include_str!("../../test/container/mise.toml").contains("wasm32-wasip2") {
            faults.push(
                "the toolchain image (test/container/mise.toml) lacks the wasm32-wasip2 target the plugin tests build for"
                    .into(),
            );
        }
        let cargo_preset = include_str!("../../crates/hub/vordr/presets/cargo.toml");
        if !(cargo_preset.contains("**/Cargo.lock") && cargo_preset.contains("--sync")) {
            faults.push(
                "the cargo preset's `deps-cargo` vendors the root lockfile alone: the plugin fixtures' own workspaces \
                 (crates/hub/plugins/*/Cargo.lock) would resolve against the network, which a stage has not"
                    .into(),
            );
        }
        for role in [Role::Author, Role::Gate] {
            for pl in &plan(b, &f, role, &names) {
                seen += 1;
                let d = &pl.job.derived;
                if !pl.host
                    && let Some(why) = runner_refusal(&pl.argv, None, d, &pl.job.artifacts)
                {
                    faults.push(format!(
                        "stage {} ({role:?}): the runner refuses it: {why}",
                        pl.stage
                    ));
                }
                // the check's tree has its git history in every stage (`hrafn`'s `usage_golden` and `history_set` read
                // it; xtask standards and the workflow check read git): a stage with no `git = "ro"` has no repository
                if !d.git_ro {
                    faults.push(format!(
                        "stage {} ({role:?}) has no `git = \"ro\"`: its job has no git history",
                        pl.stage
                    ));
                }
                if pl.stage == "build" {
                    shares
                        .entry(format!("{role:?}"))
                        .or_default()
                        .push(d.outputs_share.clone());
                }
                // a conformance shard runs the binaries of the build stage in a scratch view of its folder (held-inputs
                // findings 2026-12-20: the artifact `conformance-bin` compiled the workspace a second time); its cargo
                // command is build's, so it compiles nothing there (proof run ipf6: shards that compiled the hub ran out of
                // memory)
                if pl.stage.starts_with("conformance-") {
                    if !pl.argv.join(" ").contains("test/jobs/conformance.sh") {
                        faults.push(format!(
                            "stage {} ({role:?}) does not run test/jobs/conformance.sh",
                            pl.stage
                        ));
                    }
                    if d.outputs_mode != forseti::OutputsMode::Scratch {
                        faults.push(format!(
                            "stage {} ({role:?}) keeps a folder: a shard views the build stage's folder (outputs-mode \
                             scratch)",
                            pl.stage
                        ));
                    }
                    if pl.job.artifacts.iter().any(|u| u.name == "conformance-bin") {
                        faults.push(format!(
                            "stage {} ({role:?}) uses the artifact conformance-bin, a second compile of the workspace",
                            pl.stage
                        ));
                    }
                    bins.entry(format!("{role:?}"))
                        .or_default()
                        .push(d.outputs_share.clone());
                }
                if d.report.is_some() && pl.job.kind != "test" {
                    faults.push(format!(
                        "stage {} ({role:?}) keeps the report {:?} but its parser is `exit` (kind {})",
                        pl.stage, d.report, pl.job.kind
                    ));
                }
                // the artifact builds the stage waits for, and theirs
                let mut todo: Vec<&ArtifactUse> = pl.job.artifacts.iter().collect();
                while let Some(u) = todo.pop() {
                    let Some(spec) = u.build.as_deref() else {
                        continue;
                    };
                    todo.extend(spec.artifacts.iter());
                    let Some(build) = &spec.derived.build else {
                        continue;
                    };
                    // (the proof run of 2026-12-12: `from = "{build}"` is a folder of that name, and `paths = ["."]`
                    // matches no file: the artifact was empty, and no stage found its grammars)
                    if let Some(k) = &build.keep
                        && (k.from.contains('{') || k.paths.iter().any(|p| p == "."))
                    {
                        faults.push(format!(
                            "artifact {} ({role:?}): its keep {k:?} keeps no file; `from` is a folder of the build (\".\" \
                             is all of it) and `paths` are globs of files (\"**\" is all of them)",
                            u.name
                        ));
                    }
                    if build.kind == "image" || build.steps.is_empty() {
                        continue;
                    }
                    if let Some(why) =
                        runner_refusal(&[], Some(&build.steps), &spec.derived, &spec.artifacts)
                    {
                        faults.push(format!(
                            "artifact {} ({role:?}): the runner refuses it: {why}",
                            u.name
                        ));
                    }
                }
            }
        }
        // the three shards of a role view the share of that role's build stage
        for (role, got) in &bins {
            let want = shares.get(role).and_then(|s| s.first());
            if got.len() != 3 || got.iter().any(|s| Some(s) != want || s.is_empty()) {
                faults.push(format!(
                    "the conformance shards of {role} view the shares {got:?}, the build stage keeps {want:?}: three \
                     shards view the build stage's folder"
                ));
            }
        }
        if bins.is_empty() {
            faults.push("no conformance shard was planned".into());
        }
        assert!(seen > 0, "the planner made no job");
        faults.sort();
        faults.dedup();
        assert!(faults.is_empty(), "{}", faults.join("\n"));
    })
    .unwrap();
}

/// [D] The conformance shards' parser, read through the runner's own parser, counts the runner's row lines exactly: a pass
/// is a pass, a skip is a skip (not a run), a fail is a fail, and the summary line is no row.
#[test]
fn the_conformance_shards_parser_counts_the_runners_rows() {
    use sleipnir::jobs::parse::{Parser, parse};
    saman::entry(|b| {
        let f = found(b);
        let pattern = f
            .pack
            .entry("conformance-1")
            .unwrap()
            .parser
            .clone()
            .unwrap();
        let p = Parser::from_name(&pattern).unwrap();
        let log = b"PASS adapters/agy-rebase\nPASS hooks/a b\nSKIP term/x (no bwrap)\n\
                    FAIL launch/y: expected z: got w\n3 passed, 1 skipped, 1 failed\n";
        let c = parse(&p, log).counts;
        assert_eq!(
            (c.ran, c.passed, c.skipped, c.failed),
            (3, 2, 1, 1),
            "{pattern}"
        );
    })
    .unwrap();
}
