//! test-pattern: sandbox (D): one row for each rule of the results on the disk, in a temp folder with the real register and
//! the real locks. A file system that stacks is only said here: what a mount shows is computed from its folders
//! ([`Case::sees`]). The rows with real mounts are `tests/linux/fs_matrix.rs`.

use std::collections::BTreeSet;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use forseti::disk::plan as fplan;
use forseti::results::{Gone, Name, Part, Refused, State};
use forseti::share::ShareFacts;
use forseti::{JobTrust, OutputDecl, Point, PruneDecl, Reuse, Role, TrimDecl};

use super::*;
use crate::sync::register::tests::item;
use crate::sync::share::Probed;

mod depth;
mod totals;

pub(super) type Tree = [(&'static str, &'static str)];

const TREE: &Tree = &[("src/a.rs", "1"), ("src/sub/b.rs", "1")];
const NEXT: &Tree = &[("src/a.rs", "2"), ("src/sub/b.rs", "1")];

/// A file system that stacks DEEP folders.
pub(super) fn stacking(deep: u32) -> Probed {
    Probed {
        facts: ShareFacts {
            reflink: false,
            overlay: true,
            stack_max: deep,
        },
        stack: Some(deep),
    }
}

/// A file system that neither stacks nor clones.
fn plain() -> Probed {
    Probed {
        facts: ShareFacts::default(),
        stack: Some(0),
    }
}

fn limits(copy_cap: u64, stack_max: u32) -> Limits {
    Limits {
        copy_cap,
        stack_max,
    }
}

/// A runner folder and its results.
pub(super) struct Case<'a> {
    pub b: &'a saman::Blocking,
    root: tempfile::TempDir,
    pub store: Store,
    prune: Option<PruneDecl>,
}

