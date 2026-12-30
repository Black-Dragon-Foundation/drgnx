//! test-pattern: property (folders of nested repositories on disk; the tasks are stepped by the test, with no thread,
//! no watch and no git).

use super::*;
use crate::repo_watch::Settle;
use proptest::prelude::*;
use std::sync::mpsc::Receiver;

const FOLDERS: [&str; 5] = ["outer", "outer/a", "outer/inner", "outer/inner/b", "plain"];
/// The repositories' tops among them.
const TOPS: [&str; 2] = ["outer", "outer/inner"];

#[derive(Clone, Debug)]
enum Op {
    List(u64, usize),
    Unlist(u64, usize),
    Gone(u64),
    /// A file of the folder changes.
    File(usize),
    /// A commit or the like changes the repository.
    Git(usize),
    Start(usize),
    End(usize, bool),
}

fn op() -> impl Strategy<Value = Op> {
    let conn = 0..2u64;
    let folder = 0..FOLDERS.len();
    let top = 0..TOPS.len();
    prop_oneof![
        3 => (conn.clone(), folder.clone()).prop_map(|(c, f)| Op::List(c, f)),
        1 => (conn.clone(), folder.clone()).prop_map(|(c, f)| Op::Unlist(c, f)),
        1 => conn.prop_map(Op::Gone),
        2 => folder.prop_map(Op::File),
        2 => top.clone().prop_map(Op::Git),
        3 => top.clone().prop_map(Op::Start),
        3 => (top, any::<bool>()).prop_map(|(t, ok)| Op::End(t, ok)),
    ]
}

/// One task as the test steps it.
struct Task {
    top: PathBuf,
    id: u64,
    rx: Receiver<Heard>,
    settle: Settle,
    /// The status git found when the read that runs now started.
    running: Option<Status>,
    stopped: bool,
    /// Whether something that asks for a read came since the last one started.
    owed: bool,
}

impl Task {
    fn drain(&mut self) {
        while let Ok(heard) = self.rx.try_recv() {
            if heard == Heard::Stop {
                self.stopped = true;
            } else {
                self.settle.hear(heard, crate::clock::real_now());
            }
        }
    }

    fn due(&self) -> bool {
        self.settle.due(crate::clock::real_now()).is_some()
    }
}

#[derive(Default)]
struct World {
    tasks: Vec<Task>,
    /// Each (connection, folder) held, with its repository's top.
    held: BTreeMap<(u64, PathBuf), PathBuf>,
    /// What `git status` of each top would say now.
    truth: BTreeMap<PathBuf, Status>,
    changes: usize,
    /// The tops whose last read failed.
    failed: BTreeSet<PathBuf>,
}

type Made = Arc<Mutex<Vec<(PathBuf, u64, Receiver<Heard>)>>>;

impl World {
    fn adopt(&mut self, made: &Made) {
        for (top, id, rx) in saman::lock(made).drain(..) {
            self.failed.remove(&top);
            self.tasks.push(Task {
                top,
                id,
                rx,
                settle: Settle::default(),
                running: None,
                stopped: false,
                owed: false,
            });
        }
        for task in &mut self.tasks {
            task.drain();
        }
    }

    fn live(&mut self, top: &Path) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| !t.stopped && t.top == top)
    }

    fn change(&mut self, top: &Path) {
        self.changes += 1;
        let name = format!("{}/{}", top.display(), self.changes);
        self.truth
            .entry(top.to_path_buf())
            .or_default()
            .marks
            .insert(name, Mark::Modified);
    }

    fn owe(&mut self, top: &Path) {
        if let Some(task) = self.live(top) {
            task.owed = true;
        }
    }

    fn start(&mut self, repos: &Repos, top: &Path) -> bool {
        let truth = self.truth.get(top).cloned().unwrap_or_default();
        let Some(task) = self.live(top) else {
            return false;
        };
        if task.running.is_some() || !task.due() {
            return false;
        }
        task.settle.start();
        task.owed = false;
        assert!(repos.begin(&task.top, task.id), "a live task has its entry");
        task.running = Some(truth);
        self.failed.remove(top);
        true
    }

    fn end(&mut self, repos: &Repos, top: &Path, ok: bool) {
        let Some(task) = self.live(top) else { return };
        let Some(found) = task.running.take() else {
            return;
        };
        let read = if ok {
            Ok(found)
        } else {
            Err(villa::Error::io("git failed"))
        };
        repos.end(&task.top, task.id, read);
        if !ok {
            self.failed.insert(top.to_path_buf());
        }
    }
}

