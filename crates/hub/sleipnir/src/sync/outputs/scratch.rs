//! A scratch lease: a follower stage's disposable view of a stage's newest folder (docs/develop/sleipnir.md, "The output
//! pool"; cache design P3).
//!
//! A stage that declares `outputs-mode = "scratch"` (a test stage that runs what the build stage built, and a command
//! artifact that builds in the share of the build stage) reads the folder of its share and keeps nothing: the job runs
//! over the share's newest folder, and at its end, whatever the verdict, what it wrote is dropped. The follower owns no
//! folder. The way to make the view is the one `forseti::share::choose` gives: a layer over the folder (overlay), a clone
//! or a copy that the end removes, or an empty folder (cold) when the share has no folder yet.
//!
//! A scratch folder that is not a layer is a folder of the partition with the mark [`MARK`] in it: `select` never lends it,
//! and a folder with the mark that no job holds is trashed whole: at the runner's start ([`trash_unfinished`]), as a folder
//! of a merge that did not end is, and after each look of the settle ([`end_scratches`]). A layer is on its folder's record,
//! and the restart settles it there.

use super::*;

/// The file in a scratch folder (one that is not a layer) that says it is a scratch of a lease.
pub const MARK: &str = "scratch";

/// What a lease leaves when it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeaseKind {
    /// The folder is the stage's from now on ([`Pick::Stage`]): it keeps what the job built.
    #[default]
    Keep,
    /// A disposable view: nothing stays at the end ([`Pool::release_scratch`]).
    Scratch,
}

impl From<forseti::OutputsMode> for LeaseKind {
    fn from(mode: forseti::OutputsMode) -> LeaseKind {
        match mode {
            forseti::OutputsMode::Keep => LeaseKind::Keep,
            forseti::OutputsMode::Scratch => LeaseKind::Scratch,
        }
    }
}

/// Whether the pool folder DIR is a scratch folder.
pub(super) fn marked(b: &saman::Blocking, dir: &Path) -> bool {
    eitri::fs::present(b, dir.join(MARK))
}

/// The numbered folders of partition PART that a job may take: every folder but a scratch one. The one place that says a
/// scratch folder is never lent or counted.
pub(super) fn lendable(b: &saman::Blocking, part: &Path) -> Vec<PathBuf> {
    subdirs(b, part)
        .into_iter()
        .filter(|d| number(d).is_some() && !marked(b, d))
        .collect()
}

/// The mark of a new scratch folder DIR.
pub(super) fn mark(b: &saman::Blocking, dir: &Path) -> Result<(), BorrowError> {
    eitri::fs::write_atomic(b, &dir.join(MARK), "scratch")
        .map_err(|e| io_err("a scratch mark", e))?;
    Ok(())
}

impl Pool {
    /// The scratch lease L ended (a pass, a red, any other end): nothing of it stays, and the folder it viewed is as it was.
    /// A layer closes as not good and is never merged; a scratch folder goes whole, with its register item.
    pub fn release_scratch(&mut self, b: &saman::Blocking, l: Lease) -> villa::Result<()> {
        // a view is a layer on record that never merges: it closes as not good, and the settle after its result may merge
        // other layers
        if l.layer.is_some() {
            self.release_layer(b, l, &[], (false, None))?;
            return Ok(());
        }
        // the lease's own hold on the folder ends first: a removal waits for a folder that is held
        let id = l.id.clone();
        let dir = l.dir.clone();
        drop(l);
        // `job-exec` may hold it for a moment more: the look after this release finds it and waits for that process's end
        if super::choose::held(b, &dir) {
            return Ok(());
        }
        let mut reg = Register::open(b, &self.root)?;
        drop_folder(b, &mut reg, &id);
        Ok(())
    }
}

/// The scratch folder ID trashed whole, with its item; whether it is gone.
fn drop_folder(b: &saman::Blocking, reg: &mut Register, id: &str) -> bool {
    let evict = forseti::disk::plan::Evict {
        id: id.to_string(),
        step: 0,
        why: forseti::disk::plan::Why::Ordered("a scratch that ended".into()),
        score: None,
        rule: "scratch".into(),
    };
    match crate::sync::guard::remove_one(b, reg, id, &evict, &|_| Ok(())) {
        Ok(()) => true,
        Err(e) => {
            annall::eline!("the output pool: {id}: a scratch folder stays: {e}");
            false
        }
    }
}

/// What one look at the locks of a pool folder found.
enum Look {
    /// Nobody holds the folder.
    Free,
    /// Someone holds this lock file.
    Held(PathBuf),
    /// A lock file cannot be read: nothing says who holds it.
    Unread,
}

/// Who holds the pool folder DIR: one probe of its `hold` and its `seed` lock (a layer's reader). A job-exec that outlives
/// its serve holds `hold`, a serve that holds a lease holds `seed`: a view is live while either is held.
fn look(b: &saman::Blocking, dir: &Path) -> Look {
    for name in ["hold", "seed"] {
        let file = dir.join(name);
        let taken = eitri::open_lock(b, &file, 0o600)
            .map_err(io::Error::from)
            .and_then(|f| try_lock(b, &f, FlockOperation::NonBlockingLockExclusive));
        match taken {
            Ok(true) => {}
            Ok(false) => return Look::Held(file),
            Err(_) => return Look::Unread,
        }
    }
    Look::Free
}

/// At the runner's start: [`end_scratches`], and how many went.
pub fn trash_unfinished(b: &saman::Blocking, reg: &mut Register) -> usize {
    end_scratches(b, reg).0
}

/// Every scratch folder that no job holds is removed whole (the layers are the folders' records':
/// [`crate::sync::guard::restart`]): how many went, and the id of each one that stays because someone holds it, with the lock
/// file that is held. A lease takes `hold` before it writes the mark, so the folder of a lease that starts is never taken for
/// an ended one.
pub fn end_scratches(b: &saman::Blocking, reg: &mut Register) -> (usize, Vec<(String, PathBuf)>) {
    let (mut gone, mut busy) = (0, vec![]);
    let dirs: Vec<(String, PathBuf)> = reg
        .states()
        .into_iter()
        .filter(|(id, _)| id.starts_with(ID_PREFIX))
        .filter_map(|(id, _)| {
            let (_, rel) = reg.get(&id)?;
            Some((id, reg.root().join(rel)))
        })
        .collect();
    for (id, dir) in dirs {
        if !marked(b, &dir) {
            continue;
        }
        // one look decides: two would let a holder that comes or goes between them leave the folder with nobody to wait for it
        match look(b, &dir) {
            Look::Free => gone += usize::from(drop_folder(b, reg, &id)),
            Look::Held(lock) => busy.push((id, lock)),
            // the next look reads it again
            Look::Unread => {}
        }
    }
    (gone, busy)
}