impl<'a> Case<'a> {
    pub fn new(b: &'a saman::Blocking, probed: Probed) -> Case<'a> {
        Case::with_depth(b, probed, forseti::share::STACK_MAX)
    }

    /// STACK_MAX: the setting of the machine.
    fn with_depth(b: &'a saman::Blocking, probed: Probed, stack_max: u32) -> Case<'a> {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path(), probed, limits(1 << 20, stack_max));
        Case {
            b,
            root,
            store,
            prune: None,
        }
    }

    /// A checkout of TREE, as new as now, and its list.
    fn source(&self, tree: &Tree) -> (tempfile::TempDir, Vec<(String, String)>) {
        let d = tempfile::tempdir().unwrap();
        let mut list = vec![];
        for (p, c) in tree {
            put(self.b, &d.path().join(p), c);
            list.push(((*p).to_string(), format!("blob-{c}")));
        }
        (d, list)
    }

    fn ask(
        &self,
        (job, role, key): (&str, Role, &str),
        src: &Path,
        tree: &Tree,
        want: &Want,
    ) -> Result<Start, StartError> {
        let list: Vec<(String, String)> = tree
            .iter()
            .map(|(p, c)| ((*p).to_string(), format!("blob-{c}")))
            .collect();
        let decl = OutputDecl {
            name: "target".into(),
            path: "target".into(),
            point: Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: Reuse::Always,
            trim: TrimDecl {
                prune: self.prune.clone(),
            },
        };
        let slot = PoolSlot {
            project: "p".into(),
            trust: JobTrust::Private,
            role,
            toolchain: "tc1".into(),
            output: "target".into(),
            lock: None,
        };
        self.store.start(
            self.b,
            &Ask {
                job,
                attempt: 1,
                slot: &slot,
                decl: &decl,
                share: "objects",
                key,
                src,
                tree: &list,
                want,
            },
        )
    }

    /// The start of JOB on a new checkout of TREE. The key of a tree is its text.
    pub fn start(&self, job: &str, tree: &Tree, want: &Want) -> Result<Start, StartError> {
        let (src, _) = self.source(tree);
        self.ask(
            (job, Role::Author, &format!("{tree:?}")),
            src.path(),
            tree,
            want,
        )
    }

    pub fn over(&self, job: &str, build: &str, tree: &Tree) -> Result<Start, StartError> {
        self.start(job, tree, &Want::Over(name(build)))
    }

    /// The job of S writes the file REL.
    pub fn write(&self, s: &Start, rel: &str, body: &str) {
        put(self.b, &s.files().join(rel), body);
    }

    pub fn end(&self, s: Start, ending: Ending, tree: &Tree) -> bool {
        let (_src, list) = self.source(tree);
        self.store.end(self.b, s, ending, &list).unwrap()
    }

    /// JOB builds TREE and passes, with FILES made.
    fn built(&self, job: &str, tree: &Tree, files: &[(&str, &str)]) {
        let s = self.start(job, tree, &Want::Build).unwrap();
        for (rel, body) in files {
            self.write(&s, rel, body);
        }
        assert!(self.end(s, Ending::Passed, tree));
    }

    /// The file REL as the job of S sees it: from its own part, then from the parts under it.
    pub fn sees(&self, s: &Start, rel: &str) -> Option<String> {
        let mut all = vec![s.files()];
        all.extend(s.mount().into_iter().flat_map(|m| m.lowers));
        all.iter()
            .find_map(|d| eitri::fs::read_to_string(self.b, d.join(rel)).ok())
    }

    /// The syncs, then each flat folder that is owed at MOST parts, and what nothing needs goes.
    pub fn housekeeping(&self, most: usize) {
        self.synced();
        let mut tried = BTreeSet::new();
        while let Some(t) = self.join(most, &tried) {
            tried.insert(t.name);
        }
        self.sweep();
    }

    fn synced(&self) {
        while sync(self.b, self.root.path()).unwrap().is_some() {}
    }

    /// One call of [`flatten`].
    fn join(&self, most: usize, skip: &BTreeSet<Name>) -> Option<Tried> {
        flatten(self.b, self.root.path(), most, skip).unwrap()
    }

    fn sweep(&self) -> Swept {
        sweep(self.b, &mut self.reg())
    }

    fn reg(&self) -> Register {
        Register::open(self.b, self.root.path()).unwrap()
    }

    fn state(&self, job: &str) -> Option<State> {
        self.reg()
            .results()
            .get(&name(job))
            .map(|r| r.state.clone())
    }

    fn gone(&self, job: &str) -> Option<Gone> {
        match self.state(job) {
            Some(State::Gone { why }) => Some(why),
            _ => None,
        }
    }

    fn parts(&self, job: &str) -> Vec<Part> {
        match self.state(job) {
            Some(State::Ready { parts, .. }) => parts,
            s => panic!("{job}: {s:?}"),
        }
    }

    fn need(&self, jobs: &[&str]) {
        let names: BTreeSet<Name> = jobs.iter().map(|j| name(j)).collect();
        self.store.needed(self.b, names).unwrap();
    }

    /// The folders under `parts/`.
    fn folders(&self) -> Vec<String> {
        let mut all: Vec<String> = eitri::fs::read_dir(self.b, self.root.path().join(PARTS))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    fn dir(&self, p: &Part) -> PathBuf {
        dir_of(self.root.path(), p)
    }
}

fn name(job: &str) -> Name {
    Name::new(job, "target")
}

fn put(b: &saman::Blocking, at: &Path, body: &str) {
    eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
    eitri::replace_file(b, at, body.as_bytes()).unwrap();
}

fn evict(id: &str) -> fplan::Evict {
    fplan::Evict {
        id: id.into(),
        step: 2,
        why: fplan::Why::Quota,
        score: None,
        rule: "disk.quota".into(),
    }
}

fn time_of(b: &saman::Blocking, p: &Path) -> (i64, i64) {
    let m = eitri::fs::metadata(b, p).unwrap();
    (m.mtime(), m.mtime_nsec())
}

#[test]
fn a_build_runs_over_the_parts_of_the_closest_result_and_adds_its_own() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built("one", TREE, &[("lib", "1")]);
        let s = c.start("two", NEXT, &Want::Build).unwrap();
        let m = s.mount().expect("a mount over the first build");
        assert_eq!(
            m.lowers,
            [c.dir(&Part("one.1.target".into())).join("files")]
        );
        assert_eq!(m.upper, Some(s.files()));
        assert_eq!(s.lock_paths().len(), 2, "its own part and the one under it");
        c.write(&s, "bin", "2");
        assert!(c.end(s, Ending::Passed, NEXT));
        let parts: Vec<String> = c.parts("two").into_iter().map(|p| p.0).collect();
        assert_eq!(parts, ["two.1.target", "one.1.target"]);
    })
    .unwrap();
}