fn repositories() -> (tempfile::TempDir, Vec<PathBuf>) {
    let dir = tempfile::tempdir().unwrap();
    let folders = saman::entry(|b| {
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        for folder in FOLDERS {
            eitri::fs::create_dir_all(b, root.join(folder)).unwrap();
        }
        for top in TOPS {
            eitri::fs::create_dir_all(b, root.join(top).join(".git")).unwrap();
            eitri::fs::write(b, root.join(top).join(".git/HEAD"), "x").unwrap();
        }
        FOLDERS.iter().map(|f| root.join(f)).collect()
    })
    .unwrap();
    (dir, folders)
}

fn repos(made: &Made) -> Arc<Repos> {
    repos_telling(made, Arc::new(|_: &Path| {}))
}

fn repos_telling(made: &Made, tell: Tell) -> Arc<Repos> {
    let made = made.clone();
    Repos::with_start(
        tell,
        Box::new(move |_: Weak<Repos>, top: &Path, id: u64| {
            let (tx, rx) = channel();
            saman::lock(&made).push((top.to_path_buf(), id, rx));
            Ok(tx)
        }),
    )
}

/// A folder's repository is the innermost one, and a folder of none has none.
#[test]
fn a_folder_belongs_to_its_innermost_repository() {
    let (_dir, folders) = repositories();
    let tops: Vec<Option<PathBuf>> = saman::entry(|b| {
        folders
            .iter()
            .map(|f| innermost(b, f).map(|at| at.top))
            .collect()
    })
    .unwrap();
    let (outer, inner) = (folders[0].clone(), folders[2].clone());
    assert_eq!(
        tops,
        [
            Some(outer.clone()),
            Some(outer),
            Some(inner.clone()),
            Some(inner),
            None,
        ]
    );
}

/// A write in a folder that git ignores asks for no read; one beside it does.
#[test]
fn a_write_in_an_ignored_folder_starts_nothing() {
    let (_dir, folders) = repositories();
    let outer = folders[0].clone();
    let made = Made::default();
    let repos = repos(&made);
    let at = |dir: &Path| At {
        top: outer.clone(),
        dir: dir.to_path_buf(),
    };
    repos.hold(1, &outer, Some(&at(&outer)));
    let (top, id, rx) = saman::lock(&made).remove(0);
    assert_eq!(rx.try_recv(), Ok(Heard::Asked));
    let ignored = Status {
        marks: BTreeMap::from([("a".to_owned(), Mark::Ignored)]),
        ..Status::default()
    };
    repos.end(&top, id, Ok(ignored));
    repos.hold(1, &folders[1], Some(&at(&folders[1])));
    assert_eq!(rx.try_recv(), Ok(Heard::Listed), "a listing is no change");
    repos.wrote(1, &folders[1]);
    assert!(rx.try_recv().is_err(), "nothing for the ignored folder");
    repos.wrote(1, &outer);
    assert_eq!(rx.try_recv(), Ok(Heard::Written));
}

