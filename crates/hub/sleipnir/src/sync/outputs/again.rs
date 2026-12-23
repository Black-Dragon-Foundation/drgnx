//! An attempt's leases across a restart of `serve` (docs/develop/sleipnir.md, "The output pool"): the borrow writes them to
//! the attempt's folder, and the `serve` that finds the attempt running takes them up again from there, so a pass that
//! ends after a restart keeps what the job built.
//!
//! The register is the truth of a folder; the file only says which one the attempt has and what its release needs (the
//! mtimes that the job saw). A lease is taken up only when the register still shows the attempt's own layer open, or the
//! folder lent: the restart's pass closed each one whose job was dead, and a layer is never called good on a guess.

use super::*;
use forseti::disk::folder::{LayerState, Phase};

/// The file in an attempt's folder that holds its leases ([`write`]).
pub const LEASE_FILE: &str = "lease.json";

/// What an attempt's release needs, from the borrow to its end.
#[derive(Debug)]
pub struct Lent {
    pub leases: Vec<Lease>,
    /// The attempt's worktree and the files it read (path, blob id).
    pub worktree: String,
    pub tree: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
struct LentRec {
    leases: Vec<LeaseRec>,
    worktree: String,
    tree: Vec<(String, String)>,
}

/// A [`Lease`] without its lock.
#[derive(Serialize, Deserialize)]
struct LeaseRec {
    n: u32,
    stage: String,
    pick: Pick,
    path: PathBuf,
    touched: usize,
    id: String,
    output: String,
    warm: bool,
    seeded_from: Option<String>,
    layer: Option<Layer>,
    kind: LeaseKind,
    times: BTreeMap<String, Stamp>,
    dir: PathBuf,
}

/// Writes LENT to the folder DIR of its attempt. Before the job starts: a restart finds the file for each job that runs.
pub fn write(b: &saman::Blocking, dir: &Path, lent: &Lent) -> villa::Result<()> {
    let rec = LentRec {
        leases: lent
            .leases
            .iter()
            .map(|l| LeaseRec {
                n: l.n,
                stage: l.stage.clone(),
                pick: l.pick,
                path: l.path.clone(),
                touched: l.touched,
                id: l.id.clone(),
                output: l.output.clone(),
                warm: l.borrow == Borrow::Warm,
                seeded_from: l.seeded_from.clone(),
                layer: l.layer.clone(),
                kind: l.kind,
                times: l.times.clone(),
                dir: l.dir.clone(),
            })
            .collect(),
        worktree: lent.worktree.clone(),
        tree: lent.tree.clone(),
    };
    let body = serde_json::to_vec(&rec).map_err(|e| io_err(LEASE_FILE, io::Error::other(e)))?;
    eitri::replace_file(b, &dir.join(LEASE_FILE), &body).map_err(|e| io_err(LEASE_FILE, e))
}

/// The leases of the attempt whose folder is DIR, taken up again from the runner folder ROOT after the restart's pass over
/// the register. One that the register does not show as this attempt's is left out, and the log says which. None: the
/// attempt lent none.
pub fn take_up(b: &saman::Blocking, root: &Path, dir: &Path) -> villa::Result<Option<Lent>> {
    let text = match eitri::read_string(b, &dir.join(LEASE_FILE), eitri::SMALL_FILE) {
        Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => r.map_err(|e| io_err(LEASE_FILE, e))?,
    };
    let rec: LentRec =
        serde_json::from_str(&text).map_err(|e| io_err(LEASE_FILE, io::Error::other(e)))?;
    let mut leases = vec![];
    for l in rec.leases {
        let id = l.id.clone();
        match lease(b, root, l) {
            Ok(l) => leases.push(l),
            Err(e) => annall::eline!(
                "the output pool: {id}: the lease of {} is not taken up again: {e}",
                dir.display()
            ),
        }
    }
    Ok(Some(Lent {
        leases,
        worktree: rec.worktree,
        tree: rec.tree,
    }))
}

/// The lease of L, with its lock. The lock comes first: from there on no pass closes the layer or gives the folder away, so
/// what the register then shows stands.
fn lease(b: &saman::Blocking, root: &Path, l: LeaseRec) -> villa::Result<Lease> {
    let mut lease = Lease {
        hold: eitri::open_lock(b, &l.dir.join("hold"), 0o600)
            .map_err(|e| io_err("a folder's lock", e))?,
        n: l.n,
        stage: l.stage,
        pick: l.pick,
        path: l.path,
        touched: l.touched,
        id: l.id,
        output: l.output,
        borrow: if l.warm { Borrow::Warm } else { Borrow::Cold },
        // the lend fact has it already
        distance: None,
        seeded_from: l.seeded_from,
        layer: l.layer,
        kind: l.kind,
        times: l.times,
        dir: l.dir,
    };
    if lease.layer.is_some() {
        lease.hold = eitri::open_lock(b, &lease.hold_path(), 0o600)
            .map_err(|e| io_err("a layer's lock", e))?;
    }
    flock(&lease.hold, FlockOperation::NonBlockingLockShared)
        .map_err(|e| io_err("a folder's lock", e))?;
    let folder = Register::open(b, root)?.folder(&lease.id);
    let ours = folder.is_some_and(|f| match &lease.layer {
        Some(layer) => f
            .layers
            .iter()
            .any(|r| r.id == layer.name() && matches!(r.state, LayerState::Open { .. })),
        None => f.phase == Phase::Lent,
    });
    if !ours {
        return Err(villa::Error::unavailable(
            "the register does not show it as this attempt's",
        ));
    }
    Ok(lease)
}

#[cfg(test)]
mod tests {
    //! test-pattern: sandbox (D): a pool in a temp folder; the lock that `job-exec` holds stands for the job, and the
    //! guard's restart pass for the restart of `serve`.
    use super::super::layer::{End, Why};
    use super::super::tests::{key, pool, source, staged, target};
    use super::*;
    use forseti::share::Method;

