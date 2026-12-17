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
//! and a folder with the mark that no job holds at the runner's start is trashed whole ([`trash_unfinished`]), as a folder
//! of a merge that did not end is. A layer that no job holds at the runner's start is removed with it.

use super::*;

/// The file in a scratch folder (one that is not a layer) that says it is a scratch of a lease.
pub const MARK: &str = "scratch";

/// What a lease leaves when it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
/// scratch folder is never lent or counted (`select` and `busy` both read it).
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
    /// A layer is removed and never merged; a scratch folder goes whole, with its register item.
    pub fn release_scratch(&mut self, b: &saman::Blocking, l: Lease) -> villa::Result<()> {
        if let Some(layer) = &l.layer {
            self.remove_layer(b, layer);
            return Ok(());
        }
        // the lease's own hold on the folder ends first: a removal waits for a folder that is held
        let id = l.id.clone();
        drop(l);
        let mut reg = Register::open(b, &self.root)?;
        drop_folder(b, &mut reg, &id);
        Ok(())
    }
}

/// The scratch folder ID trashed whole, with its item.
fn drop_folder(b: &saman::Blocking, reg: &mut Register, id: &str) {
    let evict = forseti::disk::plan::Evict {
        id: id.to_string(),
        step: 0,
        why: forseti::disk::plan::Why::Ordered("a scratch that ended".into()),
        score: None,
        rule: "scratch".into(),
    };
    if let Err(e) = crate::sync::guard::remove_one(b, reg, id, &evict, &|_| Ok(())) {
        annall::eline!("the output pool: {id}: a scratch folder stays: {e}");
    }
}

/// Whether no job holds the pool folder DIR: its `hold` and its `seed` lock (a layer's reader) are both free. A job-exec that
/// outlives its serve holds `hold`, a serve that holds a lease holds `seed`: a view is live while either is held.
fn idle(b: &saman::Blocking, dir: &Path) -> bool {
    ["hold", "seed"].iter().all(|name| {
        eitri::open_lock(b, std::path::Path::new(&dir.join(name)), 0o600)
            .ok()
            .is_some_and(|f| {
                try_lock(b, &f, FlockOperation::NonBlockingLockExclusive).unwrap_or(false)
            })
    })
}

/// At the runner's start: a folder whose merge did not end ([`trash_merging`]), every scratch folder and every layer that no
/// job holds are removed whole. Returns how many.
pub fn trash_unfinished(b: &saman::Blocking, reg: &mut Register) -> usize {
    let mut acted = trash_merging(b, reg);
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
        if marked(b, &dir) && idle(b, &dir) {
            drop_folder(b, reg, &id);
            acted += 1;
            continue;
        }
        let layers = subdirs(b, &dir.join("layers"));
        if layers.is_empty() || !idle(b, &dir) {
            continue;
        }
        for layer in layers {
            if let Ok(rel) = layer.strip_prefix(reg.root())
                && let Err(e) = remove_beneath(b, reg.root(), rel)
                && e.kind() != io::ErrorKind::NotFound
            {
                annall::eline!("the output pool: layer {}: {e}", layer.display());
                continue;
            }
            acted += 1;
        }
    }
    acted
}