proptest! {
    /// Over listing, unlisting, a connection's end, file and git changes and reads that start, end and fail, with a
    /// repository inside another: each held folder is in the entry of its innermost repository and no entry is without
    /// one; a repository has at most one task; what came since a read started gives exactly one more read, and nothing
    /// gives none; after quiet each status is what git says.
    #[test]
    fn the_statuses_follow_any_order_of_events(ops in proptest::collection::vec(op(), 0..60)) {
        let (_dir, folders) = repositories();
        let at: Vec<Option<At>> = saman::entry(|b| {
            folders.iter().map(|f| innermost(b, f)).collect()
        })
        .unwrap();
        let tops: Vec<PathBuf> = [0, 2].iter().map(|&i| folders[i].clone()).collect();
        let made = Made::default();
        let repos = repos(&made);
        let mut world = World::default();
        for op in ops {
            match op {
                Op::List(conn, f) => {
                    let key = (conn, folders[f].clone());
                    repos.hold(conn, &folders[f], at[f].as_ref());
                    if let Some(at) = &at[f] {
                        let new = world.held.insert(key, at.top.clone()).is_none();
                        world.adopt(&made);
                        // a listing after a failed read asks for one
                        if new || world.failed.contains(&at.top) {
                            world.owe(&at.top);
                        }
                    }
                }
                Op::Unlist(conn, f) => {
                    repos.hold(conn, &folders[f], None);
                    world.held.remove(&(conn, folders[f].clone()));
                }
                Op::Gone(conn) => {
                    repos.gone(conn);
                    world.held.retain(|(c, _), _| *c != conn);
                }
                Op::File(f) => {
                    if let Some(at) = &at[f] {
                        world.change(&at.top);
                    }
                    for conn in 0..2 {
                        repos.wrote(conn, &folders[f]);
                        if let Some(top) = world.held.get(&(conn, folders[f].clone())).cloned() {
                            world.owe(&top);
                        }
                    }
                }
                Op::Git(t) => {
                    world.change(&tops[t]);
                    if let Some(task) = world.live(&tops[t]) {
                        task.settle.hear(Heard::Changed, crate::clock::real_now());
                        task.owed = true;
                    }
                }
                Op::Start(t) => {
                    world.start(&repos, &tops[t]);
                }
                Op::End(t, ok) => world.end(&repos, &tops[t], ok),
            }
            world.adopt(&made);

            let mut want: BTreeMap<PathBuf, BTreeSet<(u64, PathBuf)>> = BTreeMap::new();
            for (key, top) in &world.held {
                want.entry(top.clone()).or_default().insert(key.clone());
            }
            prop_assert_eq!(&repos.held(), &want);
            let mut live: Vec<&PathBuf> =
                world.tasks.iter().filter(|t| !t.stopped).map(|t| &t.top).collect();
            live.sort();
            prop_assert_eq!(live, want.keys().collect::<Vec<_>>());
            for top in &tops {
                // a status holds only what git said of its own repository
                if let Some(status) = repos.status(top) {
                    let own = format!("{}/", top.display());
                    let direct = status
                        .marks
                        .keys()
                        .all(|k| k.strip_prefix(&own).is_some_and(|n| !n.contains('/')));
                    prop_assert!(direct);
                }
            }
        }
        // quiet: the reads that run end, and each repository hears of its last change from git
        let held: BTreeSet<PathBuf> = world.held.values().cloned().collect();
        for top in &held {
            world.end(&repos, top, true);
            let owed = world.live(top).is_some_and(|t| t.owed);
            let first = world.start(&repos, top);
            prop_assert_eq!(first, owed, "a read exactly when something came since the last");
            world.end(&repos, top, true);
            prop_assert!(!world.start(&repos, top), "one read for all that came");
            if let Some(task) = world.live(top) {
                task.settle.hear(Heard::Changed, crate::clock::real_now());
            }
            prop_assert!(world.start(&repos, top));
            world.end(&repos, top, true);
            let truth = world.truth.get(top).cloned().unwrap_or_default();
            prop_assert_eq!(repos.status(top).map(|s| (*s).clone()), Some(truth));
        }
    }
}

