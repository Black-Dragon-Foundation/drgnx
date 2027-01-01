//! The private view, mounted (docs/develop/gleipnir.md, "The private view"). Every row needs `/dev/fuse` and a user and
//! mount namespace of its own, so every row is ignored: the stage `agent-sandbox` runs them. test-pattern: a temp folder,
//! made-up files, and a rule that the test holds: the names of secrets of the crate stig and a set of paths.
#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{ErrorKind, Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gleipnir::view::serve::{Mounted, mount};
use gleipnir::view::{Answer, Rule, View};
use saman::Blocking;

const NEEDS: &str = "needs /dev/fuse and a mount namespace: the stage agent-sandbox";

#[derive(Default)]
struct Fake {
    listed: Mutex<BTreeSet<PathBuf>>,
    number: AtomicU64,
    silent: AtomicBool,
}

impl Fake {
    fn list(&self, paths: &[&Path]) {
        *saman::lock(&self.listed) = paths.iter().map(|p| p.to_path_buf()).collect();
        self.number.fetch_add(1, Ordering::SeqCst);
    }
}

struct Shared(Arc<Fake>);

impl Rule for Shared {
    fn refuses(&self, path: PathBuf) -> Answer<'_> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let listed = saman::lock(&self.0.listed);
        let kept = stig::secret::named(&name) || path.ancestors().any(|p| listed.contains(p));
        let why = if self.0.silent.load(Ordering::SeqCst) {
            Some("no word from the hub".to_owned())
        } else {
            kept.then(|| "kept".to_owned())
        };
        Box::pin(async move { why })
    }

    fn number(&self) -> u64 {
        self.0.number.load(Ordering::SeqCst)
    }
}

/// A project with its view mounted. The fields drop in this order: the mount first, then the pool that answers it.
struct Fx {
    mounted: Mounted,
    _pool: saman::Executor,
    rule: Arc<Fake>,
    base: PathBuf,
    root: PathBuf,
    at: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fx {
    /// MAKE puts the files into the project before it is mounted.
    fn new(b: &Blocking, make: impl FnOnce(&Path)) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let base = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let (root, at) = (base.join("project"), base.join("view"));
        eitri::fs::create_dir_all(b, &root).unwrap();
        eitri::fs::create_dir_all(b, &at).unwrap();
        make(&root);
        let rule = Arc::new(Fake::default());
        // not the test's own thread: it blocks in the reads that the pool answers
        let pool = saman::Executor::new(2).unwrap();
        let view = pool
            .drive(View::new(root.clone(), Shared(rule.clone())))
            .unwrap();
        let mounted = mount(view, &at, pool.handle()).expect(NEEDS);
        Fx {
            mounted,
            _pool: pool,
            rule,
            base,
            root,
            at,
            _dir: dir,
        }
    }
}

fn put(b: &Blocking, path: &Path, text: &str) {
    eitri::fs::write(b, path, text).unwrap();
}

/// PATH written as many editors save: a new file beside it, renamed over it.
fn save(b: &Blocking, path: &Path, text: &str) {
    let new = path.with_extension("saving");
    put(b, &new, text);
    eitri::fs::rename(b, &new, path).unwrap();
}

fn text(b: &Blocking, path: &Path) -> String {
    eitri::fs::read_to_string(b, path).unwrap()
}

fn refused(b: &Blocking, path: &Path) {
    let got = eitri::fs::read_to_string(b, path).map_err(|e| e.kind());
    assert_eq!(got, Err(ErrorKind::PermissionDenied), "{}", path.display());
}

fn run(test: impl FnOnce(&Blocking)) {
    saman::entry(test).unwrap();
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_private_name_is_listed_and_not_opened() {
    run(|b| {
        let fx = Fx::new(b, |root| {
            put(b, &root.join(".env"), "MADE_UP=1");
            put(b, &root.join("ok.txt"), "text");
        });
        assert_eq!(text(b, &fx.at.join("ok.txt")), "text");
        assert!(eitri::fs::present(b, fx.at.join(".env")));
        refused(b, &fx.at.join(".env"));
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_save_by_rename_stays_hidden_and_a_new_private_file_is_hidden() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join(".env"), "MADE_UP=1"));
        refused(b, &fx.at.join(".env"));
        save(b, &fx.root.join(".env"), "MADE_UP=2");
        refused(b, &fx.at.join(".env"));
        put(b, &fx.root.join("new.key"), "made up");
        refused(b, &fx.at.join("new.key"));
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_normal_file_saved_by_rename_or_in_place_shows_its_new_text() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("a.txt"), "one"));
        let seen = fx.at.join("a.txt");
        assert_eq!(text(b, &seen), "one");
        save(b, &fx.root.join("a.txt"), "a longer second text");
        assert_eq!(text(b, &seen), "a longer second text");
        put(b, &fx.root.join("a.txt"), "three");
        assert_eq!(text(b, &seen), "three");
    });
}

