//! Starts that end before the job's command: a listing that failed or named no unit, a runner that could not run the
//! listing, a frame that brings a variable, and a stage with output keys (off until after v1).
//!
//! test-pattern: [D] `serve` driven by hand with the fake platform.

use super::*;
use crate::linux::result::ResultJson;
use crate::proto::OutputSpec;

/// What a `start` that ends at once left: its frames, its result, its log, and what the platform was asked to launch.
struct Ended {
    frames: Vec<Frame>,
    result: Option<ResultJson>,
    log: String,
    launched: usize,
    /// The podman arguments of each container that the platform was asked for.
    containers: Vec<Vec<String>>,
}

/// Starts `jr()` with a tree (one file; TREE false: an empty folder), the listing ASK before it and ENV in the frame, on a
/// fake that SET prepared.
fn started(
    b: &saman::Blocking,
    tree: bool,
    ask: Option<(Vec<String>, Option<OutputSpec>)>,
    env: Vec<(String, String)>,
    set: impl FnOnce(&mut Calls),
) -> Ended {
    let job = (super::super::tests_spec(), Some(TESTS_IMAGE));
    started_as(b, job, tree, ask, env, set)
}

/// [`started`] for a job of SPEC whose `start` names IMAGE.
fn started_as(
    b: &saman::Blocking,
    (spec, image): (forseti::JobSpec, Option<&str>),
    tree: bool,
    ask: Option<(Vec<String>, Option<OutputSpec>)>,
    env: Vec<(String, String)>,
    set: impl FnOnce(&mut Calls),
) -> Ended {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(b, d.path());
    set(&mut saman::lock(&calls));
    let hello = Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    };
    s.handle(b, hello);
    let job = Frame::Job {
        r: jr(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        head: None,
        est: Default::default(),
    };
    s.handle(b, job);
    let dir = attempts::dir(&d.path().join("root"), "j1", 1);
    let src = dir.join("src");
    eitri::fs::create_dir_all(b, &src).unwrap();
    if tree {
        eitri::fs::write(b, src.join("Cargo.toml"), "[workspace]\n").unwrap();
    }
    out.take();
    if let Some((argv, output)) = ask {
        let r = jr();
        s.handle(b, Frame::UnitsAsk { r, argv, output });
    }
    let start = Frame::Start {
        r: jr(),
        image: image.map(String::from),
        env,
        net_hosts: vec![],
        net: vec![],
        pins: vec![],
        parser: String::new(),
    };
    s.handle(b, start);
    let mut frames = out.take();
    // a listing that named units waits for the hub's plan: every unit, the job's own command
    if frames
        .iter()
        .any(|f| matches!(f, Frame::Units { text, err: None, .. } if !text.is_empty()))
    {
        let plan = Frame::UnitsPlan {
            r: jr(),
            why: None,
            argv: None,
            skip: false,
            then: None,
            views: vec![],
        };
        s.handle(b, plan);
        frames.extend(out.take());
    }
    let launched = saman::lock(&calls).launched.len();
    let containers = saman::lock(&calls).containers.clone();
    Ended {
        containers,
        frames,
        result: ResultJson::read(b, &dir).ok(),
        log: eitri::read_string(b, &dir.join(attempts::LOG), eitri::SMALL_FILE).unwrap_or_default(),
        launched,
    }
}

fn list() -> Option<(Vec<String>, Option<OutputSpec>)> {
    Some((vec!["list".into()], None))
}

/// Whether E ended as the runner's own fault, before a launch.
fn is_setup(e: &Ended) -> bool {
    e.launched == 0
        && e.result
            .as_ref()
            .is_some_and(|r| r.verdict == Verdict::Infra("setup".into()))
}

/// [D] A listing that ran and failed is red: the job's command never runs, the result's step has the listing's exit and
/// its words, and no list goes to the hub. A stage passed with no unit before, when a pipe hid cargo's code.
#[test]
fn a_listing_that_fails_is_red_and_runs_nothing() {
    saman::entry(|b| {
        let e = started(b, true, list(), vec![], |c| {
            c.units_err = Some("exit 101\nerror: could not parse Cargo.toml".into());
        });
        assert_eq!(e.launched, 0, "{:?}", e.frames);
        assert!(
            !e.frames.iter().any(|f| matches!(f, Frame::Units { .. })),
            "{:?}",
            e.frames
        );
        let r = e.result.expect("a result");
        assert_eq!(r.verdict, Verdict::Red);
        let tail = r.step.expect("a step").tail;
        assert_eq!(
            tail,
            [
                "listing failed: exit 101",
                "error: could not parse Cargo.toml"
            ]
        );
        assert!(e.log.contains("listing failed: exit 101"), "{}", e.log);
    })
    .unwrap();
}

