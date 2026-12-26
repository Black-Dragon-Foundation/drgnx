//! The two questions of fact of the runner disk owners design (decisions 5 and 6).
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform; real `flock`s on a tmpfs root.

use super::*;
use crate::artifact::store::Store;
use forseti::ArtifactKey;
use forseti::artifact::Variant;

/// [D] (decision 5) One serve per runner root at a time: a second serve of the same hub refuses to start while the first
/// holds the root (a lock the kernel ends with the process); once the first is gone, a new one starts.
#[test]
fn a_second_serve_of_one_hub_refuses_while_the_first_holds_the_root() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = serve(b, d.path());
        let second = || {
            try_serve_as(
                b,
                d.path(),
                MachineRole::Dedicated,
                Shared::default(),
                Up::default(),
                |_| {},
            )
        };
        assert!(
            second().is_err(),
            "a second serve of the same hub started beside the first"
        );
        drop(first);
        assert!(
            second().is_ok(),
            "the root stays locked after the first serve ended"
        );
    })
    .unwrap();
}

/// [D] One account has one runner: a serve of another hub does not start while the first one lives, in the same folder or in
/// one of its own, and its refusal names the first one's folder, hub and process. Once the first is gone, it starts.
#[test]
fn a_serve_of_another_hub_is_refused_while_the_account_has_a_runner() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = serve(b, d.path());
        let other = |root: &str| {
            let root = d.path().join(root);
            try_serve_as(
                b,
                d.path(),
                MachineRole::Dedicated,
                Shared::default(),
                Up::default(),
                |c| {
                    c.hub_id = "hubB".into();
                    c.root = root;
                },
            )
        };
        for root in ["root", "root-b"] {
            let Err(e) = other(root) else {
                panic!("{root}: a second hub's runner started on the account");
            };
            assert_eq!(e.kind(), villa::Kind::Unavailable, "{root}");
            let holder = [
                d.path().join("root").display().to_string(),
                "hubA".to_string(),
                format!("process {}", std::process::id()),
                "another account".to_string(),
            ];
            for word in &holder {
                assert!(e.message().contains(word), "{root}: no {word:?} in {e}");
            }
        }
        drop(first);
        assert!(
            other("root-b").is_ok(),
            "the account stays locked after its runner ended"
        );
    })
    .unwrap();
}

/// [D] (decision 6) A restarted serve adopts a build that ended while it was down: it finds the attempt's folder with its
/// part and its result, and commits the artifact (the work is not lost).
#[test]
fn a_restarted_serve_commits_a_build_that_ended_while_it_was_down() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let key = ArtifactKey("9".repeat(64));
        let mut spec = crate::serve::tests_spec();
        spec.role = forseti::Role::Gate;
        spec.derived.build = Some(forseti::artifact::ArtifactBuild {
            kind: "command".into(),
            key: key.clone(),
            name: "t".into(),
            steps: vec![],
            keep: None,
            image: None,
        });
        let up = Up::default();
        let dir = attempts::dir(&root, "j1", 1);
        {
            let (mut s, out, _, _) = serve_up(
                b,
                d.path(),
                MachineRole::Dedicated,
                Shared::default(),
                None,
                None,
                up.clone(),
            );
            hello(b, &mut s);
            out.take();
            offer_and_start(b, &mut s, &out, &spec);
            // the build writes into its part while serve is down
            let part = Store::at(&root)
                .begin_at(
                    b,
                    &dir,
                    spec.project.as_str(),
                    Variant::Gate,
                    "command",
                    &key,
                )
                .unwrap()
                .part()
                .unwrap();
            eitri::replace_file(b, &part.path().join("f"), b"made".as_slice()).unwrap();
            drop(part.release());
        }
        // the job ended while no serve ran: its result is there, its unit is not
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            br#"{"verdict":"Pass"}"#,
        )
        .unwrap();
        saman::lock(&up).clear();
        // the fake commits into the runner folder's store, as the real platform does
        eitri::replace_file(b, &d.path().join(COMMITS), b"".as_slice()).unwrap();
        let (mut s, out, _, _) = serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        hello(b, &mut s);
        // the hub names the attempt it knew and reads its log from the start
        s.handle(
            b,
            Frame::Attach {
                r: jr(),
                log_offset: 0,
            },
        );
        assert!(s.pump(b, true) == Next::Go);
        s.cleanup(b);
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Committed { .. })),
            "the restarted serve did not commit the build: {}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
        assert!(
            Store::at(&root)
                .path(b, spec.project.as_str(), Variant::Gate, "command", &key)
                .is_some(),
            "the artifact is not in the store"
        );
    })
    .unwrap();
}

