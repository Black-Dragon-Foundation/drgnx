//! The new bundle over the state of the previous release (audit gate gap 3; the outages of 2026-12-17: a musl `sleipnir`
//! that did not link, a register the new runner could not read, a bundle of 3 files out of 4).
//!
//! test-pattern: [C] real processes: the bundle that the `bundle-musl` stage of `tooling/drgnx-check.sh` built, installed
//! by the hub's own code ([`install`]) into a runner folder that holds the previous release's state files
//! (`tests/fixtures/runner-state/previous/`), `sleipnir serve` started from the installed copy, and the frames it
//! answers. Ignored by default: it runs beside a built bundle,
//!
//! ```text
//! DRGNX_TEST_BUNDLES=<folder with <arch>/ of the built bundle> \
//!   cargo test -p leidangr --lib install_over_the_state_of_the_previous_release -- --ignored
//! ```
//!
//! The canary job itself (`runner check`) needs `systemd-run --user`, which the check's container lacks: the row offers
//! the canary and takes an admission or a refusal for resources, never a refusal about the runner's own state files, and
//! it runs the bundle's `drgnx-key` and `drgnx-njosn` where they stand.

use super::*;
use sleipnir::proto::{Frame, FrameReader, FrameWriter, JobRef, Nonce, PROTO_VERSION};
use std::io::BufReader;
use std::sync::mpsc;
use std::time::Duration;

/// How long the row waits on a frame or a helper (a failure's bound, never what makes the row pass): serve answers its
/// first frames in well under a second, so a wait this long is a hang, and it fails in seconds.
const WAIT: Duration = Duration::from_secs(20);
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/runner-state/previous"
);

fn bundles() -> PathBuf {
    PathBuf::from(
        stig::var("DRGNX_TEST_BUNDLES").expect(
            "DRGNX_TEST_BUNDLES is not set: this row runs only beside a built bundle (the check's bundle-musl stage)",
        ),
    )
}