// The most parts that one mount takes, with ids as long as the longest that a runner had (a build that ran again two times):
// each path is an option value of its own, and with the runner's folder in front it stays under the kernel's 255 bytes. The
// whole text fits in one page, which is what an older mount call takes.
#[test]
fn a_mount_of_the_most_parts_has_room_for_the_longest_paths() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let long = |n: usize| format!("x1a2ad3f6e9331e{n}bb");
        for n in 0..8 {
            // each tree is one file away from the last one, and further from every other
            let tree: Vec<(&str, &str)> = names
                .iter()
                .enumerate()
                .map(|(i, f)| (*f, if i < n { "new" } else { "old" }))
                .collect();
            c.built(&long(n), &tree, &[(names[n], "1")]);
        }
        let last: Vec<(&str, &str)> = names
            .iter()
            .enumerate()
            .map(|(i, f)| (*f, if i < 7 { "new" } else { "old" }))
            .collect();
        let s = c.over(&long(9), &long(7), &last).unwrap();
        let mut m = s.mount().expect("a mount");
        assert_eq!(m.lowers.len(), 8);
        let runner = Path::new("/srv/a-user-with-a-long-name/a-folder-for-the-builds/runner");
        let there = |p: &Path| runner.join(p.strip_prefix(c.root.path()).unwrap());
        m.lowers = m.lowers.iter().map(|p| there(p)).collect();
        m.upper = m.upper.as_deref().map(there);
        m.work = there(&m.work);
        let label = "system_u:object_r:container_file_t:s0:c1022,c1023";
        let text = jord::linux::ownmount::options(&m, Some(label)).expect("each path fits");
        assert!(text.len() < 4096, "{} bytes", text.len());
    })
    .unwrap();
}

#[test]
fn a_job_over_a_result_gets_that_one_or_the_reason() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built("one", TREE, &[("lib", "1")]);
        let runs = c.start("runs", NEXT, &Want::Build).unwrap();
        let red = c.start("red", NEXT, &Want::Build).unwrap();
        c.write(&red, "half", "x");
        assert!(
            c.end(red, Ending::Red, NEXT),
            "the next build is warm from it"
        );
        let why = |r: Result<Start, StartError>| match r {
            Err(StartError::Refused { why, .. }) => why,
            r => panic!("{r:?}"),
        };
        assert_eq!(why(c.over("t", "runs", NEXT)), Refused::NotReady);
        assert_eq!(why(c.over("t", "red", NEXT)), Refused::Red);
        assert_eq!(why(c.over("t", "one", NEXT)), Refused::WrongTree);
        assert_eq!(
            why(c.over("t", "none", TREE)),
            Refused::Gone(Gone::NoRecord)
        );
        let (src, _) = c.source(TREE);
        let gate = ("t", Role::Gate, format!("{TREE:?}"));
        assert_eq!(
            why(c.ask(
                (gate.0, gate.1, &gate.2),
                src.path(),
                TREE,
                &Want::Over(name("one"))
            )),
            Refused::OtherPartition
        );
        drop(runs);
        assert_eq!(c.over("t", "one", TREE).unwrap().touched, 0);
    })
    .unwrap();
}

