//! The file-system rules of the results of builds on one mounted file system of each type (ext4, xfs, btrfs), by what the file system
//! does, never by its name: the probe's clone and overlay facts, and jobs over the parts of a result.
//!
//! The mounts come from `test/runners/fs-matrix-setup.sh`; a job that asks for the runner's `fs-matrix` feature gets their
//! folder in `DRGNX_TEST_FS_MATRIX` (the runner's own word, `fs-matrix = "PATH"` in its `runner.conf`). A test that does
//! not find its mount fails and names it: this file is run by the stage that asks for the feature, never skipped.
#![cfg(target_os = "linux")]

use forseti::outputs::{Point, Reuse};
use forseti::results::Name;
use forseti::{JobTrust, OutputDecl, Role, TrimDecl};
use sleipnir::sync::outputs::PoolSlot;
use sleipnir::sync::register::Register;
use sleipnir::sync::results::{self, Ask, Ending, Limits, Store, Want};
use sleipnir::sync::{share, slot};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The folder of file system KIND, or a failure that names what is missing.
fn mount(b: &saman::Blocking, kind: &str) -> PathBuf {
    let base = stig::var("DRGNX_TEST_FS_MATRIX").unwrap_or_else(|| {
        panic!("DRGNX_TEST_FS_MATRIX is not set: run this with the runner's `fs-matrix` feature (test/runners/fs-matrix-setup.sh)")
    });
    let dir = Path::new(&base).join(kind);
    assert!(
        eitri::fs::present(b, &dir),
        "the {kind} mount {} is missing: test/runners/fs-matrix-setup.sh makes it",
        dir.display()
    );
    dir
}

fn slot() -> PoolSlot {
    PoolSlot {
        project: "p".into(),
        trust: JobTrust::Private,
        role: Role::Author,
        toolchain: "tc1".into(),
        output: "target".into(),
        lock: None,
    }
}

fn target() -> OutputDecl {
    OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: Point::Env("OUT_DIR".into()),
        mtime: false,
        reuse: Reuse::Always,
        trim: TrimDecl::default(),
    }
}

fn put(b: &saman::Blocking, dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref(&body)).unwrap();
}

/// What the runner's probe says of file system KIND: an overlay mounts in a user namespace, and it clones when REFLINKS.
fn probed(kind: &str, reflinks: bool) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("matrix-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let facts = share::probe(b, root.path()).facts;
        assert_eq!((facts.reflink, facts.overlay), (reflinks, true), "{kind}");
    })
    .unwrap();
}

#[test]
fn ext4_overlays_and_does_not_clone() {
    probed("ext4", false);
}

#[test]
fn xfs_clones() {
    probed("xfs", true);
}

#[test]
fn btrfs_clones() {
    probed("btrfs", true);
}

/// The shell of a job over the mount of S: RUN runs in the folder that the kernel shows, in a user and mount namespace of
/// its own. What it printed, or why it failed.
fn try_in_mount(b: &saman::Blocking, s: &results::Start, run: &str) -> Result<String, String> {
    let m = s.mount().expect("a mount");
    let opts = jord::linux::ownmount::options(&m, None).unwrap();
    let at = jord::linux::ownmount::point(&m.work);
    eitri::fs::create_dir_all(b, &at).unwrap();
    let script = format!(
        "set -e; mount -t overlay overlay -o \"$1\" \"$2\"; cd \"$2\"; {run}; cd /; umount \"$2\""
    );
    let out = jord::tool::limited(
        b,
        Path::new("unshare"),
        &[
            "-Urm",
            "sh",
            "-c",
            &script,
            "sh",
            &opts,
            at.to_str().unwrap(),
        ],
        &[],
        std::time::Duration::from_secs(60),
    )
    .expect("unshare runs");
    let text = |x: &[u8]| String::from_utf8_lossy(x).into_owned();
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        Err(format!("{opts}: {}", text(&out.stderr)))
    }
}