/// The canary the hub offers (`true`), as the health check builds it.
fn canary() -> forseti::JobSpec {
    forseti::JobSpec {
        os: Default::default(),
        name: "health check".into(),
        kind: forseti::Kind::Canary,
        weight: forseti::Weight::Light,
        suite: None,
        tree: PathBuf::from("/src/health"),
        cwd: PathBuf::from("."),
        command: vec!["true".into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: forseti::Range { min: 1, max: 1 },
        mem_mib: forseti::Range { min: 64, max: 256 },
        disk_gib: 0,
        timeout_s: 60,
        restartable: false,
        writes_tree: false,
        for_user: None,
        gate: None,
        expect: Default::default(),
        outputs: vec![],
        state: vec![],
        on: None,
        lane: forseti::Lane::Work,
        fresh: false,
        stop_on_red: false,
        project: Default::default(),
        role: Default::default(),
        trust: forseti::JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
    }
}

/// [C] The bundle installs whole into a runner folder with the previous release's state files, `serve` starts from it and
/// reads those files: its `hello-ok` names no unreadable state file, it sends the inventory and the whole-disk report (the
/// frames that were missing on 2026-12-17), and the canary offer is not refused for the runner's own state. Every file
/// of the bundle is installed, and `drgnx-key` and `drgnx-njosn` start.
#[test]
#[ignore = "bundle"]
fn install_over_the_state_of_the_previous_release() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("runner");
        eitri::fs::create_dir_all(b, root.join("jobs/old.1")).unwrap();
        for file in ["register.json", "pins.json", "runner.conf"] {
            let bytes = eitri::fs::read(b, Path::new(FIXTURE).join(file)).unwrap();
            put(b, &root.join(file), &bytes).unwrap();
        }
        let spec = Spec {
            root: root.clone(),
            bundles: Some(bundles()),
            platform: None,
            probe: Default::default(),
        };
        let exe = install(b, &spec)
            .expect("the install")
            .expect("a bundle to install");
        let installed = exe.parent().unwrap().to_path_buf();

        // every file of the bundle's folder is in the installed one
        let from = bundles().join(std::env::consts::ARCH);
        let lacking: Vec<String> = eitri::fs::read_dir(b, &from)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !eitri::fs::present(b, installed.join(n)))
            .collect();
        // (asserted at the end, so that a missing file does not hide what else the row checks)
        // the helpers start from where they were installed (from the bundle's own folder when the install left one out)
        let helper = |name: &str| {
            let at = installed.join(name);
            if eitri::fs::present(b, &at) {
                at
            } else {
                from.join(name)
            }
        };
        let key = draugr::run(
            b,
            draugr::Spec {
                program: helper("drgnx-key"),
                args: vec!["get".into(), "NONE".into()],
                env: draugr::env::build(&[], &[], &[]),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            WAIT,
        )
        .expect("drgnx-key starts");
        assert_eq!(key.status.code(), Some(75), "{}", key.stderr_text());
        let njosn = draugr::run(
            b,
            draugr::Spec {
                program: helper("drgnx-njosn"),
                args: vec![
                    "record".into(),
                    "--sock".into(),
                    root.join("no-helper.sock").into(),
                    "--".into(),
                    "true".into(),
                ],
                env: draugr::env::build(&["PATH"], &[], &[]),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            WAIT,
        )
        .expect("drgnx-njosn starts");
        assert!(
            njosn.status.success(),
            "no helper: the command runs untraced: {}",
            njosn.stderr_text()
        );

        // serve, from the installed copy, over the previous release's files
        let cfg = local_cfg(root.clone(), "hub", Some(exe));
        let mut child = draugr::spawn_direct(
            b,
            &child_spec(&cfg).unwrap(),
            &draugr::Opts {
                stdout: draugr::Redirect::Pipe,
                // serve's own words go to the row's output (the stage's log)
                stderr: draugr::Redirect::Inherit,
                ..Default::default()
            },
        )
        .expect("sleipnir serve starts");
        let mut to = FrameWriter::new(child.stdin.take().unwrap());
        let out = child.stdout.take().unwrap();
        // each frame, or what ended the reading (the stream's end, or a frame that did not decode): the row says which
        // (b1-5, 2026-12-18: "no disk report ... or serve ended" at 49 s could not say which)
        let (tx, rx) = mpsc::channel();
        saman::spawn_thread("install-row-reads", move |_b| {
            let mut r = FrameReader::new(BufReader::new(out));
            loop {
                let item = match r.read() {
                    Ok(Some(f)) => Ok(f),
                    Ok(None) => Err("serve closed its output".to_owned()),
                    Err(e) => Err(format!("a frame from serve did not decode: {e}")),
                };
                let end = item.is_err();
                if tx.send(item).is_err() || end {
                    break;
                }
            }
        })
        .unwrap();
        let next = |what: &str, mut pick: Box<dyn FnMut(&Frame) -> bool>| -> Frame {
            let begun = stund::real::instant();
            loop {
                let left = WAIT
                    .checked_sub(begun.elapsed())
                    .unwrap_or_else(|| panic!("no {what} within {} s", WAIT.as_secs()));
                match saman::recv_timeout(b, &rx, left) {
                    Ok(Ok(f)) if pick(&f) => return f,
                    Ok(Ok(_)) => {}
                    Ok(Err(why)) => panic!("no {what}: {why}"),
                    Err(_) => panic!("no {what} within {} s", WAIT.as_secs()),
                }
            }
        };
        to.write(&Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hub".into(),
        })
        .unwrap();
        let Frame::HelloOk { missing, .. } = next(
            "the hello-ok",
            Box::new(|f| matches!(f, Frame::HelloOk { .. })),
        ) else {
            unreachable!()
        };
        let state: Vec<_> = missing
            .iter()
            .filter(|m| m.what.contains("register.json") || m.what.contains("state file"))
            .collect();
        assert!(state.is_empty(), "serve cannot read its state: {state:?}");
        next(
            "the inventory",
            Box::new(|f| matches!(f, Frame::Inventory { .. })),
        );
        next("the disk report", Box::new(|f| matches!(f, Frame::Disk(_))));

        let r = JobRef {
            job: "healthinstall1".into(),
            attempt: 1,
            nonce: Nonce([7; 16]),
        };
        to.write(&Frame::Job {
            r: r.clone(),
            spec: Box::new(canary()),
            priority: forseti::Priority::P3,
            input_key: String::new(),
            head: None,
            expected: None,
            est: Default::default(),
        })
        .unwrap();
        let answer = next(
            "an admission or a refusal",
            Box::new({
                let r = r.clone();
                move |f| match f {
                    Frame::Admit { r: a, .. } | Frame::Refuse { r: a, .. } => *a == r,
                    _ => false,
                }
            }),
        );
        if let Frame::Refuse { why, .. } = answer {
            for own in ["register", "attempt's folder", "does not parse"] {
                assert!(
                    !why.contains(own),
                    "the canary is refused for the runner's own state: {why}"
                );
            }
        }
        drop(to);
        assert!(
            lacking.is_empty(),
            "the install left out {lacking:?} of {}",
            from.display()
        );
    })
    .unwrap();
}
