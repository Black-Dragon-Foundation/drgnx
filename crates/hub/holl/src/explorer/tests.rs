//! test-pattern: a folder made in a temporary place, listed, marked and watched; each wait has a bound of seconds.

use super::*;
use runstav::methods::explorer::{Head, Mark};
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Proves (large case): a status of 100,000 changed files holds the first 10,000 for Source Control and counts them
/// all; a rename has its old name and the two sides stay apart.
#[test]
fn a_very_large_status_holds_its_first_changes_and_counts_all() {
    let mut out = b"# branch.head main\0# branch.upstream origin/main\0".to_vec();
    out.extend(b"2 RM N... 100644 100644 100644 aaaaaaa bbbbbbb R100 new\0old\0");
    for i in 0..100_000 {
        out.extend(format!("? f{i}\0").into_bytes());
    }
    let st = marks::parse(&out);
    assert_eq!((st.total, st.changes.len()), (100_001, 10_000));
    assert!(st.upstream);
    let first = &st.changes[0];
    let sides = (first.staged.as_deref(), first.unstaged.as_deref());
    assert_eq!(
        (first.path.as_str(), sides),
        ("new", (Some("R"), Some("M")))
    );
    assert_eq!(first.from.as_deref(), Some("old"));
    assert_eq!(st.changes[1].unstaged.as_deref(), Some("?"));
}

fn made(files: &[&str], folders: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for f in folders {
        saman::entry(|b| eitri::fs::create_dir_all(b, dir.path().join(f)))
            .unwrap()
            .unwrap();
    }
    for f in files {
        let at = dir.path().join(f);
        if let Some(up) = at.parent() {
            saman::entry(|b| eitri::fs::create_dir_all(b, up))
                .unwrap()
                .unwrap();
        }
        saman::entry(|b| eitri::fs::write(b, &at, "x"))
            .unwrap()
            .unwrap();
    }
    dir
}

/// [`read_window`] on a token of the test's own.
fn win(dir: &Path, exclude: &Exclude, offset: usize, limit: usize) -> Result<ListAnswer, Error> {
    saman::entry(|b| read_window(b, dir, exclude, offset, limit)).unwrap()
}

fn names(a: &ListAnswer) -> Vec<String> {
    a.entries
        .iter()
        .map(|e| format!("{}{}", e.name, if e.folder { "/" } else { "" }))
        .collect()
}

fn all(dir: &Path) -> ListAnswer {
    win(dir, &Exclude::default(), 0, 1000).unwrap()
}

/// Classic `natural_sort_folders_first`: folders come first, then names in natural, case-insensitive order.
#[test]
fn natural_sort_folders_first() {
    let dir = made(
        &["file10", "file2", "Beta.txt", "alpha.txt"],
        &["zeta", "Alpha"],
    );
    assert_eq!(
        names(&all(dir.path())),
        [
            "Alpha/",
            "zeta/",
            "alpha.txt",
            "Beta.txt",
            "file2",
            "file10"
        ]
    );
}

/// The design note's state "an empty folder says so": no entries and a total of none, not an error.
#[test]
fn an_empty_folder_says_so() {
    let dir = made(&[], &[]);
    let a = all(dir.path());
    assert!(a.entries.is_empty());
    assert_eq!(a.total, 0);
}

/// The state "a folder that cannot be read shows why in place": the error names the folder and the reason.
#[test]
fn a_folder_that_cannot_be_read_shows_why_in_place() {
    let dir = made(&["f"], &[]);
    let missing = win(&dir.path().join("none"), &Exclude::default(), 0, 10).unwrap_err();
    assert_eq!(missing.path.as_deref(), Some("dir"));
    assert!(missing.message.contains("no such folder"), "{missing:?}");
    let file = win(&dir.path().join("f"), &Exclude::default(), 0, 10).unwrap_err();
    assert!(file.message.contains("not a folder"), "{file:?}");
}