#[test]
fn what_a_job_over_a_result_wrote_goes_after_its_process_ended() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built("one", TREE, &[("lib", "1")]);
        let s = c.over("t", "one", TREE).unwrap();
        c.write(&s, "test-bin", "x");
        // the job's own process holds the locks too, and lives a moment longer than the lease
        let job: Vec<LockFile> = s
            .lock_paths()
            .iter()
            .map(|p| shared_lock(b, p).unwrap())
            .collect();
        assert!(!c.end(s, Ending::Passed, TREE), "no result");
        let held = c.sweep();
        assert_eq!((held.gone, held.held.len()), (0, 1));
        drop(job);
        assert_eq!(
            c.sweep(),
            Swept {
                gone: 1,
                ..Swept::default()
            }
        );
        assert_eq!(c.folders(), ["one.1.target"]);
        assert_eq!(c.reg().results().records().len(), 1);
    })
    .unwrap();
}

#[test]
fn a_build_that_did_not_end_by_itself_leaves_nothing_and_stops_no_other_job() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built("one", TREE, &[("lib", "1")]);
        let cut = c.start("cut", NEXT, &Want::Build).unwrap();
        let beside = c.start("beside", NEXT, &Want::Build).unwrap();
        assert_eq!(beside.from, Some((name("one"), 1)));
        c.write(&cut, "half", "x");
        assert!(!c.end(cut, Ending::Cut, NEXT));
        let empty = c.start("empty", NEXT, &Want::Build).unwrap();
        assert!(
            !c.end(empty, Ending::Red, NEXT),
            "red, and it wrote nothing"
        );
        assert_eq!(c.sweep().gone, 2);
        assert_eq!(c.folders(), ["beside.1.target", "one.1.target"]);
        assert_eq!(c.gone("cut"), Some(Gone::NotFinished));
        assert!(c.end(beside, Ending::Passed, NEXT));
    })
    .unwrap();
}

#[test]
fn the_guard_takes_no_part_of_a_needed_result() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.need(&["two"]);
        c.built("one", TREE, &[("lib", "1")]);
        c.built("two", NEXT, &[("bin", "2")]);
        let remove = |part: &str| {
            let id = item_id(part);
            crate::sync::guard::remove_one(b, &mut c.reg(), &id, &evict(&id), &|_| Ok(()))
        };
        for part in ["one.1.target", "two.1.target"] {
            assert!(remove(part).is_err(), "{part}");
        }
        assert_eq!(c.folders().len(), 2);
        c.need(&[]);
        remove("one.1.target").unwrap();
        assert!(c.reg().results().parts().is_empty(), "both had the part");
        c.sweep();
        assert_eq!(c.folders(), Vec::<String>::new());
    })
    .unwrap();
}

#[test]
fn a_sync_writes_the_parts_that_owe_one_and_no_other() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        let root = c.root.path();
        c.built("one", TREE, &[("lib", "12345")]);
        let first = sync(b, root).unwrap().unwrap();
        assert_eq!((first.parts, first.bytes), (1, 5));
        assert_eq!(sync(b, root).unwrap(), None);
        c.built("two", NEXT, &[("bin", "123")]);
        let runs = c.start("runs", NEXT, &Want::Build).unwrap();
        c.write(&runs, "half", "1234567");
        let next = sync(b, root).unwrap().unwrap();
        assert_eq!(
            (next.parts, next.bytes),
            (1, 3),
            "only what is new and closed"
        );
        drop(runs);
    })
    .unwrap();
}