/// [D] A listing command that names no unit is an error of the stage: an empty set is no evidence. A stage with no
/// listing command has one unit, the project, and is not asked.
#[test]
fn a_listing_that_names_no_unit_is_red() {
    saman::entry(|b| {
        let e = started(b, true, list(), vec![], |c| {
            c.units = Some(" \n".into());
        });
        assert_eq!(e.launched, 0, "{:?}", e.frames);
        let r = e.result.expect("a result");
        assert_eq!(r.verdict, Verdict::Red);
        let tail = r.step.expect("a step").tail;
        assert_eq!(tail, ["listing failed: it named no unit"]);
        let none = started(b, true, Some((vec![], None)), vec![], |_| {});
        assert!(
            matches!(none.frames.as_slice(), [Frame::Units { text, err: None, .. }] if text.is_empty()),
            "{:?}",
            none.frames
        );
    })
    .unwrap();
}

/// [D] A listing that the runner could not run, and one that failed because the tree is not there, are the runner's fault:
/// `infra: setup`, never a red of the project and never a run without its units.
#[test]
fn a_listing_the_runner_could_not_run_is_infra() {
    saman::entry(|b| {
        let e = started(b, true, list(), vec![], |_| {});
        assert!(is_setup(&e), "{:?} {:?}", e.result, e.frames);
        let e = started(b, false, list(), vec![], |c| {
            c.units_err = Some("exit 101\nerror: could not find `Cargo.toml`".into());
        });
        assert!(is_setup(&e), "{:?} {:?}", e.result, e.frames);
        assert!(e.log.contains("could not find"), "{}", e.log);
    })
    .unwrap();
}

/// [D] A units command that the pack wrote wrong (a placeholder that is unknown) is the pack's fault: `infra: pack`, as for
/// the job's own command, never a strike against the runner.
#[test]
fn a_listing_with_an_unknown_placeholder_is_the_packs_fault() {
    saman::entry(|b| {
        let e = started(b, true, list(), vec![], |c| {
            c.units_refused = Some("the placeholder {b} is unknown".into());
        });
        assert_eq!(e.launched, 0);
        let verdict = e.result.map(|r| r.verdict);
        assert_eq!(
            verdict,
            Some(Verdict::Infra("pack".into())),
            "{:?}",
            e.frames
        );
        assert!(e.log.contains("{b} is unknown"), "{}", e.log);
    })
    .unwrap();
}

/// [D] The runner sets its own variables; a frame that brings one is refused by the name, before the launch.
#[test]
fn a_variable_in_the_start_frame_is_refused_by_name() {
    saman::entry(|b| {
        for name in ["DRGNX_PERF_ISLAND", "RUSTC_WRAPPER"] {
            let e = started(
                b,
                true,
                None,
                vec![(name.into(), "SECRETISH".into())],
                |_| {},
            );
            assert!(is_setup(&e), "{name}: {:?} {:?}", e.result, e.frames);
            assert!(e.log.contains(name), "{}", e.log);
            assert!(!e.log.contains("SECRETISH"), "the value is in the log");
        }
        assert_eq!(started(b, true, None, vec![], |_| {}).launched, 1);
    })
    .unwrap();
}

/// [D] (the fixture rows on a real runner: a stage ran in another image than its key's, and its pass was recorded) The
/// runner starts a job in no other image than the one its key names: `infra: setup` with both, before the listing and the
/// launch. The right image, a job whose image is an artifact (its ID and label decide) and a job with no toolchain start.
#[test]
fn a_start_in_another_image_than_the_keys_is_refused() {
    saman::entry(|b| {
        let key = format!("sha256:{}", "a".repeat(64));
        let (own, other) = (
            format!("registry.example/own:1@{key}"),
            format!("registry.example/other@sha256:{}", "b".repeat(64)),
        );
        let mut spec = super::super::tests_spec();
        spec.derived.toolchain = Some(key.clone());
        let run = |spec: &forseti::JobSpec, image: &str, ask| {
            started_as(b, (spec.clone(), Some(image)), true, ask, vec![], |c| {
                c.units = Some("a crates/a\n".into());
            })
        };
        for image in [other.as_str(), "registry.example/own:1"] {
            let e = run(&spec, image, list());
            assert!(is_setup(&e), "{image}: {:?} {:?}", e.result, e.frames);
            assert!(e.log.contains(image) && e.log.contains(&key), "{}", e.log);
            assert!(
                !e.frames.iter().any(|f| matches!(f, Frame::Units { .. })),
                "its units were listed in {image}"
            );
        }
        assert_eq!(run(&spec, &own, None).launched, 1);
        let mut by_id = spec.clone();
        by_id.artifacts = vec![forseti::ArtifactUse {
            name: "ci".into(),
            kind: "image".into(),
            use_: "image".into(),
            at: None,
            key: forseti::ArtifactKey("a".repeat(64)),
            route: None,
            build: None,
        }]
        .into();
        assert_eq!(run(&by_id, &other, None).launched, 1, "an image artifact");
        spec.derived.toolchain = None;
        assert_eq!(run(&spec, &other, None).launched, 1, "no toolchain");
    })
    .unwrap();
}