/// A window is a slice of the sorted list, and the total says what is past it.
#[test]
fn a_window_holds_a_slice_and_the_total() {
    let files: Vec<String> = (0..10).map(|i| format!("f{i:02}")).collect();
    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let dir = made(&refs, &[]);
    let a = win(dir.path(), &Exclude::default(), 3, 4).unwrap();
    assert_eq!(names(&a), ["f03", "f04", "f05", "f06"]);
    assert_eq!(a.total, 10);
    let past = win(dir.path(), &Exclude::default(), 8, 100).unwrap();
    assert_eq!(names(&past), ["f08", "f09"]);
    let beyond = win(dir.path(), &Exclude::default(), 50, 100).unwrap();
    assert!(beyond.entries.is_empty());
    assert_eq!(beyond.total, 10);
}

/// The names left out do not count in the total; the default set and a set of the caller's (names and globs).
#[test]
fn excluded_names_are_left_out_and_not_counted() {
    let dir = made(&["a", "keep.rs", "x.tmp", ".DS_Store"], &[".git", "build"]);
    let by_default = all(dir.path());
    assert_eq!(names(&by_default), ["build/", "a", "keep.rs", "x.tmp"]);
    assert_eq!(by_default.total, 4);
    let own = Exclude::new(vec!["build".into(), "*.tmp".into(), "?".into()]);
    let a = win(dir.path(), &own, 0, 100).unwrap();
    assert_eq!(names(&a), [".git/", ".DS_Store", "keep.rs"]);
    assert_eq!(a.total, 3);
}

/// A dot file is a file like any other: listed unless its name is left out.
#[test]
fn a_hidden_file_is_listed() {
    let dir = made(&[".env.example", ".gitignore", "a"], &[".github"]);
    assert_eq!(
        names(&all(dir.path())),
        [".github/", ".env.example", ".gitignore", "a"]
    );
}

/// A link to a folder opens as a folder; a link to a file, and a link that leads nowhere, are files.
#[test]
fn a_link_is_listed_as_what_it_leads_to() {
    let dir = made(&["file"], &["folder"]);
    for (to, link) in [
        ("folder", "to_folder"),
        ("file", "to_file"),
        ("nothing", "to_nothing"),
    ] {
        saman::entry(|b| eitri::fs::symlink(b, to, dir.path().join(link)))
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        names(&all(dir.path())),
        ["folder/", "to_folder/", "file", "to_file", "to_nothing"]
    );
}

/// A watched folder that goes away is told, and its next listing says why in place.
#[test]
fn a_watched_folder_that_goes_away_is_told() {
    let dir = made(&[], &["d"]);
    let d = dir.path().join("d");
    let (tell, got) = told();
    let dirs = Dirs::telling(tell);
    watch(&dirs, 1, &d, true);
    saman::entry(|b| eitri::fs::remove_dir(b, &d))
        .unwrap()
        .unwrap();
    assert_eq!(next(&got, 10), d);
    let gone = win(&d, &Exclude::default(), 0, 10).unwrap_err();
    assert!(gone.message.contains("no such folder"), "{gone:?}");
    dirs.gone(1);
}

fn status(files: &[(&str, Mark)]) -> marks::Status {
    let marks: BTreeMap<_, _> = files.iter().map(|(p, k)| ((*p).to_owned(), *k)).collect();
    marks::Status {
        marks,
        ..Default::default()
    }
}

