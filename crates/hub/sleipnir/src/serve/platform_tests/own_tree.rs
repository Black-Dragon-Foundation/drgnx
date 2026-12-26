//! The tree that a job works in on a machine whose file system mounts no overlay: a copy of the checkout, the attempt's
//! own.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, with a real mirror and checkout (real git); no container
//! starts, so what it would be given is read from its podman arguments.

use super::*;
use crate::sync::mirror::Mirror;
use crate::sync::testutil;
use std::path::PathBuf;

/// What the start of a job left.
struct Started {
    d: tempfile::TempDir,
    /// The source that the job was launched with.
    src: PathBuf,
    /// The podman arguments of each container: the listing's, when there is one, then the job's.
    containers: Vec<Vec<String>>,
}

impl Started {
    fn dir(&self) -> PathBuf {
        attempts::dir(&self.d.path().join("root"), "j1", 1)
    }
}

/// The mount at `/work` in the podman arguments WORDS.
fn work(words: &[String]) -> &str {
    words
        .iter()
        .find(|w| w.contains(":/work:"))
        .expect("a mount at /work")
}

/// Starts `jr()` of SPEC on a machine that mounts layers (LAYERS) or none. SYNCED: its inputs are a commit with the file
/// `a`; else its source is the attempt's own empty folder. LISTED: its units are listed first.
fn started(
    b: &saman::Blocking,
    spec: forseti::JobSpec,
    (layers, synced, listed): (bool, bool, bool),
) -> Started {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(b, d.path());
    {
        let mut c = saman::lock(&calls);
        c.no_layers = !layers;
        c.units = Some("a crates/a\n".into());
    }
    hello(b, &mut s);
    let input_key = if synced { "k1" } else { "" };
    let job = Frame::Job {
        r: jr(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: input_key.into(),
        head: None,
        est: Default::default(),
    };
    s.handle(b, job);
    if synced {
        let (repo, commit) = testutil::repo(b, d.path(), &[(b"a", b"a\n")]);
        let mirror = Mirror::ensure(b, &d.path().join("root"), "r1").unwrap();
        let to = mirror.git_dir.display().to_string();
        testutil::user_git(b, &repo, &["push", "-q", &to, "HEAD:refs/heads/main"]);
        let have = Frame::SyncHave {
            r: jr(),
            repo: "r1".into(),
            input_key: input_key.into(),
            commit,
            tree: String::new(),
            manifest: vec![],
        };
        s.handle(b, have);
    }
    if listed {
        let ask = Frame::UnitsAsk {
            r: jr(),
            argv: vec!["list".into()],
            output: None,
        };
        s.handle(b, ask);
    }
    let start = Frame::Start {
        r: jr(),
        image: Some(TESTS_IMAGE.into()),
        env: vec![],
        net_hosts: vec![],
        net: vec![],
        pins: vec![],
        parser: String::new(),
    };
    s.handle(b, start);
    if listed {
        let plan = Frame::UnitsPlan {
            r: jr(),
            why: None,
            argv: None,
            skip: false,
            then: None,
            views: vec![],
        };
        s.handle(b, plan);
    }
    let c = saman::lock(&calls);
    let frames = out.take();
    let (_, src) = c.launched.first().unwrap_or_else(|| panic!("{frames:?}"));
    Started {
        src: src.clone(),
        containers: c.containers.clone(),
        d,
    }
}

/// [D] (a machine with ext4 below the runner folder and a kernel that refuses overlays: every job ended `infra: setup`) With
/// no overlay the job works in a copy of the checkout, mounted for it alone, and what it writes never reaches the
/// checkout. Where overlays mount, its source is the checkout under its layer.
#[test]
fn a_job_on_a_file_system_with_no_overlay_works_in_its_own_copy() {
    saman::entry(|b| {
        let one = started(b, super::super::tests_spec(), (false, true, false));
        let copy = one.dir().join("tree");
        assert_eq!(one.src, copy);
        let want = format!("{}:/work:rw,Z", copy.display());
        assert_eq!(work(&one.containers[0]), want);
        assert_eq!(eitri::fs::read(b, copy.join("a")).unwrap(), b"a\n");

        let two = started(b, super::super::tests_spec(), (true, true, false));
        assert!(
            two.src.starts_with(two.d.path().join("root/slots")),
            "{:?}",
            two.src
        );
        let layer = work(&two.containers[0]);
        assert!(layer.contains("tree.work.mnt:/work:rw"), "{layer}");
    })
    .unwrap();
}

/// [D] A job with no synced inputs has a source of its own already: with no overlay it is mounted for the job to write, and
/// its listing runs in the same one.
#[test]
fn the_attempts_own_source_is_written_as_it_is_with_no_overlay() {
    saman::entry(|b| {
        let s = started(b, super::super::tests_spec(), (false, false, true));
        let want = format!("{}:/work:rw,Z", s.dir().join("src").display());
        let [listing, job] = s.containers.as_slice() else {
            panic!("two containers, not {:?}", s.containers);
        };
        assert_eq!(work(listing), want);
        assert_eq!(work(job), want);
    })
    .unwrap();
}

/// [D] An output folder is mounted inside the tree: the copy has a mountpoint for it, as a layer would get one.
#[test]
fn the_copy_has_a_mountpoint_for_each_output() {
    saman::entry(|b| {
        let s = started(b, spec_with_target(), (false, true, false));
        assert!(eitri::fs::is_dir(b, s.dir().join("tree/target")));
    })
    .unwrap();
}