/// The program in the sandbox cannot give a listed file a second name, in the view or out of it: the view makes no link
/// and renames nothing, and another folder is another file system.
#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_listed_file_is_neither_linked_nor_renamed_through_the_view() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("mine.txt"), "made up"));
        fx.rule.list(&[&fx.root.join("mine.txt")]);
        let kept = fx.at.join("mine.txt");
        assert!(eitri::fs::hard_link(b, &kept, fx.at.join("second")).is_err());
        assert!(eitri::fs::rename(b, &kept, fx.at.join("second")).is_err());
        let out = fx.base.join("out");
        let linked = eitri::fs::hard_link(b, &kept, &out).map_err(|e| e.kind());
        assert_eq!(linked, Err(ErrorKind::CrossesDevices));
        let moved = eitri::fs::rename(b, &kept, &out).map_err(|e| e.kind());
        assert_eq!(moved, Err(ErrorKind::CrossesDevices));
        assert_eq!(text(b, &fx.root.join("mine.txt")), "made up");
        assert!(!eitri::fs::present(b, &out));
        assert!(!eitri::fs::present(b, fx.root.join("second")));
    });
}

/// The kernel keeps a size for a moment and cuts a read at it: an open right after a change must read the file of now.
#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_file_that_grew_or_got_shorter_is_read_whole_at_once() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("a.txt"), "one"));
        let (on_disk, seen) = (fx.root.join("a.txt"), fx.at.join("a.txt"));
        assert_eq!(text(b, &seen), "one");
        for turn in 0..20 {
            let grown = "one and more ".repeat(turn + 2);
            put(b, &on_disk, &grown);
            assert_eq!(text(b, &seen), grown, "grown, turn {turn}");
            // no zero bytes at its end, none of the longer text
            put(b, &on_disk, "short");
            assert_eq!(text(b, &seen), "short", "shorter, turn {turn}");
        }
    });
}