proptest::proptest! {
    /// No folder whose listing would show another mark is left untold: over any two statuses, when [`marks::mark`]
    /// gives an entry of the folder another mark, [`marks::shows_other`] says so.
    #[test]
    fn a_folder_that_shows_something_else_is_found(
        before in statuses(),
        after in statuses(),
    ) {
        let changed = marks::changed(&before, &after);
        for rel in ["", "a", "a/a", "b"] {
            let listed = |st: &marks::Status| {
                let mut entries: Vec<ListEntry> = ["a", "b", "c"]
                    .iter()
                    .flat_map(|n| [true, false].map(|folder| ListEntry {
                        name: (*n).to_owned(),
                        folder,
                        git: None,
                    }))
                    .collect();
                let repo = Path::new("/no-such-repository");
                mark(&mut entries, &repo.join(rel), repo, st);
                entries.into_iter().map(|e| e.git).collect::<Vec<_>>()
            };
            if listed(&before) != listed(&after) {
                proptest::prop_assert!(marks::shows_other(&before, &after, &changed, rel), "{rel:?}");
            }
        }
    }
}

/// Statuses over a few names, three folders deep.
fn statuses() -> impl proptest::strategy::Strategy<Value = marks::Status> {
    use proptest::strategy::Strategy;
    let mark = proptest::sample::select(vec![
        Mark::Modified,
        Mark::Added,
        Mark::Deleted,
        Mark::Ignored,
        Mark::Untracked,
    ]);
    proptest::collection::btree_map("[abc](/[abc]){0,2}", mark, 0..6).prop_map(|marks| {
        marks::Status {
            marks,
            ..Default::default()
        }
    })
}

fn marked(a: &ListAnswer) -> Vec<(String, Option<Mark>)> {
    a.entries.iter().map(|e| (e.name.clone(), e.git)).collect()
}

/// A file takes its own mark, a folder the strongest of what is in it, and what an ignored or untracked folder holds
/// takes the folder's mark; a path of no mark has none. The folder is read inside a repository's subfolder.
#[test]
fn git_marks_follow_the_repository_status() {
    let repo = made(
        &["src/a.rs", "src/b.rs", "src/deep/c.rs", "top.rs", "log.txt"],
        &["src/deep", "target", "new"],
    );
    let st = status(&[
        ("src/a.rs", Mark::Modified),
        ("src/deep/c.rs", Mark::Deleted),
        ("target", Mark::Ignored),
        ("new", Mark::Untracked),
        ("log.txt", Mark::Ignored),
    ]);
    let mut at_src = all(&repo.path().join("src"));
    mark(
        &mut at_src.entries,
        &repo.path().join("src"),
        repo.path(),
        &st,
    );
    assert_eq!(
        marked(&at_src),
        [
            ("deep".to_owned(), Some(Mark::Deleted)),
            ("a.rs".to_owned(), Some(Mark::Modified)),
            ("b.rs".to_owned(), None),
        ]
    );
    let mut at_top = all(repo.path());
    mark(&mut at_top.entries, repo.path(), repo.path(), &st);
    assert_eq!(
        marked(&at_top),
        [
            ("new".to_owned(), Some(Mark::Untracked)),
            ("src".to_owned(), Some(Mark::Deleted)),
            ("target".to_owned(), Some(Mark::Ignored)),
            ("log.txt".to_owned(), Some(Mark::Ignored)),
            ("top.rs".to_owned(), None),
        ]
    );
    // a folder outside the repository gets no mark
    let other = made(&["x"], &[]);
    let mut out = all(other.path());
    mark(&mut out.entries, other.path(), repo.path(), &st);
    assert!(out.entries.iter().all(|e| e.git.is_none()));
}

/// git's status text (`--porcelain=v2 -z`) is read as a mark per path: a changed file, an untracked or ignored folder
/// (the slash dropped), a conflict, and a rename by its new name only.
#[test]
fn the_status_of_git_is_read_as_marks() {
    let out = b"1 .M N... 100644 100644 100644 a b src/a.rs\0\
        2 R. N... 100644 100644 100644 a b R100 src/new name.rs\0src/old.rs\0\
        ? new/\0! target/\0\
        u UU N... 1 2 3 4 a b c x y.rs\0";
    let got = marks::parse(out);
    let want = status(&[
        ("src/a.rs", Mark::Modified),
        ("src/new name.rs", Mark::Renamed),
        ("new", Mark::Untracked),
        ("target", Mark::Ignored),
        ("x y.rs", Mark::Conflict),
    ]);
    assert_eq!(got.marks, want.marks);
    // Source Control's rows are the changed paths: the ignored folder is none
    let rows: Vec<&str> = got.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(rows, ["src/a.rs", "src/new name.rs", "new", "x y.rs"]);
    assert_eq!(got.total, 4);
}