/// What the first writer of the named pipe AT writes: the open waits for it. (`eitri` reads regular files only.)
fn line_of(at: &Path) -> String {
    let pipe = rustix::fs::open(
        at,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    let mut buf = [0; 4096];
    let n = rustix::io::read(&pipe, &mut buf).unwrap();
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// [`try_in_mount`] of a job that must not fail.
fn in_mount(b: &saman::Blocking, s: &results::Start, run: &str) -> String {
    try_in_mount(b, s, run).unwrap()
}

/// Every entry of the current folder with its kind, mode and time, and the text of each file.
const LIST: &str =
    "find . -mindepth 1 -printf '%P %y %m %T@\\n' | sort; find . -type f | sort | xargs cat";

/// The kernel makes `work/work` of a mount with mode 0: opened under ROOT, so that the folder can be removed.
fn open_work(b: &saman::Blocking, root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for p in eitri::fs::read_dir(b, root.join("parts")).unwrap() {
        let w = p.unwrap().path().join("work/work");
        if eitri::fs::present(b, &w) {
            eitri::fs::set_permissions(b, &w, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}

/// No byte may be copied, and a result has the depth of the built-in setting.
const LIMITS: Limits = Limits {
    copy_cap: 0,
    stack_max: forseti::share::STACK_MAX,
};

/// Whether the result under ROOT that has two parts is one folder now.
fn joined(b: &saman::Blocking, root: &Path) -> bool {
    let tried = results::flatten(b, root, 2, &BTreeSet::new()).unwrap();
    tried
        .expect("a result is owed a flat folder")
        .flat
        .is_some()
}

/// A build, a build over it, and jobs over that one, on file system KIND with real mounts: what each job sees, before and
/// after the flat folder, also for a job that runs while the flat folder is made and its parts go.
fn results_of_builds(kind: &str) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("results-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let store = Store::new(root.path(), share::probe(b, root.path()), LIMITS);
        let src = tempfile::tempdir().unwrap();
        put(b, src.path(), "a.rs", "1");
        let tree = vec![("a.rs".to_string(), "blob-1".to_string())];
        let (slot, decl) = (slot(), target());
        let start = |job: &str, want: &Want| {
            store
                .start(
                    b,
                    &Ask {
                        job,
                        attempt: 1,
                        slot: &slot,
                        decl: &decl,
                        share: "objects",
                        key: "key",
                        src: src.path(),
                        tree: &tree,
                        want,
                    },
                )
                .unwrap()
        };
        let one = start("one", &Want::Build);
        for (rel, body) in [("d/keep", "k"), ("d/new", "1"), ("gone", "g"), ("again/old", "o")] {
            put(b, &one.files(), rel, body);
        }
        store.end(b, one, Ending::Passed, &tree).unwrap();
        // the second build writes, removes a file, makes a folder new and links, all through its mount
        let two = start("two", &Want::Build);
        in_mount(
            b,
            &two,
            "printf 2 > d/new; rm gone; rm -r again; mkdir again; printf n > again/new; ln -s d/keep link",
        );
        store.end(b, two, Ending::Passed, &tree).unwrap();
        let over = Want::Over(Name::new("two", "target"));
        let before = in_mount(b, &start("before", &over), LIST);
        assert!(before.contains("again/new f"), "{kind}: {before}");
        for hidden in ["gone", "again/old"] {
            assert!(!before.contains(hidden), "{kind}: {hidden}: {before}");
        }
        // a job over the two parts runs while they become one folder and its housekeeping runs
        let runs = start("runs", &over);
        let [ready, step] = ["ready", "step"].map(|n| {
            let at = root.path().join(n);
            let fifo = rustix::fs::FileType::Fifo;
            rustix::fs::mknodat(rustix::fs::CWD, &at, fifo, rustix::fs::Mode::RWXU, 0).unwrap();
            at
        });
        let script = format!(
            "echo in > '{}'; read x < '{}'; {LIST}; printf own > d/keep; chmod 700 d/new; rm link",
            ready.display(),
            step.display()
        );
        // the start goes to the job's thread and comes back with what the job saw
        let failed = ready.clone();
        let job = saman::spawn_thread("job-over-a-result", move |b| {
            let seen = try_in_mount(b, &runs, &script).unwrap_or_else(|e| {
                // the test waits for this pipe: it hears of the failure, and does not wait on
                eitri::fs::write_pipe(b, &failed, &e).unwrap();
                e
            });
            (runs, seen)
        })
        .unwrap();
        // the job has its mount open before the parts change: it opens the first pipe from inside of it
        assert_eq!(line_of(&ready), "in\n");
        results::sync(b, root.path()).unwrap();
        assert!(joined(b, root.path()), "{kind}");
        let swept = results::sweep(b, &mut Register::open(b, root.path()).unwrap());
        assert_eq!(swept.gone, 1, "{kind}: the part of the first job over the result");
        eitri::fs::write_pipe(b, &step, b"go\n").unwrap();
        let (runs, seen) = saman::join(b, job).unwrap();
        assert_eq!(seen, before, "{kind}: the job that ran beside the flat folder");
        store.end(b, runs, Ending::Passed, &tree).unwrap();
        let after = start("after", &over);
        assert_eq!(after.below.len(), 1, "{kind}: one folder");
        assert_eq!(in_mount(b, &after, LIST), before, "{kind}: the flat folder");
        // no byte was copied: the flat folder has one more name of the file that the first build wrote
        let inode = |dir: &Path| {
            let at = dir.join("files/d/keep");
            std::os::unix::fs::MetadataExt::ino(&eitri::fs::metadata(b, at).unwrap())
        };
        let parts = root.path().join("parts");
        assert_eq!(
            inode(&parts.join(&after.below[0].0)),
            inode(&parts.join("one.1.target")),
            "{kind}"
        );
        // the writes of the job that ran are in no part that others read: the next sync and flat folder find them so
        let three = start("three", &Want::Build);
        in_mount(b, &three, "printf 3 > three");
        store.end(b, three, Ending::Passed, &tree).unwrap();
        results::sync(b, root.path()).unwrap();
        assert!(joined(b, root.path()), "{kind}");
        open_work(b, root.path());
    })
    .unwrap();
}

/// A file that takes no further name (ext4 gives a file 65,000): the flat folder is not made and nothing is copied in its
/// place. The result stays on its parts, and a job over it runs.
#[test]
fn a_result_whose_files_cannot_be_linked_stays_on_its_parts_on_ext4() {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("links-")
            .tempdir_in(mount(b, "ext4"))
            .unwrap();
        let store = Store::new(root.path(), share::probe(b, root.path()), LIMITS);
        let src = tempfile::tempdir().unwrap();
        put(b, src.path(), "a.rs", "1");
        let tree = vec![("a.rs".to_string(), "blob-1".to_string())];
        let (slot, decl) = (slot(), target());
        let start = |job: &str, want: &Want| {
            let ask = Ask {
                job,
                attempt: 1,
                slot: &slot,
                decl: &decl,
                share: "objects",
                key: "key",
                src: src.path(),
                tree: &tree,
                want,
            };
            store.start(b, &ask).unwrap()
        };
        let one = start("one", &Want::Build);
        put(b, &one.files(), "lib", "1");
        let names = root.path().join("names");
        eitri::fs::create_dir(b, &names).unwrap();
        let full = (0..70_000)
            .find_map(|n| {
                eitri::fs::hard_link(b, one.files().join("lib"), names.join(n.to_string())).err()
            })
            .expect("ext4 has a limit");
        assert_eq!(full.kind(), std::io::ErrorKind::TooManyLinks);
        store.end(b, one, Ending::Passed, &tree).unwrap();
        let two = start("two", &Want::Build);
        in_mount(b, &two, "printf 2 > own");
        store.end(b, two, Ending::Passed, &tree).unwrap();
        results::sync(b, root.path()).unwrap();
        assert!(!joined(b, root.path()));
        results::sweep(b, &mut Register::open(b, root.path()).unwrap());
        let over = start("over", &Want::Over(Name::new("two", "target")));
        assert_eq!(over.below.len(), 2, "the parts");
        assert_eq!(in_mount(b, &over, "cat lib own"), "12");
        open_work(b, root.path());
    })
    .unwrap();
}

/// On file system KIND, which clones: where no overlay mounts, a job over a result works in a clone of it, and what it writes
/// is not in the result.
fn cloned_result(kind: &str) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("cloned-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let mut probed = share::probe(b, root.path());
        assert!(probed.facts.reflink, "{kind}: clone, as probed");
        probed.facts.overlay = false;
        // no byte may be copied: only a clone gives the build a start
        let store = Store::new(root.path(), probed, LIMITS);
        let src = tempfile::tempdir().unwrap();
        put(b, src.path(), "a.rs", "1");
        let tree = vec![("a.rs".to_string(), "blob-1".to_string())];
        let (slot, decl) = (slot(), target());
        let start = |job: &str, want: &Want| {
            let ask = Ask {
                job,
                attempt: 1,
                slot: &slot,
                decl: &decl,
                share: "objects",
                key: "key",
                src: src.path(),
                tree: &tree,
                want,
            };
            store.start(b, &ask).unwrap()
        };
        let one = start("one", &Want::Build);
        put(b, &one.files(), "d/lib", "1");
        store.end(b, one, Ending::Passed, &tree).unwrap();
        let over = Want::Over(Name::new("one", "target"));
        for (job, want) in [("build", &Want::Build), ("tests", &over)] {
            let s = start(job, want);
            assert!(s.mount().is_none(), "{kind}: {job}");
            let lib = s.files().join("d/lib");
            assert_eq!(
                eitri::fs::read_to_string(b, &lib).ok().as_deref(),
                Some("1"),
                "{kind}: {job}"
            );
            eitri::fs::write_in_place(b, &lib, b"2").unwrap();
        }
        let last = start("last", &over).files().join("d/lib");
        assert_eq!(eitri::fs::read_to_string(b, last).unwrap(), "1", "{kind}");
    })
    .unwrap();
}