/// An open drops kept attributes from the thread that answers it: opens and saves of one file at once all end.
#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn many_opens_of_a_file_that_changes_all_end() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("a.txt"), "one"));
        let on_disk = fx.root.join("a.txt");
        let readers: Vec<_> = (0..8)
            .map(|n| {
                let seen = fx.at.join("a.txt");
                saman::spawn_thread(&format!("reader-{n}"), move |b| {
                    for _ in 0..200 {
                        // a save can take the file away between its open and its judgement
                        match eitri::fs::read_to_string(b, &seen) {
                            Ok(_) => {}
                            Err(e) => assert_eq!(e.kind(), ErrorKind::NotFound, "{e}"),
                        }
                    }
                })
                .unwrap()
            })
            .collect();
        let mut turn = 0;
        while !readers.iter().all(|r| r.is_finished()) {
            turn += 1;
            save(b, &on_disk, &"x".repeat(turn % 5000 + 1));
        }
        for reader in readers {
            saman::join(b, reader).unwrap();
        }
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_changed_deny_list_holds_at_the_next_open_and_stops_reads_of_an_open_file() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("a.txt"), "text"));
        let seen = fx.at.join("a.txt");
        let mut open = eitri::open_read(b, &seen).unwrap();
        let mut got = String::new();
        open.read_to_string(&mut got).unwrap();
        assert_eq!(got, "text");
        fx.rule.list(&[&fx.root.join("a.txt")]);
        fx.mounted.rejudge();
        open.rewind().unwrap();
        // the kernel gives a failed read of a page as an input error, whatever the view said
        got.clear();
        assert!(open.read_to_string(&mut got).is_err());
        assert_eq!(got, "");
        refused(b, &seen);
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_change_of_the_rule_holds_below_a_folder_that_the_kernel_keeps() {
    run(|b| {
        let fx = Fx::new(b, |root| {
            eitri::fs::create_dir_all(b, root.join("sub")).unwrap();
            put(b, &root.join("sub/a.txt"), "text");
        });
        let seen = fx.at.join("sub/a.txt");
        assert_eq!(text(b, &seen), "text");
        // the folder's name is in the kernel now; the next open below it still asks
        fx.rule.list(&[&fx.root.join("sub")]);
        fx.mounted.rejudge();
        refused(b, &seen);
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn no_word_from_the_hub_refuses_every_open() {
    run(|b| {
        let fx = Fx::new(b, |root| put(b, &root.join("a.txt"), "text"));
        fx.rule.silent.store(true, Ordering::SeqCst);
        refused(b, &fx.at.join("a.txt"));
        assert!(eitri::fs::read_dir(b, &fx.at).is_err());
    });
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn a_link_is_shown_as_a_link_and_a_link_to_a_private_file_gives_no_text() {
    run(|b| {
        let fx = Fx::new(b, |root| {
            put(b, &root.join(".env"), "MADE_UP=1");
            eitri::fs::symlink(b, ".env", root.join("to-env")).unwrap();
            eitri::fs::symlink(b, "../elsewhere", root.join("out")).unwrap();
        });
        // followed as a program follows it: the link leads to a name in the view, which is judged
        let target = eitri::fs::canonicalize(b, fx.at.join("to-env")).unwrap();
        assert_eq!(target, fx.at.join(".env"));
        refused(b, &target);
        let out = eitri::fs::read_link(b, fx.at.join("out")).unwrap();
        assert_eq!(out, Path::new("../elsewhere"));
        assert!(!eitri::fs::present(b, fx.base.join("elsewhere")));
    });
}

/// PROGRAM with ARGS in DIR, and what it printed; it must end well.
fn printed(b: &Blocking, home: &Path, dir: &Path, program: &str, args: &[&str]) -> String {
    let path = stig::var_os("PATH").unwrap_or_default();
    let vars = [
        (stig::HOME_VAR, home.to_str().unwrap()),
        ("PATH", path.to_str().unwrap()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
    ];
    let spec = draugr::Spec {
        program: program.into(),
        args: args.iter().map(OsString::from).collect(),
        env: vars
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect(),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run(b, spec, Duration::from_secs(120)).unwrap();
    let errors = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{program} {args:?}: {errors}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
#[ignore = "needs /dev/fuse: the stage agent-sandbox"]
fn git_reads_mapped_files_in_the_view() {
    run(|b| {
        let fx = Fx::new(b, |root| {
            put(b, &root.join("a.txt"), "text\n");
            for args in [
                &["init", "-q"][..],
                &["add", "a.txt"],
                &["commit", "-q", "-m", "one"],
            ] {
                printed(b, root, root, "git", args);
            }
        });
        let status = printed(b, &fx.base, &fx.at, "git", &["status", "--porcelain"]);
        assert_eq!(status, "");
        let shown = printed(b, &fx.base, &fx.at, "git", &["show", "HEAD:a.txt"]);
        assert_eq!(shown, "text\n");
    });
}

/// The lane holds what does not depend on the load of the machine: each file is found, and the kernel asks about each
/// file once. The time is printed only: the lane shares its machine, and the ratio to the folder's own pass moves with
/// the load too (4.6 to 17 in the runs on record). The limit, 1 s for the best second pass through the view, is judged
/// by hand on a free machine before an install:
/// `unshare --user --map-root-user --mount cargo nextest run --locked --release -p gleipnir --test view_mounted
/// --run-ignored all --success-output immediate -E 'test(=speed_of_a_search_over_50000_files)'`.
#[test]
#[ignore = "timing: needs /dev/fuse: the stage agent-sandbox, in a release build"]
fn speed_of_a_search_over_50000_files() {
    run(|b| {
        let fx = Fx::new(b, |root| {
            let line = "a line of made-up text with nothing to find in it\n";
            let file = line.repeat(2048 / line.len());
            for folder in 0..500 {
                let folder = root.join(format!("d{folder}"));
                eitri::fs::create_dir_all(b, &folder).unwrap();
                for n in 0..100 {
                    put(b, &folder.join(format!("f{n}.txt")), &file);
                }
            }
        });
        let search = |at: &Path| {
            let from = stund::real::Instant::now();
            let found = printed(b, &fx.base, at, "rg", &["--count-matches", "made-up", "."]);
            let took = from.elapsed();
            assert_eq!(found.lines().count(), 50_000);
            took
        };
        // three turns of the folder itself and of the view, each twice: the second pass has the kernel's caches
        let mut best = Duration::MAX;
        for turn in 1..=3 {
            let direct = [search(&fx.root), search(&fx.root)];
            let before = fx.mounted.counts();
            let view = [search(&fx.at), search(&fx.at)];
            best = best.min(view[1]);
            annall::out_line(&format!(
                "turn {turn}: folder {direct:?}, view {view:?} (first and second pass)"
            ));
            // for each file and pass of the two passes
            let per_file: Vec<(String, f64)> = fx
                .mounted
                .counts()
                .iter()
                .zip(before)
                .map(|((name, after), (_, before))| {
                    (name.to_string(), (after - before) as f64 / 100_000.0)
                })
                .collect();
            let shown: Vec<String> = per_file
                .iter()
                .map(|(name, each)| format!("{name} {each:.2}"))
                .collect();
            annall::out_line(&format!("turn {turn}: requests for each file: {shown:?}"));
            for (name, each) in &per_file {
                // as measured, with no room for a second request for each file
                let most = match name.as_str() {
                    "lookup" | "open" | "read" | "release" => 1.05,
                    _ => 0.05,
                };
                assert!(
                    *each <= most,
                    "turn {turn}: {name} {each:.2} for each file, at most {most}"
                );
            }
        }
        annall::out_line(&format!("best second pass: {best:?}"));
    });
}