/// git's words for the branch: its name and the commits ahead and behind, a branch with no commit yet, one that follows
/// none, and a commit that is checked out with no branch.
#[test]
fn the_status_of_git_says_the_branch() {
    let head = |out: &str| marks::parse(out.replace('\n', "\0").as_bytes()).head;
    let on = |name: &str, ahead, behind| Head {
        branch: Some(name.to_owned()),
        commit: None,
        ahead,
        behind,
    };
    let oid = "# branch.oid 3f2a91c0d4\n# branch.head ";
    let follows = "fix/a b\n# branch.upstream origin/fix\n# branch.ab +12 -3\n? new\n";
    assert_eq!(head(&format!("{oid}{follows}")), on("fix/a b", 12, 3));
    assert_eq!(head(&format!("{oid}main\n")), on("main", 0, 0));
    let first = "# branch.oid (initial)\n# branch.head main\n";
    assert_eq!(head(first), on("main", 0, 0));
    let commit = Head {
        commit: Some("3f2a91c".to_owned()),
        ..Head::default()
    };
    assert_eq!(head(&format!("{oid}(detached)\n")), commit);
}

/// The branch of a listed folder with the real git: a switch, a commit that is checked out and a branch again are each
/// told by the events of git's files; a linked worktree has a branch of its own, and a folder of no repository has none.
#[test]
fn a_listing_says_the_branch_and_follows_it() {
    let dir = made(&["w/a", "plain/x"], &[]);
    let root = saman::entry(|b| eitri::fs::canonicalize(b, dir.path()).unwrap()).unwrap();
    let (work, linked, plain) = (root.join("w"), root.join("linked"), root.join("plain"));
    let (tell, got) = told();
    let dirs = Dirs::telling(tell);
    saman::entry(|b| {
        let git = |at: &Path, args: &[&str]| {
            let out = crate::proc::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(at)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output(b)
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["add", "a"]);
        git(&work, &["commit", "-qm", "one"]);
        git(&work, &["worktree", "add", "-q", "-b", "side", "../linked"]);
        let head = |dir: &Path| {
            let ask = Listing {
                conn: 1,
                dir: dir.to_path_buf(),
                watch: Some(true),
                exclude: Exclude::default(),
                offset: 0,
                limit: 10,
                marks: true,
            };
            listing(b, &dirs, ask).unwrap().head
        };
        // the next listings of DIR, each after the hub told it, until it says WANT
        let becomes = |dir: &Path, want: Option<&str>| {
            while head(dir).is_none_or(|h| h.branch.as_deref() != want) {
                let told = saman::recv_timeout(b, &got, Duration::from_secs(10));
                assert!(told.is_ok(), "{} never said {want:?}", dir.display());
            }
        };
        becomes(&work, Some("main"));
        becomes(&linked, Some("side"));
        git(&work, &["switch", "-q", "-c", "next"]);
        becomes(&work, Some("next"));
        git(&work, &["checkout", "-q", "--detach"]);
        becomes(&work, None);
        let commit = head(&work).and_then(|h| h.commit);
        assert_eq!(commit.map(|c| c.len()), Some(7));
        git(&linked, &["switch", "-q", "main"]);
        becomes(&linked, Some("main"));
        assert_eq!(head(&plain), None, "no repository holds it");
    })
    .unwrap();
    dirs.gone(1);
}