    const TREE: [(&str, &str); 1] = [("a.rs", "2")];

    /// A pool that lays a layer (LAYERS) or lends the folder itself, with one built folder; then a job that runs at
    /// [`TREE`] in the folder DIR: what it was lent, written there, and the job's own locks.
    fn running(
        b: &saman::Blocking,
        root: &Path,
        dir: &Path,
        layers: bool,
    ) -> (Pool, Vec<LockFile>) {
        let mut p = pool(b, root, 1);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let first = staged(b, &mut p, &k, "w", "compile");
        super::super::tests::done(b, &mut p, first, "w");
        p.way = layers.then_some(Method::Overlay);
        let (src, tree) = source(b, &TREE);
        let names = ("w", "compile", "objects");
        let leases = p
            .borrow_all(b, &[(k, target())], src.path(), names, &tree)
            .unwrap();
        assert_eq!(leases[0].layer.is_some(), layers);
        eitri::fs::create_dir_all(b, dir).unwrap();
        write_hold(b, dir, &leases).unwrap();
        let job = hold_for_job(b, dir).unwrap();
        let lent = Lent {
            leases,
            worktree: "w".into(),
            tree,
        };
        write(b, dir, &lent).unwrap();
        (p, job)
    }

    /// `serve` starts again: its pass over the register, then the leases of the attempt in DIR.
    fn restarted(b: &saman::Blocking, root: &Path, dir: &Path) -> Vec<Lease> {
        let mut reg = Register::open(b, root).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        drop(reg);
        take_up(b, root, dir).unwrap().map_or(vec![], |l| l.leases)
    }

