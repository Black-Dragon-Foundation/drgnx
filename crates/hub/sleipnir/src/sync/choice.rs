//! The pool's choice of a folder, as one pure function (docs/develop/sleipnir.md, "The output pool").
//!
//! `Pool::choose` reads each folder of the partition as its record says ([`Folder`]) and asks [`decide`], one time, for
//! both kinds of lease: which source the job starts from, which folder it waits for, that no place is free for it, or that
//! it starts empty. The rules:
//!
//! - A good source of the job's share, or of its own stage, is *now* (a folder's files, or a closed layer that takes a
//!   stack) or *soon* (its folder merges, is pruned or owes its walk, or it takes no stack before its merge). No other
//!   folder is a source: a folder of another share holds output that the job never reads (the proof run: `clippy` copied
//!   22.5 GB of a build).
//! - The closest source that is now is used.
//! - The job waits for a closer source that is soon in two cases only: it is the build of the job's own tree (distance 0),
//!   or nothing is now. A merge can cost more than a small compile, and an empty start costs more than both (desktop,
//!   2026-12-22: a conformance shard met `build`'s folder in its merge, got an empty folder and compiled 701 crates again).
//! - The job starts empty only when no source is there for it, now or soon.
//! - The kinds differ in the place only. A `Scratch` is dropped at its end and needs none. A `Keep` job that uses a
//!   folder's files needs its own folder or room for one more; a layer that stacks lives in the folder of its source and
//!   needs none. A folder that takes a job and holds nothing for it ([`Folder::spare`]) is such room: the copy of the source
//!   takes its place. With no room at all, and a job in each of its own folders, a `Keep` job is `Busy`.

use super::outputs::{LeaseKind, Pick};
use std::cmp::Reverse;

/// How a source is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum When {
    /// Now: the folder's own files.
    Files,
    /// Now: a closed layer of the folder that a new layer stacks on.
    Stack,
    /// When the folder's merge, prune or walk ends.
    Soon,
}

/// One build that a folder holds, and whose source is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    /// How many files of the job's tree differ from what it was built from.
    pub distance: usize,
    pub when: When,
}

/// Whether a job may write in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// No job writes in it and no change runs: it takes a job.
    Now,
    /// Its merge, its prune or its walk runs or is owed.
    Soon,
    /// A job writes in it, or a copy reads it.
    Held,
}

/// One folder of the partition, as its record says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Folder {
    /// The job's own stage built in it last.
    pub mine: bool,
    /// No stage built in it.
    pub unclaimed: bool,
    /// A stage with the job's `outputs-share` built in it, the job's own stage included (never true for an empty share).
    pub same_share: bool,
    /// The folder last built the job's own worktree.
    pub same_worktree: bool,
    /// When a job last ended in it: a higher number is newer.
    pub seq: u64,
    pub place: Place,
    /// The builds it holds that a job may start from. Empty: nothing is in it, or nothing says what is in it.
    pub sources: Vec<Source>,
}

impl Folder {
    /// Whether a job may start from what the folder holds.
    pub(crate) fn is_source(&self) -> bool {
        self.mine || self.same_share
    }

    /// Whether a lease of KIND writes in the folder itself (or in a layer that is the folder's own next build).
    pub(crate) fn takes(&self, kind: LeaseKind) -> bool {
        kind == LeaseKind::Keep && self.mine && self.place == Place::Now
    }

    /// Whether the folder takes a job and holds nothing for it: no stage claimed it, or it is the stage's own and nothing says
    /// what is in it. A new folder may take its place.
    pub(crate) fn spare(&self) -> bool {
        self.place == Place::Now && (self.unclaimed || (self.mine && self.sources.is_empty()))
    }
}

/// What a job does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Start from this source (its index) of the folder at this index.
    Use { folder: usize, source: usize },
    /// Wait for the merge, the prune or the walk of the folder at this index.
    Wait(usize),
    /// No folder takes the job, and no new one may be made: wait for a job's end.
    Busy,
    /// Start with nothing: in the folder at this index, by this rule, or in a new one (none).
    Empty(Option<(usize, Pick)>),
}

/// The choice for a lease of KIND over FOLDERS, every folder of the partition; ROOM: the job's stage may make one more.
pub(crate) fn decide(kind: LeaseKind, room: bool, folders: &[Folder]) -> Decision {
    let room = room || folders.iter().any(Folder::spare);
    // whether the job has a place for what it starts from: a scratch needs none, a stack lives in its source's folder
    let has_place = |f: &Folder, s: &Source| {
        kind == LeaseKind::Scratch
            || match s.when {
                When::Stack => true,
                When::Files => room || f.takes(kind),
                When::Soon => room || f.mine,
            }
    };
    let sources = || {
        folders
            .iter()
            .enumerate()
            .filter(|(_, f)| f.is_source())
            .flat_map(|(i, f)| f.sources.iter().enumerate().map(move |(j, s)| (i, f, j, s)))
            .filter(|(_, f, _, s)| has_place(f, s))
    };
    // of equally close sources: the stage's own free folder (no new one for nothing), then files, then a stack
    let rank = |f: &Folder, s: &Source| match s.when {
        When::Files if f.mine && f.place == Place::Now => 0,
        When::Files => 1,
        _ => 2,
    };
    let now = sources()
        .filter(|(_, _, _, s)| s.when != When::Soon)
        .min_by_key(|(_, f, _, s)| (s.distance, rank(f, s), !f.same_worktree, Reverse(f.seq)));
    let soon = sources()
        .filter(|(_, _, _, s)| s.when == When::Soon)
        .min_by_key(|(_, f, _, s)| (s.distance, !f.mine, !f.same_worktree, Reverse(f.seq)));
    match (now, soon) {
        (None, Some((i, ..))) => return Decision::Wait(i),
        (Some((_, _, _, n)), Some((i, _, _, s))) if s.distance == 0 && n.distance > 0 => {
            return Decision::Wait(i);
        }
        (Some((folder, _, source, _)), _) => return Decision::Use { folder, source },
        (None, None) => {}
    }
    // no source, now or soon: the job starts empty where a place is
    if kind == LeaseKind::Scratch {
        return Decision::Empty(None);
    }
    let own = |place: Place| {
        folders
            .iter()
            .enumerate()
            .filter(|(_, f)| f.mine && f.place == place)
            .max_by_key(|(_, f)| (f.same_worktree, f.seq))
            .map(|(i, _)| i)
    };
    if let Some(i) = own(Place::Now) {
        return Decision::Empty(Some((i, Pick::Stage)));
    }
    if let Some(i) = own(Place::Soon) {
        return Decision::Wait(i);
    }
    // the oldest folder that no stage claimed: what is in it is of no use to a job
    let unclaimed = folders
        .iter()
        .enumerate()
        .filter(|(_, f)| f.unclaimed && f.place == Place::Now)
        .min_by_key(|(_, f)| f.seq);
    match unclaimed {
        Some((i, _)) => Decision::Empty(Some((i, Pick::Free))),
        None if room => Decision::Empty(None),
        None => Decision::Busy,
    }
}

#[cfg(test)]
mod tests;