/// A folder and a file whose names are not UTF-8 are listed with their bytes, the folder is listed again under that
/// name, and git's mark of such a path reaches its entry.
#[test]
fn a_name_that_is_not_utf8_keeps_its_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let odd = |bytes: &'static [u8]| std::ffi::OsStr::from_bytes(bytes);
    let dir = made(&[], &[]);
    let folder = dir.path().join(odd(b"d\xe9"));
    saman::entry(|b| {
        eitri::fs::create_dir(b, &folder).unwrap();
        eitri::fs::write(b, folder.join(odd(b"f\xff")), "x").unwrap();
    })
    .unwrap();
    let mut top = all(dir.path());
    assert_eq!(names(&top), ["d\u{0}E9/"]);
    let within = dir
        .path()
        .join(runstav::path_text::decode(&top.entries[0].name));
    assert_eq!(within, folder);
    assert_eq!(names(&all(&within)), ["f\u{0}FF"]);
    let st = marks::parse(b"? d\xe9/\0");
    mark(&mut top.entries, dir.path(), dir.path(), &st);
    assert_eq!(
        marked(&top),
        [("d\u{0}E9".to_owned(), Some(Mark::Untracked))]
    );
}

fn told() -> (Tell, Receiver<PathBuf>) {
    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    let tell: Tell = Arc::new(move |d: &Path| {
        annall::done(saman::lock(&tx).send(d.to_path_buf()), "tx send");
    });
    (tell, rx)
}

/// The next folder a watch told; the test fails when none comes in SECS (which only bounds a failure).
fn next(rx: &Receiver<PathBuf>, secs: u64) -> PathBuf {
    match saman::entry(|b| saman::recv_timeout(b, rx, Duration::from_secs(secs))).unwrap() {
        Ok(d) => d,
        Err(e) => panic!("no folder was told in {secs} s: {e}"),
    }
}

/// CONN watches DIR (ON) or no longer does, on a token of the test's own.
fn watch(dirs: &Dirs, conn: u64, dir: &Path, on: bool) {
    saman::entry(|b| dirs.set(b, conn, dir.to_path_buf(), on, None))
        .unwrap()
        .unwrap();
}

/// [`marks::mark`] on a token of the test's own.
fn mark(entries: &mut [ListEntry], dir: &Path, repo: &Path, st: &marks::Status) {
    saman::entry(|b| marks::mark(b, entries, dir, repo, st)).unwrap();
}

fn put(path: &Path) {
    saman::entry(|b| eitri::fs::write(b, path, "x"))
        .unwrap()
        .unwrap();
}

fn remove(path: &Path) {
    saman::entry(|b| eitri::fs::remove_file(b, path))
        .unwrap()
        .unwrap();
}

/// Classic `a_watch_relists_open_folders_only`: a name made in a watched folder is told once the burst settles; a
/// change in a folder nobody watches is told never. The change in the shut folder comes first, so were it told, it would
/// be the first thing heard.
#[test]
fn a_watch_tells_the_folders_it_watches_and_no_other() {
    let dir = made(&[], &["open", "shut"]);
    let (open, shut) = (dir.path().join("open"), dir.path().join("shut"));
    let (tell, got) = told();
    let dirs = Dirs::telling(tell);
    watch(&dirs, 1, &open, true);
    put(&shut.join("hidden"));
    put(&open.join("new"));
    assert_eq!(next(&got, 10), open);
    remove(&open.join("new"));
    assert_eq!(next(&got, 5), open, "a removal is told too");
    dirs.gone(1);
}

/// A watch that is turned off tells no more; the other folder of the connection still does.
#[test]
fn a_folder_taken_off_the_watch_is_not_told() {
    let dir = made(&[], &["a", "b"]);
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    let (tell, got) = told();
    let dirs = Dirs::telling(tell);
    watch(&dirs, 1, &a, true);
    watch(&dirs, 1, &b, true);
    watch(&dirs, 1, &a, false);
    put(&a.join("x"));
    put(&b.join("y"));
    assert_eq!(next(&got, 10), b);
    dirs.gone(1);
}