// [D] (the probe of 2026-12-25: a script's `chmod` in one part changed the flat folder too)
#[test]
fn a_write_in_a_closed_part_past_the_mount_is_found_and_the_result_is_lost() {
    saman::entry(|b| {
        for late in [false, true] {
            let c = Case::new(b, stacking(8));
            c.need(&["one", "two"]);
            c.built("one", TREE, &[("lib", "1")]);
            c.built("two", NEXT, &[("bin", "2")]);
            if late {
                sync(b, c.root.path()).unwrap();
            }
            let lib = c.dir(&Part("one.1.target".into())).join("files/lib");
            eitri::fs::set_permissions(b, &lib, std::fs::Permissions::from_mode(0o700)).unwrap();
            c.housekeeping(2);
            assert_eq!(
                c.gone("two"),
                Some(Gone::Unreadable),
                "after a sync: {late}"
            );
            assert_eq!(
                c.gone("one"),
                Some(Gone::Unreadable),
                "after a sync: {late}"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_flat_folder_has_what_the_parts_show_and_copies_nothing() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built(
            "one",
            TREE,
            &[("d/keep", "1"), ("d/new", "1"), ("gone", "1")],
        );
        let s = c.start("two", NEXT, &Want::Build).unwrap();
        c.write(&s, "d/new", "2");
        // the kernel's record of a removed file; a system with no overlay has none, and the file stays
        let removed = crate::platform::make_whiteout(&s.files().join("gone"));
        assert!(c.end(s, Ending::Passed, NEXT));
        let reads = c.over("t", "two", NEXT).unwrap();
        let old = c.dir(&Part("one.1.target".into())).join("files/d/keep");
        let inode = eitri::fs::metadata(b, &old).unwrap().ino();
        c.housekeeping(3);
        assert_eq!(c.parts("two").len(), 2, "two parts are not three");
        c.housekeeping(2);
        let parts = c.parts("two");
        assert_eq!(parts.len(), 1);
        let flat = c.dir(&parts[0]).join("files");
        let text = |rel: &str| eitri::fs::read_to_string(b, flat.join(rel)).ok();
        assert_eq!(text("d/keep").as_deref(), Some("1"));
        assert_eq!(text("d/new").as_deref(), Some("2"));
        assert_eq!(eitri::fs::present(b, flat.join("gone")), !removed);
        assert_eq!(
            eitri::fs::metadata(b, flat.join("d/keep")).unwrap().ino(),
            inode
        );
        assert_eq!(c.parts("one").len(), 1, "the build under it is as it was");
        // the job that reads the old parts keeps them until its end
        assert_eq!(c.sees(&reads, "d/new").as_deref(), Some("2"));
        assert!(!c.end(reads, Ending::Passed, NEXT));
        c.sweep();
        assert_eq!(c.folders(), ["one.1.target", "two.1.target.flat1"]);
    })
    .unwrap();
}

#[test]
fn a_flat_folder_leaves_out_the_units_that_the_job_did_not_use() {
    saman::entry(|b| {
        let mut c = Case::new(b, stacking(8));
        c.prune = Some(PruneDecl {
            used: "used-units".into(),
            key: "-[0-9a-f]{16}".into(),
            dirs: vec!["deps".into()],
        });
        let (old, new) = ("deps/a-00000000000000aa", "deps/a-00000000000000bb");
        c.built("one", TREE, &[(old, "1"), ("deps/plain", "1")]);
        c.built(
            "two",
            NEXT,
            &[(new, "2"), ("used-units", "-00000000000000bb\n")],
        );
        c.housekeeping(2);
        let flat = c.dir(&c.parts("two")[0]).join("files");
        let there = |rel: &str| eitri::fs::present(b, flat.join(rel));
        assert_eq!(
            (there(old), there(new), there("deps/plain")),
            (false, true, true)
        );
        let one = c.dir(&c.parts("one")[0]).join("files");
        assert!(
            eitri::fs::present(b, one.join(old)),
            "the build under it has it"
        );
    })
    .unwrap();
}

// [D] (the desktop lost its power on 2026-12-19, 22 and 23) The real register, read again after another boot.
#[test]
fn after_a_power_cut_only_what_was_known_to_be_on_the_disk_is_there() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        let boot = |id: &str| {
            crate::sync::guard::restart_on_boot(b, &mut c.reg(), id);
            c.sweep();
        };
        boot("boot-1");
        c.need(&["safe", "late", "runs"]);
        c.built("safe", TREE, &[("lib", "1")]);
        c.housekeeping(8);
        c.built("late", NEXT, &[("bin", "2")]);
        drop(c.start("runs", NEXT, &Want::Build).unwrap());
        // the machine stopped inside the work on a flat folder: its folder is there, and no record names it
        let half = c.dir(&Part("safe.1.target.flat1".into()));
        put(b, &half.join("files/lib"), "");
        c.reg().reconcile(b);
        boot("boot-2");
        assert_eq!(c.gone("late"), Some(Gone::PowerLoss));
        assert_eq!(c.gone("runs"), Some(Gone::PowerLoss));
        assert_eq!(c.folders(), ["safe.1.target"], "the rest is removed");
        let s = c.over("t", "safe", TREE).unwrap();
        assert_eq!(c.sees(&s, "lib").as_deref(), Some("1"));
        let before = c.reg().results().clone();
        boot("boot-2");
        assert_eq!(*c.reg().results(), before, "a second start changes nothing");
    })
    .unwrap();
}