/// [D] The fake refuses the container that the machine's own platform refuses, for they make it from one plan: an image
/// that is not pinned by digest starts nothing, neither the listing nor the job.
#[test]
fn an_image_that_is_not_pinned_starts_no_container() {
    saman::entry(|b| {
        for ask in [None, list()] {
            let job = (super::super::tests_spec(), Some("img"));
            let e = started_as(b, job, true, ask, vec![], |c| {
                c.units = Some("a crates/a\n".into());
            });
            assert!(is_setup(&e), "{:?} {:?}", e.result, e.frames);
            assert!(e.log.contains("not pinned by digest"), "{}", e.log);
        }
    })
    .unwrap();
}

/// [D] The listing and the job run in one container by name, image and mounts of the project; what the job alone was
/// given (here its `sandbox`) is not the listing's.
#[test]
fn a_listing_has_the_jobs_container_without_its_features() {
    saman::entry(|b| {
        let mut spec = super::super::tests_spec();
        spec.features = vec!["sandbox".into()];
        let e = started_as(b, (spec, Some(TESTS_IMAGE)), true, list(), vec![], |c| {
            c.units = Some("a crates/a\n".into());
        });
        assert_eq!(e.launched, 1, "{:?} {:?}", e.result, e.frames);
        let [listing, job] = e.containers.as_slice() else {
            panic!("two containers, not {:?}", e.containers);
        };
        let name = |c: &[String]| {
            let at = c.iter().position(|w| w == "--name").unwrap();
            c[at + 1].clone()
        };
        assert_eq!(name(listing), name(job));
        let sandbox = "--security-opt=unmask=ALL".to_string();
        assert!(job.contains(&sandbox) && !listing.contains(&sandbox));
        for c in [listing, job] {
            assert!(c.contains(&TESTS_IMAGE.to_string()), "{c:?}");
            assert!(c.contains(&"--network=none".to_string()), "{c:?}");
        }
        assert_eq!(listing.last().unwrap(), "list");
        assert_eq!(job.last().unwrap(), "true");
    })
    .unwrap();
}

/// [D] A job on a digest toolchain that a hub before c59 queued: that hub kept no reference, so the `start` names no image.
/// The runner says so with what to do, and starts nothing; a job with no toolchain is not told to start again.
#[test]
fn a_digest_job_that_an_older_hub_queued_is_refused_with_what_to_do() {
    saman::entry(|b| {
        let key = format!("sha256:{}", "a".repeat(64));
        let mut spec = super::super::tests_spec();
        spec.derived.toolchain = Some(key.clone());
        let e = started_as(b, (spec, None), true, None, vec![], |_| {});
        assert!(is_setup(&e), "{:?} {:?}", e.result, e.frames);
        for word in [key.as_str(), "older hub", "start it again"] {
            assert!(e.log.contains(word), "{word}: {}", e.log);
        }
    })
    .unwrap();
}

/// [D] A job with output keys that an older hub froze is refused with the reason: they are off until after v1. Neither its
/// listing nor its command runs.
#[test]
fn a_frozen_job_with_output_keys_is_refused() {
    saman::entry(|b| {
        let output = OutputSpec {
            build: vec!["b".into()],
            executables: vec!["exes".into()],
            view_hook_env: None,
            view_skip_args: vec![],
            lists: None,
        };
        let e = started(
            b,
            true,
            Some((vec!["list".into()], Some(output))),
            vec![],
            |c| {
                c.view = true;
                c.units = Some("a crates/a\n".into());
            },
        );
        assert_eq!(e.launched, 0);
        let verdict = e.result.map(|r| r.verdict);
        assert_eq!(
            verdict,
            Some(Verdict::Infra("pack".into())),
            "{:?}",
            e.frames
        );
        assert!(
            e.log.contains("output keys are off until after v1"),
            "{}",
            e.log
        );
    })
    .unwrap();
}

/// [D] A traced job that an older hub froze is refused with the reason: recorded keys are off until after v1. Its command
/// does not run, so nothing is recorded.
#[test]
fn a_frozen_traced_job_is_refused() {
    saman::entry(|b| {
        let mut spec = super::super::tests_spec();
        spec.derived.trace = Some(Default::default());
        let e = started_as(b, (spec, Some("img")), true, None, vec![], |_| {});
        assert_eq!(e.launched, 0);
        let verdict = e.result.map(|r| r.verdict);
        assert_eq!(
            verdict,
            Some(Verdict::Infra("pack".into())),
            "{:?}",
            e.frames
        );
        assert!(
            e.log.contains("recorded keys are off until after v1"),
            "{}",
            e.log
        );
    })
    .unwrap();
}