/// The lifecycle of a connection's watch, over every sequence of up to three steps (a folder watched or taken off, the
/// connection gone): what is watched is what the steps say, the connection has a watch exactly while it watches a
/// folder, and after `gone` it has none.
#[test]
fn the_watch_of_a_connection_follows_its_steps_and_ends_with_them() {
    #[derive(Clone, Copy, Debug)]
    enum Step {
        On(usize),
        Off(usize),
        Gone,
    }
    let dir = made(&[], &["a", "b"]);
    let folders = [dir.path().join("a"), dir.path().join("b")];
    let steps = [
        Step::On(0),
        Step::On(1),
        Step::Off(0),
        Step::Off(1),
        Step::Gone,
    ];
    let (tell, _got) = told();
    let mut sequences: Vec<Vec<Step>> = vec![vec![]];
    let mut level: Vec<Vec<Step>> = vec![vec![]];
    for _ in 0..3 {
        level = level
            .iter()
            .flat_map(|s| {
                steps.iter().map(move |x| {
                    let mut n = s.clone();
                    n.push(*x);
                    n
                })
            })
            .collect();
        sequences.extend(level.clone());
    }
    for seq in sequences {
        let dirs = Dirs::telling(tell.clone());
        let mut model: HashSet<PathBuf> = HashSet::new();
        for step in &seq {
            match *step {
                Step::On(i) => {
                    watch(&dirs, 7, &folders[i], true);
                    model.insert(folders[i].clone());
                }
                Step::Off(i) => {
                    watch(&dirs, 7, &folders[i], false);
                    model.remove(&folders[i]);
                }
                Step::Gone => {
                    dirs.gone(7);
                    model.clear();
                }
            }
            let mut have = dirs.watched(7);
            have.sort();
            let mut want: Vec<PathBuf> = model.iter().cloned().collect();
            want.sort();
            assert_eq!(have, want, "after {step:?} in {seq:?}");
            assert_eq!(dirs.conns(), usize::from(!model.is_empty()), "{seq:?}");
        }
        dirs.gone(7);
        assert_eq!(dirs.conns(), 0, "{seq:?}");
    }
}

#[test]
fn a_folder_made_again_is_watched_again() {
    let dir = made(&[], &["d"]);
    let d = dir.path().join("d");
    let (tell, got) = told();
    let dirs = Dirs::telling(tell);
    watch(&dirs, 1, &d, true);
    saman::entry(|b| {
        eitri::fs::remove_dir(b, &d)?;
        eitri::fs::create_dir_all(b, &d)
    })
    .unwrap()
    .unwrap();
    assert_eq!(next(&got, 10), d, "the folder's end is told");
    // the listing after it asks for the watch again
    watch(&dirs, 1, &d, true);
    put(&d.join("new"));
    assert_eq!(
        next(&got, 5),
        d,
        "a change in the folder made again is told"
    );
    dirs.gone(1);
}

