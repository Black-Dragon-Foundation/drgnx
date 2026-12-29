//! The recorder with real processes and no podman (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 9): the shim
//! `drgnx-njosn` against a stand-in helper and against the real [`Recorder`]. Seccomp user notification needs a real
//! kernel; a container that refuses it fails these rows (no skip).
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use forseti::recorded::{LossReason, NoTraceReason, Outcome, Read, ReadKind};
use sleipnir::helper::recorder::{Recorder, SOCK};
use sleipnir::linux::jobexec::RecordSpec;

use crate::support;

const SHIM: &str = env!("CARGO_BIN_EXE_drgnx-njosn");

fn shim(sock: &Path, nonce: u64, cmd: &[&str]) -> draugr::Spec {
    let mut args = vec![
        "record".to_string(),
        "--sock".into(),
        sock.display().to_string(),
        "--nonce".into(),
        nonce.to_string(),
        "--".into(),
    ];
    args.extend(cmd.iter().map(|s| s.to_string()));
    support::spec(SHIM, &args, &[])
}

/// The tree of a recording: its canonical path and a file in it.
fn tree(b: &saman::Blocking, d: &Path) -> PathBuf {
    let t = eitri::fs::canonicalize(b, d).unwrap().join("tree");
    eitri::fs::create_dir_all(b, &t).unwrap();
    eitri::replace_file(b, &t.join("data.txt"), b"x").unwrap();
    t
}

fn record_spec(tree: &Path, nonce: u64) -> RecordSpec {
    RecordSpec {
        nonce,
        untraced: None,
        mounts: njosn::MountTable::new(vec![
            ("/".into(), njosn::MountClass::Artifact),
            (tree.to_path_buf(), njosn::MountClass::Tree),
        ]),
        trace: forseti::recorded::TraceSpec::default(),
        tables_dir: None,
        maps: vec![],
        lowers: vec![],
    }
}

/// With no helper behind the socket the command runs untraced, as itself.
#[test]
fn the_shim_runs_cmd_untraced_without_a_helper() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("ran");
        let script = format!("echo ran > {}", out.display());
        let r = support::run(
            b,
            shim(&d.path().join("no.sock"), 1, &["/bin/sh", "-c", &script]),
        );
        assert_eq!(r.status.code(), Some(0), "{}", r.stderr_text());
        assert_eq!(
            eitri::read_string(b, &out, eitri::SMALL_FILE)
                .unwrap()
                .trim(),
            "ran"
        );
    })
    .unwrap();
}

/// A filter that the helper did not take would block every notified call for ever: the shim ends with 125 and the
/// command does not run.
#[test]
fn the_shim_exits_125_when_the_fd_is_not_taken() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("h.sock");
        let listener = eitri::socket::listen_unix(b, &sock).unwrap();
        let out = d.path().join("ran");
        let script = format!("echo ran > {}", out.display());
        let mut child = support::start(
            b,
            &shim(&sock, 1, &["/bin/sh", "-c", &script]),
            false,
            draugr::Redirect::Inherit,
            draugr::Redirect::Inherit,
        );
        let (mut s, _) = listener.accept().unwrap();
        let mut hello = String::new();
        BufReader::new(s.try_clone().unwrap())
            .read_line(&mut hello)
            .unwrap();
        assert!(hello.contains("\"nonce\":1"), "{hello}");
        s.write_all(b"no\n").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(125));
        assert!(!eitri::fs::present(b, &out), "the command ran");
    })
    .unwrap();
}

/// The real recorder takes the shim's listener, and the files that the command reads come out as reads of the stage.
#[test]
fn the_helper_takes_the_shims_listener_and_sees_its_command_read() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = tree(b, d.path());
        let rec = Recorder::start(b, d.path(), record_spec(&t, 42)).unwrap();
        let file = t.join("data.txt");
        let r = support::run(
            b,
            shim(
                &d.path().join(SOCK),
                42,
                &["/bin/cat", file.to_str().unwrap()],
            ),
        );
        assert_eq!(r.status.code(), Some(0), "{}", r.stderr_text());
        let got = rec.finish(b);
        assert!(
            got.stage_wide.contains(&Read {
                path: "data.txt".into(),
                kind: ReadKind::Content
            }),
            "{:?}",
            got.stage_wide
        );
        // the stage wrote no tables, which is the one thing that is lost; nothing else
        match &got.outcome {
            Outcome::Incomplete(l) => assert!(
                l.iter().all(|l| l.reason == LossReason::UnreadPath),
                "{l:?}"
            ),
            o => panic!("{o:?}"),
        }
    })
    .unwrap();
}

/// A shim with another attempt's nonce is refused: it does not run its command, and the recording is untraced.
#[test]
fn the_helper_refuses_a_shim_with_a_wrong_nonce() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = tree(b, d.path());
        let rec = Recorder::start(b, d.path(), record_spec(&t, 42)).unwrap();
        let out = d.path().join("ran");
        let script = format!("echo ran > {}", out.display());
        let r = support::run(
            b,
            shim(&d.path().join(SOCK), 43, &["/bin/sh", "-c", &script]),
        );
        assert_eq!(r.status.code(), Some(125));
        assert!(!eitri::fs::present(b, &out));
        assert_eq!(
            rec.finish(b).outcome,
            Outcome::Untraced(NoTraceReason::NoHandoff)
        );
    })
    .unwrap();
}