/// A child process that holds the maker lock of ITEM under ROOT (a shared `flock`) and writes to the fifo READY once it
/// does. It then runs SCRIPT. The parent reads READY: a blocking read is the event, no poll.
fn maker_child(
    b: &saman::Blocking,
    root: &Path,
    item: &str,
    ready: &Path,
    script: &str,
) -> draugr::StdChild {
    let lock = root.join(crate::sync::guard::lock_rel(item));
    eitri::fs::create_dir_all(b, lock.parent().unwrap()).unwrap();
    let body = format!("echo > {}; {script}", ready.display());
    let spec = draugr::Spec {
        program: "flock".into(),
        args: vec![
            std::ffi::OsString::from("-s"),
            // no fork: the child is the one process that holds the lock, so a kill ends the lock
            std::ffi::OsString::from("-F"),
            lock.into_os_string(),
            std::ffi::OsString::from("sh"),
            std::ffi::OsString::from("-c"),
            std::ffi::OsString::from(body),
        ],
        env: jord::tool::tool_env(b, &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    draugr::spawn_direct(b, &spec, &draugr::Opts::default()).unwrap()
}

/// A fifo at PATH.
fn fifo(_b: &saman::Blocking, path: &Path) {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
}

/// Blocks until a writer has written to the fifo PATH.
fn wait_fifo(_b: &saman::Blocking, path: &Path) {
    let r = rustix::fs::open(path, rustix::fs::OFlags::RDONLY, rustix::fs::Mode::empty()).unwrap();
    rustix::io::read(&r, &mut [0u8; 8]).unwrap();
}

/// [D] real flock, a child process (gap 3: the kernel is the event) A maker in another process holds the item's lock: the
/// waiter does not return while it lives, returns when it ends, and returns when it is killed. One waiter per item is
/// the serve's own set; here the waiter is the blocking helper itself.
#[test]
fn a_waiter_returns_when_a_maker_in_another_process_ends_or_dies() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let item = "import:gate:p:k";
        for how in ["ends", "dies"] {
            let (ready, go) = (
                root.join(format!("ready-{how}")),
                root.join(format!("go-{how}")),
            );
            fifo(b, &ready);
            fifo(b, &go);
            let script = if how == "ends" {
                format!("read x < {}", go.display())
            } else {
                "exec sleep 300".to_string()
            };
            let mut child = maker_child(b, root, item, &ready, &script);
            // the child holds the lock from here
            wait_fifo(b, &ready);
            // the waiter says `started` right before it blocks, and says on return whether the maker had been told to
            // end: no sleep, the order is the channels'
            let (started_tx, started_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let waited = root.to_path_buf();
            saman::spawn_thread("test-waiter", move |b| {
                crate::sync::guard::wait_free(b, &waited, item, || {
                    annall::done(started_tx.send(()), "the waiter's start");
                })
                .unwrap();
                // the instant the wait returns, the maker must be gone: the child is told to end only after this
                // thread is running, and a process end takes far longer than this probe
                let lock = waited.join(crate::sync::guard::lock_rel(item));
                let live = eitri::claim::probe(b, &lock).unwrap() == eitri::claim::Probe::Live;
                annall::done(done_tx.send(live), "the waiter's end");
            })
            .unwrap();
            saman::recv(b, &started_rx).unwrap();
            if how == "ends" {
                let w =
                    rustix::fs::open(&go, rustix::fs::OFlags::WRONLY, rustix::fs::Mode::empty())
                        .unwrap();
                rustix::io::write(&w, b"x").unwrap();
            } else {
                child.kill().unwrap();
            }
            assert!(
                !saman::recv(b, &done_rx).unwrap(),
                "the waiter got the lock while the maker still held it ({how})"
            );
            child.wait().unwrap();
        }
    })
    .unwrap();
}