#[test]
fn a_serve_that_starts_again_takes_up_the_builds_that_live() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.need(&["lives", "died"]);
        let lives = c.start("lives", TREE, &Want::Build).unwrap();
        let died = c.start("died", TREE, &Want::Build).unwrap();
        // what `serve` keeps in the attempt's folder; the job's own process holds the locks
        let kept = serde_json::to_string(&lives).unwrap();
        let lost = serde_json::to_string(&died).unwrap();
        let job = shared_lock(b, &lives.lock_paths()[0]).unwrap();
        drop((lives, died));
        crate::sync::guard::restart_on_boot(b, &mut c.reg(), "");
        assert_eq!(c.gone("died"), Some(Gone::Crashed));
        let again = |text: &str| {
            serde_json::from_str::<Start>(text)
                .unwrap()
                .again(b, c.root.path())
        };
        assert!(again(&lost).is_err());
        let lives = again(&kept).unwrap();
        drop(job);
        c.sweep();
        c.write(&lives, "lib", "1");
        assert!(c.end(lives, Ending::Passed, TREE));
        assert_eq!(c.over("t", "lives", TREE).unwrap().touched, 0);
    })
    .unwrap();
}

#[test]
fn a_build_whose_end_is_not_on_record_ends_at_the_next_sweep() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        drop(c.start("one", TREE, &Want::Build).unwrap());
        assert_eq!(c.sweep().gone, 1);
        assert_eq!(c.gone("one"), Some(Gone::NotFinished));
    })
    .unwrap();
}

// [D] (the probe of 2026-12-25: with new times on the source's folders, 3 packages compiled again: their build scripts
// watch a folder) Each file and each folder of the source has the time that the build saw.
#[test]
fn the_source_of_a_job_over_a_result_has_the_times_that_the_build_saw() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        let key = format!("{TREE:?}");
        let all = ["src/a.rs", "src/sub/b.rs", "src/sub", "src", ""];
        let times = |src: &Path| all.map(|p| time_of(b, &src.join(p)));
        // the build runs on a checkout of long ago
        let (src, list) = c.source(TREE);
        for (p, secs) in [("src/a.rs", 1000), ("src/sub/b.rs", 2000)] {
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            eitri::fs::open(b, src.path().join(p))
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(at))
                .unwrap();
        }
        let build = c
            .ask(("one", Role::Author, &key), src.path(), TREE, &Want::Build)
            .unwrap();
        let saw = times(src.path());
        assert_eq!(saw[3], (2000, 0), "a folder is as new as its newest file");
        c.write(&build, "lib", "1");
        c.store.end(b, build, Ending::Passed, &list).unwrap();
        let (fresh, _) = c.source(TREE);
        assert_ne!(times(fresh.path()), saw);
        let over = Want::Over(name("one"));
        let s = c
            .ask(("t", Role::Author, &key), fresh.path(), TREE, &over)
            .unwrap();
        assert_eq!(s.touched, 0);
        assert_eq!(times(fresh.path()), saw);
    })
    .unwrap();
}