    // [D] A job that runs across one restart, and across two, passes: its layer closes as good with the source it was built
    // from, so the next job at that tree finds nothing changed.
    #[test]
    fn a_pass_after_a_restart_keeps_what_the_job_built() {
        saman::entry(|b| {
            for restarts in [1, 2] {
                let root = tempfile::tempdir().unwrap();
                let dir = root.path().join("jobs/j.1");
                let (mut p, job) = running(b, root.path(), &dir, true);
                let mut leases = vec![];
                for _ in 0..restarts {
                    drop(std::mem::take(&mut leases));
                    leases = restarted(b, root.path(), &dir);
                }
                assert_eq!(leases.len(), 1, "after {restarts} restart(s)");
                let l = leases.remove(0);
                let upper = l.layer.clone().unwrap().upper;
                eitri::fs::write(b, upper.join("built"), b"2").unwrap();
                // job-exec ended before the result is read; the settle does not close a layer that serve holds
                drop(job);
                p.settle_layers(b);
                let (src, tree) = source(b, &TREE);
                let end = p.release_layer(b, l, &tree, (true, None)).unwrap();
                assert_eq!(end, End::Closed { good: true });
                p.settle_layers(b);
                p.settle_writable(b);
                let k = key(Role::Author, None);
                let names = ("w", "compile", "objects");
                let next = p
                    .borrow_all(b, &[(k, target())], src.path(), names, &tree)
                    .unwrap();
                assert_eq!(next[0].touched, 0, "nothing is compiled again");
                assert_eq!(
                    eitri::fs::read(b, next[0].path.join("built")).unwrap(),
                    b"2"
                );
            }
        })
        .unwrap();
    }

    // [D] The job is stopped after the restart: its layer goes, and the folder under it stays built.
    #[test]
    fn a_stop_after_a_restart_drops_the_layer() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("jobs/j.1");
            let (mut p, job) = running(b, root.path(), &dir, true);
            let mut leases = restarted(b, root.path(), &dir);
            assert_eq!(leases.len(), 1);
            let l = leases.remove(0);
            let id = l.id.clone();
            drop(job);
            let end = p.release_layer(b, l, &[], (false, None)).unwrap();
            let why = Why::NotFinished;
            assert_eq!(end, End::Discarded { why });
            p.settle_layers(b);
            let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
            assert!(rec.layers.is_empty(), "{rec:?}");
            assert!(rec.content.source().is_some(), "the lower stays built");
        })
        .unwrap();
    }

    // [D] Where nothing overlays, the job has the folder itself: the folder is taken up, and its release records the source.
    #[test]
    fn a_lent_folder_is_taken_up_after_a_restart() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("jobs/j.1");
            let (mut p, job) = running(b, root.path(), &dir, false);
            let mut leases = restarted(b, root.path(), &dir);
            assert_eq!(leases.len(), 1);
            let l = leases.remove(0);
            let id = l.id.clone();
            eitri::fs::write(b, l.path.join("built"), b"2").unwrap();
            drop(job);
            let (_src, tree) = source(b, &TREE);
            assert!(p.release_with(b, l, "w", &tree, None).unwrap());
            let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
            assert!(rec.content.source().is_some(), "{rec:?}");
        })
        .unwrap();
    }

    // [D] Nothing is called good on a guess: a job that was dead at the restart has its layer closed by the restart's pass,
    // and a file that does not read whole gives no lease.
    #[test]
    fn a_lease_that_is_not_certain_is_not_taken_up() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("jobs/j.1");
            let (_p, job) = running(b, root.path(), &dir, true);
            let whole = eitri::fs::read(b, dir.join(LEASE_FILE)).unwrap();
            eitri::fs::write(b, dir.join(LEASE_FILE), &whole[..whole.len() / 2]).unwrap();
            assert!(take_up(b, root.path(), &dir).is_err(), "half a file");
            eitri::fs::write(b, dir.join(LEASE_FILE), &whole).unwrap();
            drop(job);
            assert!(restarted(b, root.path(), &dir).is_empty(), "a dead job");
            let none = root.path().join("jobs/j.2");
            assert!(take_up(b, root.path(), &none).unwrap().is_none());
        })
        .unwrap();
    }
}