/// A listing answers at once: with a status read that never ends it gives the names with no mark, and the read's end
/// tells the folder, whose next listing has the marks. The end of the watch reads no folder and ends the repository's
/// entry (a project is left).
#[test]
fn a_listing_does_not_wait_for_git() {
    let dir = made(&["a.rs", ".git/HEAD"], &[]);
    let root = saman::entry(|b| eitri::fs::canonicalize(b, dir.path()).unwrap()).unwrap();
    let (tell, got) = told();
    type Tasks = Vec<(PathBuf, u64, Receiver<crate::repo_watch::Heard>)>;
    let tasks: Arc<std::sync::Mutex<Tasks>> = Arc::default();
    let made_tasks = tasks.clone();
    let repos = repos::Repos::with_start(
        tell.clone(),
        Box::new(
            move |_: std::sync::Weak<repos::Repos>, top: &Path, id: u64| {
                let (tx, rx) = channel();
                saman::lock(&made_tasks).push((top.to_path_buf(), id, rx));
                Ok(tx)
            },
        ),
    );
    let dirs = Dirs::over(tell, repos.clone());
    let ask = |watch| Listing {
        conn: 1,
        dir: root.clone(),
        watch,
        exclude: Exclude::default(),
        offset: 0,
        limit: 10,
        marks: true,
    };
    saman::entry(|b| {
        let first = listing(b, &dirs, ask(Some(true))).unwrap();
        assert_eq!(marked(&first), [("a.rs".to_owned(), None)]);
        let (top, id) = {
            let tasks = saman::lock(&tasks);
            assert_eq!(tasks.len(), 1);
            (tasks[0].0.clone(), tasks[0].1)
        };
        assert_eq!(top, root);
        repos.end(&top, id, Ok(status(&[("a.rs", Mark::Modified)])));
        let told = saman::recv_timeout(b, &got, Duration::from_secs(10));
        assert_eq!(told, Ok(root.clone()));
        let second = listing(b, &dirs, ask(Some(true))).unwrap();
        assert_eq!(marked(&second), [("a.rs".to_owned(), Some(Mark::Modified))]);
        let off = listing(b, &dirs, ask(Some(false))).unwrap();
        assert_eq!((off.total, off.entries.len()), (0, 0), "nothing is read");
        assert!(repos.held().is_empty(), "no entry with no watched folder");
    })
    .unwrap();
    dirs.gone(1);
}

/// A folder that was removed and made again under the same name asks for a read when it is watched again: what it
/// holds now came with no event of its own.
#[test]
fn a_folder_made_again_asks_for_the_marks_again() {
    let dir = made(&[".git/HEAD"], &["d"]);
    let d = saman::entry(|b| eitri::fs::canonicalize(b, dir.path().join("d")).unwrap()).unwrap();
    let (tell, got) = told();
    type Tasks = Vec<Receiver<crate::repo_watch::Heard>>;
    let tasks: Arc<std::sync::Mutex<Tasks>> = Arc::default();
    let made_tasks = tasks.clone();
    let repos = repos::Repos::with_start(
        tell.clone(),
        Box::new(move |_: std::sync::Weak<repos::Repos>, _: &Path, _: u64| {
            let (tx, rx) = channel();
            saman::lock(&made_tasks).push(rx);
            Ok(tx)
        }),
    );
    let dirs = Dirs::over(tell, repos);
    let watch = || {
        saman::entry(|b| {
            let at = repos::innermost(b, &d);
            dirs.set(b, 1, d.clone(), true, at.as_ref())
        })
        .unwrap()
        .unwrap();
    };
    watch();
    saman::entry(|b| {
        eitri::fs::remove_dir(b, &d)?;
        eitri::fs::create_dir_all(b, &d)
    })
    .unwrap()
    .unwrap();
    assert_eq!(next(&got, 10), d, "the folder's end is told");
    assert!(saman::lock(&tasks)[0].try_iter().count() > 0);
    watch();
    let heard: Vec<_> = saman::lock(&tasks)[0].try_iter().collect();
    assert!(
        heard.contains(&crate::repo_watch::Heard::Written),
        "{heard:?}"
    );
    dirs.gone(1);
}

/// A folder whose `.git` git is still making has its marks once git is ready, with no further listing.
#[test]
fn a_folder_has_marks_once_git_has_made_its_repository() {
    let dir = made(&["a"], &[".git"]);
    let root = saman::entry(|b| eitri::fs::canonicalize(b, dir.path()).unwrap()).unwrap();
    let (tell, got) = told();
    let repos = repos::Repos::new(tell);
    saman::entry(|b| {
        repos.hold(1, &root, repos::innermost(b, &root).as_ref());
        let out = crate::proc::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output(b)
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    })
    .unwrap();
    assert_eq!(next(&got, 10), root);
    let status = repos.status(&root).expect("a status");
    assert_eq!(status.marks.get("a"), Some(&Mark::Untracked));
}