#[test]
fn where_nothing_stacks_a_job_works_in_a_copy_that_it_may_write() {
    saman::entry(|b| {
        let mut c = Case::new(b, stacking(8));
        c.built("one", TREE, &[("lib", "1"), ("d/old", "1")]);
        let s = c.start("two", NEXT, &Want::Build).unwrap();
        c.write(&s, "d/new", "2");
        let read_only = std::fs::Permissions::from_mode(0o444);
        eitri::fs::set_permissions(b, s.files().join("d/new"), read_only).unwrap();
        assert!(c.end(s, Ending::Passed, NEXT));
        // the same runner folder, on a machine that does not stack any more; no size is too large for a job over a result
        c.store = Store::new(c.root.path(), plain(), limits(0, 8));
        let s = c.over("t", "two", NEXT).unwrap();
        assert!(s.mount().is_none());
        for (rel, body) in [("lib", "1"), ("d/old", "1"), ("d/new", "2")] {
            assert_eq!(c.sees(&s, rel).as_deref(), Some(body), "{rel}");
        }
        let mode = eitri::fs::metadata(b, s.files().join("d/new"))
            .unwrap()
            .mode();
        assert_eq!(mode & 0o200, 0o200, "the job may write over it");
        eitri::fs::write(b, s.files().join("d/new"), b"3").unwrap();
        let of_two = c.dir(&c.parts("two")[0]).join("files/d/new");
        assert_eq!(eitri::fs::read_to_string(b, of_two).unwrap(), "2");
        // a build has a limit for the bytes that it copies
        let build = c.start("three", NEXT, &Want::Build).unwrap();
        assert_eq!(build.from, None);
    })
    .unwrap();
}

#[test]
fn a_probe_that_failed_gives_no_start() {
    saman::entry(|b| {
        let c = Case::new(b, Probed::default());
        let r = c.start("one", TREE, &Want::Build);
        assert!(matches!(r, Err(StartError::Io(_))), "{r:?}");
        assert!(c.reg().results().records().is_empty());
    })
    .unwrap();
}

#[test]
fn a_result_whose_folder_is_gone_is_lost_and_the_next_closest_is_the_start() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.need(&["near"]);
        c.built("one", TREE, &[("lib", "1")]);
        let near = c.start("near", NEXT, &Want::Build).unwrap();
        let dir = near.files();
        c.write(&near, "bin", "2");
        assert!(c.end(near, Ending::Passed, NEXT));
        eitri::fs::remove_dir_all(b, &dir).unwrap();
        let s = c.start("two", NEXT, &Want::Build).unwrap();
        assert_eq!(s.from, Some((name("one"), 1)));
        assert_eq!(c.gone("near"), Some(Gone::Unreadable));
    })
    .unwrap();
}

// [D] The folders of the pool before the results: each one goes, except one with a job of an earlier `serve` in it or in its
// layer. That one goes after the process ended, and then nothing of the pool is left. The results stay.
#[test]
fn the_folders_of_the_old_pool_go_when_nobody_holds_them() {
    saman::entry(|b| {
        let c = Case::new(b, stacking(8));
        c.built("b1", TREE, &[("one", "1")]);
        let old = |k: &str| {
            let rel = Path::new("pool/p/private/author/tc1/target").join(k);
            let dir = c.root.path().join(&rel);
            put(b, &dir.join("data/f"), "1");
            put(b, &dir.join("layers/l1/upper/f"), "2");
            let id = format!("{OLD_POOL}p/private/author/tc1/target/{k}");
            let mut reg = c.reg();
            reg.add(b, item(&id, ItemKind::Output), &rel).unwrap();
            // the record that the last `serve` left: a job has it
            let held = forseti::disk::state::Event::Hold("clippy".into());
            reg.transition(b, &id, Change::State(held), epoch_s())
                .unwrap();
            dir
        };
        let (own, layer, ended) = (old("o1"), old("o2"), old("o3"));
        let jobs = [own.join("hold"), layer.join("layers/l1/lock")];
        let jobs = jobs.map(|lock| eitri::claim::take(b, &lock).unwrap());
        let first = empty_old_pool(b, &mut c.reg());
        assert_eq!((first.gone, first.held.len()), (1, 2), "{first:?}");
        let there = [&own, &layer, &ended].map(|dir| eitri::fs::present(b, dir));
        assert_eq!(there, [true, true, false]);
        drop(jobs);
        assert_eq!(empty_old_pool(b, &mut c.reg()).gone, 2);
        assert!(!eitri::fs::present(b, c.root.path().join("pool")));
        assert_eq!(empty_old_pool(b, &mut c.reg()), Swept::default());
        assert!(matches!(c.state("b1"), Some(State::Ready { .. })));
    })
    .unwrap();
}