/// A read that changes marks tells the folders whose listing shows another mark, and no other; a new branch tells all.
#[test]
fn a_read_tells_only_the_folders_that_show_something_else() {
    let (_dir, folders) = repositories();
    let (outer, a) = (folders[0].clone(), folders[1].clone());
    let told: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let heard = told.clone();
    let made = Made::default();
    let repos = repos_telling(
        &made,
        Arc::new(move |d: &Path| saman::lock(&heard).push(d.to_path_buf())),
    );
    let at = |dir: &Path| At {
        top: outer.clone(),
        dir: dir.to_path_buf(),
    };
    repos.hold(1, &outer, Some(&at(&outer)));
    repos.hold(1, &a, Some(&at(&a)));
    repos.hold(1, &a.join("b"), Some(&at(&a.join("b"))));
    let (top, id, _rx) = saman::lock(&made).remove(0);
    let read = |marks: &[(&str, Mark)], branch: &str| {
        let mut status = Status {
            marks: marks.iter().map(|(p, m)| ((*p).to_owned(), *m)).collect(),
            ..Status::default()
        };
        status.head.branch = Some(branch.to_owned());
        repos.end(&top, id, Ok(status));
        let mut now = std::mem::take(&mut *saman::lock(&told));
        now.sort();
        now
    };
    let all = vec![outer.clone(), a.clone(), a.join("b")];
    assert_eq!(read(&[], "main"), all);
    let log = ("a/x.log", Mark::Ignored);
    assert_eq!(read(&[log], "main"), std::slice::from_ref(&a));
    let deep = ("a/b/c", Mark::Modified);
    assert_eq!(read(&[log, deep], "main"), all);
    let more = ("a/b/d", Mark::Modified);
    assert_eq!(read(&[log, deep, more], "main"), [a.join("b")]);
    assert_eq!(read(&[log, deep, more], "main"), Vec::<PathBuf>::new());
    assert_eq!(read(&[log, deep, more], "next"), all);
}

/// A listing of a folder whose repository's last read failed asks for a read.
#[test]
fn a_listing_after_a_failed_read_asks_again() {
    let (_dir, folders) = repositories();
    let outer = folders[0].clone();
    let made = Made::default();
    let repos = repos(&made);
    let at = At {
        top: outer.clone(),
        dir: outer.clone(),
    };
    repos.hold(1, &outer, Some(&at));
    let (top, id, rx) = saman::lock(&made).remove(0);
    assert_eq!(rx.try_recv(), Ok(Heard::Asked));
    repos.end(&top, id, Err(villa::Error::io("git failed")));
    repos.hold(1, &outer, Some(&at));
    assert_eq!(rx.try_recv(), Ok(Heard::Asked));
}

/// A folder that becomes a repository takes over the held folders below it: they are told, to be listed again.
#[test]
fn a_folder_that_becomes_a_repository_tells_the_folders_below_it() {
    let (_dir, folders) = repositories();
    let (outer, a) = (folders[0].clone(), folders[1].clone());
    let deep = a.join("deep");
    let told: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let heard = told.clone();
    let made = Made::default();
    let repos = repos_telling(
        &made,
        Arc::new(move |d: &Path| saman::lock(&heard).push(d.to_path_buf())),
    );
    saman::entry(|b| {
        eitri::fs::create_dir(b, &deep).unwrap();
        for (conn, dir) in [(1, &outer), (2, &deep), (1, &a)] {
            repos.hold(conn, dir, innermost(b, dir).as_ref());
        }
        eitri::fs::create_dir(b, a.join(".git")).unwrap();
        eitri::fs::write(b, a.join(".git/HEAD"), "x").unwrap();
        repos.hold(1, &a, innermost(b, &a).as_ref());
    })
    .unwrap();
    assert_eq!(*saman::lock(&told), [deep]);
}

/// A folder whose `.git` went gives its folders back: the next read ends the entry and tells them, and listed again
/// they belong to the outer repository.
#[test]
fn a_folder_that_stops_being_a_repository_tells_its_folders() {
    let (_dir, folders) = repositories();
    let (outer, inner) = (folders[0].clone(), folders[2].clone());
    let told: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let heard = told.clone();
    let made = Made::default();
    let repos = repos_telling(
        &made,
        Arc::new(move |d: &Path| saman::lock(&heard).push(d.to_path_buf())),
    );
    saman::entry(|b| {
        repos.hold(1, &outer, innermost(b, &outer).as_ref());
        repos.hold(1, &inner, innermost(b, &inner).as_ref());
        let (top, id, _rx) = saman::lock(&made).pop().expect("the inner task");
        eitri::fs::remove_dir_all(b, inner.join(".git")).unwrap();
        assert!(!repos.read(b, &top, id), "the task ends");
        assert_eq!(*saman::lock(&told), std::slice::from_ref(&inner));
        repos.hold(1, &inner, innermost(b, &inner).as_ref());
    })
    .unwrap();
    let held = BTreeSet::from([(1, outer.clone()), (1, inner)]);
    assert_eq!(repos.held(), BTreeMap::from([(outer, held)]));
}