#[test]
fn a_job_over_a_result_works_in_a_clone_on_xfs() {
    cloned_result("xfs");
}

#[test]
fn a_job_over_a_result_works_in_a_clone_on_btrfs() {
    cloned_result("btrfs");
}

/// On file system KIND: an attempt's own copy of an artifact holds the artifact's files, and what the job writes in it is
/// not in the artifact. A copy that is there already keeps what was written; one that was not finished is made again.
fn own_copy_of_an_artifact(kind: &str) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("cow-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let (artifact, copy) = (root.path().join("artifact"), root.path().join("copy"));
        let text = |dir: &Path| eitri::fs::read_to_string(b, dir.join("d/lib")).ok();
        put(b, &artifact, "d/lib", "1");
        put(b, &root.path().join("copy.part"), "half", "x");
        slot::own_copy(b, &artifact, &copy).unwrap();
        assert_eq!(text(&copy).as_deref(), Some("1"), "{kind}");
        assert!(!eitri::fs::present(b, copy.join("half")), "{kind}");
        eitri::fs::write_in_place(b, copy.join("d/lib"), b"2").unwrap();
        put(b, &copy, "d/new", "n");
        slot::own_copy(b, &artifact, &copy).unwrap();
        assert_eq!(text(&copy).as_deref(), Some("2"), "{kind}: the same copy");
        assert_eq!(text(&artifact).as_deref(), Some("1"), "{kind}");
        assert!(!eitri::fs::present(b, artifact.join("d/new")), "{kind}");
    })
    .unwrap();
}

#[test]
fn an_own_copy_leaves_the_artifact_unchanged_on_ext4() {
    own_copy_of_an_artifact("ext4");
}

#[test]
fn an_own_copy_leaves_the_artifact_unchanged_on_xfs() {
    own_copy_of_an_artifact("xfs");
}

#[test]
fn an_own_copy_leaves_the_artifact_unchanged_on_btrfs() {
    own_copy_of_an_artifact("btrfs");
}

#[test]
fn the_results_of_builds_on_ext4() {
    results_of_builds("ext4");
}

#[test]
fn the_results_of_builds_on_xfs() {
    results_of_builds("xfs");
}

#[test]
fn the_results_of_builds_on_btrfs() {
    results_of_builds("btrfs");
}
