//! One artifact's copy on one machine: [`CopyState`], the events that change it ([`Event`]), what a change causes
//! ([`Effect`]) and the one rule ([`transition`], artifact placement spec §5.4). Pure: no store, no clock, no I/O.
//!
//! - Every non-terminal state carries what it waits for: its consumers (`by`, `wanted`), its job, its source, its
//!   reason. There is no free text.
//! - An event the table does not name is refused ([`villa::Error::refused`]) and changes nothing.
//! - A copy keeps its own content digest (`Present { digest }`). A build sets it from the runner's `committed` frame; a
//!   copy is verified against its source's digest. The artifact's `digest` is the first build's, the anchor a copy of
//!   an unknown source is checked against.

use std::collections::BTreeSet;

use forseti::disk::plan::Why;
use serde::{Deserialize, Serialize};

use super::JobId;
use super::store::ArtifactRow;

/// What a passed build made: the content digest, its size and the build's cost (`max(cpu_s, wall_s)`), the runner's
/// word in its `committed` frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Built {
    pub digest: String,
    pub bytes: u64,
    pub cost_s: f64,
}

/// One artifact's copy on one machine. The only writer is [`transition`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum CopyState {
    /// A consumer needs it here; no way started yet (one tick at most).
    Wanted { by: BTreeSet<JobId> },
    /// A build job makes it here.
    Building { job: JobId, by: BTreeSet<JobId> },
    /// A copy job brings it here from `from`, whose copy has `digest`: the target's copy must have it too.
    Copying {
        job: JobId,
        from: String,
        offset: u64,
        total: u64,
        digest: String,
        by: BTreeSet<JobId>,
    },
    /// A copy job ended because `runner` found a live maker of `item` (the runner's `copy-busy`): the source is there. The
    /// consumers wait for the runner's `item-free {item}`, the one event that asks again (`Wanted`); a lost link or a hub
    /// restart ends it typed (`BusyLost`). `job` is the copy job that ended.
    Busy {
        job: JobId,
        item: String,
        runner: String,
        by: BTreeSet<JobId>,
    },
    /// Here, with its content digest. `suspect`: the digest a copy from here gave instead of `digest`; such a copy is
    /// never a source again while it holds this content (a restart keeps the row, and so the mark).
    Present {
        since: u64,
        verified: u64,
        digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suspect: Option<String>,
    },
    /// The runner's guard planned it. `wanted`: consumers that asked for it while it was going; they get a new way when
    /// it is gone, or keep it if the removal is refused. `suspect` as in `Present`.
    Evicting {
        why: Why,
        since: u64,
        digest: String,
        wanted: BTreeSet<JobId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suspect: Option<String>,
    },
    /// The last consumer left; the build or copy job was asked to stop. No new way starts for this copy until the
    /// job's end event comes. `expect`: the digest a copy must have; `made`: the digest a commit reported meanwhile.
    Stopping {
        job: JobId,
        wanted: BTreeSet<JobId>,
        expect: Option<String>,
        made: Option<String>,
    },
    /// Not here any more. Terminal for this life; a new want starts a new one.
    Gone { why: GoneWhy, at: u64 },
}

/// Why a copy is gone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GoneWhy {
    /// The runner's guard removed it.
    Evicted(Why),
    /// Its build ended without a commit.
    BuildFailed { job: JobId, verdict: String },
    /// Its copy ended without the artifact.
    CopyFailed { job: JobId, why: CopyFailure },
    /// The digest here is not the one it must be.
    DigestMismatch { want: String, got: String },
    /// The runner's inventory at hello did not list it.
    NotHeldAtHello,
    /// Its runner was removed.
    RunnerRemoved,
    /// Every consumer ended before it was made.
    Unwanted,
}

/// Why a copy job ended without the artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyFailure {
    SourceGone,
    LinkLost,
    /// A runner found a live maker of the same stream or copy (`copy-busy`): the source is there; the copy waits in
    /// [`CopyState::Busy`] for `item-free`. Never read as a gone source. `item` is what the runner waits on, `runner` its
    /// machine.
    Busy {
        item: String,
        runner: String,
    },
    TargetDiskFull,
    LoadFailed(String),
    Stopped,
}

/// One fact about a copy: a consumer's want, a job's start or end, a runner's frame, a hub restart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    Want {
        consumer: JobId,
    },
    Unwant {
        consumer: JobId,
    },
    BuildStarted {
        job: JobId,
    },
    /// The build job ended (its verdict: passed or not). What it made came in `Committed` before.
    BuildEnded {
        job: JobId,
        passed: bool,
    },
    /// A copy job started from `from`, whose copy has `digest`.
    CopyStarted {
        job: JobId,
        from: String,
        total: u64,
        digest: String,
    },
    CopyProgress {
        job: JobId,
        offset: u64,
    },
    /// The copy job ended: the digest the target computed, or why not.
    CopyEnded {
        job: JobId,
        result: Result<String, CopyFailure>,
    },
    /// The runner committed the artifact (its `committed` frame).
    Committed {
        built: Built,
    },
    /// The runner's inventory at hello lists it, with this digest.
    Held {
        digest: String,
    },
    /// The runner's inventory at hello does not list it.
    NotHeld,
    /// The runner's guard plans to remove it (its `evicting` frame).
    EvictPlanned {
        why: Why,
    },
    /// The runner's guard kept it at removal (a pin came, or podman said the image is in use).
    EvictRefused {
        why: String,
    },
    /// The runner's guard removed it.
    Evicted {
        why: Why,
    },
    /// A copy from here gave the digest `got`, not this copy's own (the hub checked it at the target).
    SourceMismatch {
        got: String,
    },
    RunnerRemoved,
    /// The runner that a `Busy` copy waits on has its item free (its `item-free` frame): made, ended or released.
    ItemFree {
        item: String,
    },
    /// The runner that a `Busy` copy waits on lost its link (or the hub restarted): no `item-free` will come.
    BusyLost,
    Restart,
}

/// What the queue does after the store kept a change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Ask this build or copy job to stop.
    StopJob(JobId),
    /// These held consumers look at their inputs again (a copy became present, or went).
    Wake(BTreeSet<JobId>),
    /// The runner of this copy hears its pins again.
    SendPins(String),
    /// The artifact's row takes this build as its anchor (its first passed build).
    Anchor(Built),
}

/// What a hub restart does to a copy (spec §12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartStep {
    /// The row stays as it is; the next tick or the runner's next frame moves it.
    Keep,
    /// The row waits on this job: the job store's restart story decides it, and its end event ends the row.
    CheckJob(JobId),
    /// The row waits on a runner's `item-free`, which no store keeps: the host ends it with [`Event::BusyLost`].
    EndBusy,
}

impl CopyState {
    /// Whether the copy's life is over.
    pub fn terminal(&self) -> bool {
        matches!(self, CopyState::Gone { .. })
    }

    /// The consumers that wait on this copy.
    pub fn consumers(&self) -> BTreeSet<JobId> {
        match self {
            CopyState::Wanted { by }
            | CopyState::Building { by, .. }
            | CopyState::Copying { by, .. }
            | CopyState::Busy { by, .. } => by.clone(),
            CopyState::Evicting { wanted, .. } | CopyState::Stopping { wanted, .. } => {
                wanted.clone()
            }
            CopyState::Present { .. } | CopyState::Gone { .. } => BTreeSet::new(),
        }
    }

    /// The build or copy job this copy waits on, if any.
    pub fn job(&self) -> Option<&str> {
        match self {
            CopyState::Building { job, .. }
            | CopyState::Copying { job, .. }
            | CopyState::Stopping { job, .. } => Some(job),
            _ => None,
        }
    }

    /// The content digest of a present copy.
    pub fn digest(&self) -> Option<&str> {
        match self {
            CopyState::Present { digest, .. } => Some(digest),
            _ => None,
        }
    }

    /// Whether a copy from here gave another digest than this copy's own (it is no source).
    pub fn suspect(&self) -> bool {
        matches!(
            self,
            CopyState::Present {
                suspect: Some(_),
                ..
            } | CopyState::Evicting {
                suspect: Some(_),
                ..
            }
        )
    }

    /// The state's name, as `jobs why` and the logs show it.
    pub fn name(&self) -> &'static str {
        match self {
            CopyState::Wanted { .. } => "wanted",
            CopyState::Building { .. } => "building",
            CopyState::Copying { .. } => "copying",
            CopyState::Busy { .. } => "busy",
            CopyState::Present { .. } => "present",
            CopyState::Evicting { .. } => "evicting",
            CopyState::Stopping { .. } => "stopping",
            CopyState::Gone { .. } => "gone",
        }
    }
}

/// The state a copy with no row starts from: gone, at no time (a want, a hello's listing or a commit starts its life).
pub fn absent() -> CopyState {
    CopyState::Gone {
        why: GoneWhy::Unwanted,
        at: 0,
    }
}

/// The next state of copy S on MACHINE after event E, and what the queue does then. A: the artifact's row. Refused
/// (nothing changes) when the table (spec §5.4) has no row for the pair.
pub fn transition(
    s: &CopyState,
    e: &Event,
    a: &ArtifactRow,
    machine: &str,
    now: u64,
) -> villa::Result<(CopyState, Vec<Effect>)> {
    use CopyState as S;
    let refused = || {
        Err(villa::Error::refused(format!(
            "the copy on {machine} is {}: {e:?} does not apply",
            s.name()
        )))
    };
    let gone = |why: GoneWhy| S::Gone { why, at: now };
    let present = |digest: &str| S::Present {
        since: now,
        verified: now,
        digest: digest.to_string(),
        suspect: None,
    };
    // the mark stays while the content does: new content clears it
    let keep_mark = |have: &str, digest: &str, suspect: &Option<String>| {
        if have == digest {
            suspect.clone()
        } else {
            None
        }
    };
    // a copy that settles (present or gone) wakes the consumers that waited on it
    let wake = |by: &BTreeSet<JobId>| -> Vec<Effect> {
        if by.is_empty() {
            vec![]
        } else {
            vec![Effect::Wake(by.clone())]
        }
    };
    // the artifact's first passed build is its anchor
    let anchor = |b: &Built| -> Vec<Effect> {
        if a.digest.is_none() {
            vec![Effect::Anchor(b.clone())]
        } else {
            vec![]
        }
    };
    let with = |by: &BTreeSet<JobId>, c: &str, add: bool| -> BTreeSet<JobId> {
        let mut by = by.clone();
        if add {
            by.insert(c.to_string());
        } else {
            by.remove(c);
        }
        by
    };
    if *e == Event::Restart {
        return Ok((s.clone(), vec![]));
    }
    if *e == Event::RunnerRemoved {
        if s.terminal() {
            return refused();
        }
        let mut fx: Vec<Effect> = s
            .job()
            .map(|j| Effect::StopJob(j.into()))
            .into_iter()
            .collect();
        fx.extend(wake(&s.consumers()));
        return Ok((gone(GoneWhy::RunnerRemoved), fx));
    }
    Ok(match (s, e) {
        // ---- wanted: no way yet
        (S::Wanted { by }, Event::Want { consumer }) => (
            S::Wanted {
                by: with(by, consumer, true),
            },
            vec![],
        ),
        (S::Wanted { by }, Event::Unwant { consumer }) => {
            let left = with(by, consumer, false);
            if left.is_empty() {
                (gone(GoneWhy::Unwanted), wake(by))
            } else {
                (S::Wanted { by: left }, vec![])
            }
        }
        (S::Wanted { by }, Event::BuildStarted { job }) => (
            S::Building {
                job: job.clone(),
                by: by.clone(),
            },
            vec![],
        ),
        (
            S::Wanted { by },
            Event::CopyStarted {
                job,
                from,
                total,
                digest,
            },
        ) => (
            S::Copying {
                job: job.clone(),
                from: from.clone(),
                offset: 0,
                total: *total,
                digest: digest.clone(),
                by: by.clone(),
            },
            vec![],
        ),
        (S::Wanted { by }, Event::Held { digest }) => (present(digest), wake(by)),
        (S::Wanted { by }, Event::Committed { built }) => {
            let mut fx = wake(by);
            fx.extend(anchor(built));
            (present(&built.digest), fx)
        }
        (S::Wanted { .. }, Event::NotHeld) => (s.clone(), vec![]),
        // ---- building: its job makes it here
        (S::Building { job, by }, Event::Want { consumer }) => (
            S::Building {
                job: job.clone(),
                by: with(by, consumer, true),
            },
            vec![],
        ),
        (S::Building { job, by }, Event::Unwant { consumer }) => {
            let left = with(by, consumer, false);
            if left.is_empty() {
                (
                    S::Stopping {
                        job: job.clone(),
                        wanted: BTreeSet::new(),
                        expect: None,
                        made: None,
                    },
                    vec![Effect::StopJob(job.clone())],
                )
            } else {
                (
                    S::Building {
                        job: job.clone(),
                        by: left,
                    },
                    vec![],
                )
            }
        }
        (S::Building { .. }, Event::NotHeld) => (s.clone(), vec![]),
        (S::Building { job, by }, Event::BuildEnded { job: j, passed }) if j == job => {
            // a commit comes before the end on the same link: a build that ends here made nothing
            let verdict = if *passed {
                "passed with no commit"
            } else {
                "failed"
            };
            (
                gone(GoneWhy::BuildFailed {
                    job: job.clone(),
                    verdict: verdict.into(),
                }),
                wake(by),
            )
        }
        (S::Building { by, .. }, Event::Held { digest }) => (present(digest), wake(by)),
        (S::Building { by, .. }, Event::Committed { built }) => {
            let mut fx = wake(by);
            fx.extend(anchor(built));
            (present(&built.digest), fx)
        }
        // ---- copying: its job brings it here from another machine
        (
            S::Copying {
                job,
                from,
                offset,
                total,
                digest,
                by,
            },
            Event::Want { consumer } | Event::Unwant { consumer },
        ) => {
            let add = matches!(e, Event::Want { .. });
            let left = with(by, consumer, add);
            if left.is_empty() {
                (
                    S::Stopping {
                        job: job.clone(),
                        wanted: BTreeSet::new(),
                        expect: Some(digest.clone()),
                        made: None,
                    },
                    vec![Effect::StopJob(job.clone())],
                )
            } else {
                (
                    S::Copying {
                        job: job.clone(),
                        from: from.clone(),
                        offset: *offset,
                        total: *total,
                        digest: digest.clone(),
                        by: left,
                    },
                    vec![],
                )
            }
        }
        (S::Copying { .. }, Event::NotHeld) => (s.clone(), vec![]),
        (
            S::Copying {
                job,
                from,
                total,
                digest,
                by,
                ..
            },
            Event::CopyProgress { job: j, offset },
        ) if j == job => (
            S::Copying {
                job: job.clone(),
                from: from.clone(),
                offset: *offset,
                total: *total,
                digest: digest.clone(),
                by: by.clone(),
            },
            vec![],
        ),
        (
            S::Copying {
                job, digest, by, ..
            },
            Event::CopyEnded { job: j, result },
        ) if j == job => {
            // a runner found a live maker of the same item: the consumers keep waiting, and the runner's `item-free` asks
            // again (one event, no timer)
            if let Err(CopyFailure::Busy { item, runner }) = result {
                return Ok((
                    S::Busy {
                        job: job.clone(),
                        item: item.clone(),
                        runner: runner.clone(),
                        by: by.clone(),
                    },
                    vec![],
                ));
            }
            let next = match result {
                Ok(got) if got == digest => present(got),
                Ok(got) => gone(GoneWhy::DigestMismatch {
                    want: digest.clone(),
                    got: got.clone(),
                }),
                Err(why) => gone(GoneWhy::CopyFailed {
                    job: job.clone(),
                    why: why.clone(),
                }),
            };
            (next, wake(by))
        }
        // the target committed the copy itself: its job ends on its own
        (
            S::Copying {
                job, digest, by, ..
            },
            Event::Committed { built },
        ) => {
            if built.digest == *digest {
                (present(digest), wake(by))
            } else {
                let mut fx = vec![Effect::StopJob(job.clone())];
                fx.extend(wake(by));
                (
                    gone(GoneWhy::DigestMismatch {
                        want: digest.clone(),
                        got: built.digest.clone(),
                    }),
                    fx,
                )
            }
        }
        // the target had it already (its hello says so): the copy is not needed
        (S::Copying { job, by, .. }, Event::Held { digest }) => {
            let mut fx = vec![Effect::StopJob(job.clone())];
            fx.extend(wake(by));
            (present(digest), fx)
        }
        // ---- busy: a runner found a live maker of ITEM; its `item-free` is the one event that asks again
        (
            S::Busy {
                job,
                item,
                runner,
                by,
            },
            Event::Want { consumer } | Event::Unwant { consumer },
        ) => {
            let add = matches!(e, Event::Want { .. });
            let left = with(by, consumer, add);
            if left.is_empty() {
                (gone(GoneWhy::Unwanted), wake(by))
            } else {
                (
                    S::Busy {
                        job: job.clone(),
                        item: item.clone(),
                        runner: runner.clone(),
                        by: left,
                    },
                    vec![],
                )
            }
        }
        (S::Busy { by, item, .. }, Event::ItemFree { item: free }) if free == item => {
            (S::Wanted { by: by.clone() }, wake(by))
        }
        (S::Busy { job, by, .. }, Event::BusyLost) => (
            gone(GoneWhy::CopyFailed {
                job: job.clone(),
                why: CopyFailure::LinkLost,
            }),
            wake(by),
        ),
        (S::Busy { .. }, Event::NotHeld) => (s.clone(), vec![]),
        (S::Busy { by, .. }, Event::Held { digest }) => (present(digest), wake(by)),
        (S::Busy { by, .. }, Event::Committed { built }) => {
            let mut fx = wake(by);
            fx.extend(anchor(built));
            (present(&built.digest), fx)
        }
        // ---- present: the runner's word is the truth; a listing or a commit with another digest is its new content
        (S::Present { .. }, Event::Want { .. } | Event::Unwant { .. }) => {
            (s.clone(), vec![Effect::SendPins(machine.into())])
        }
        (
            S::Present {
                since,
                digest: have,
                suspect,
                ..
            },
            Event::Held { digest },
        ) => {
            let since = if have == digest { *since } else { now };
            (
                S::Present {
                    since,
                    verified: now,
                    digest: digest.clone(),
                    suspect: keep_mark(have, digest, suspect),
                },
                vec![],
            )
        }
        (
            S::Present {
                since,
                digest: have,
                suspect,
                ..
            },
            Event::Committed { built },
        ) => {
            let since = if *have == built.digest { *since } else { now };
            (
                S::Present {
                    since,
                    verified: now,
                    digest: built.digest.clone(),
                    suspect: keep_mark(have, &built.digest, suspect),
                },
                anchor(built),
            )
        }
        (
            S::Present {
                since,
                verified,
                digest,
                ..
            },
            Event::SourceMismatch { got },
        ) => (
            S::Present {
                since: *since,
                verified: *verified,
                digest: digest.clone(),
                suspect: Some(got.clone()),
            },
            vec![],
        ),
        (
            S::Present {
                since,
                digest,
                suspect,
                ..
            },
            Event::EvictPlanned { why },
        ) => (
            S::Evicting {
                why: why.clone(),
                since: *since,
                digest: digest.clone(),
                wanted: BTreeSet::new(),
                suspect: suspect.clone(),
            },
            vec![],
        ),
        (S::Present { .. }, Event::NotHeld) => (gone(GoneWhy::NotHeldAtHello), vec![]),
        (S::Present { .. }, Event::Evicted { why }) => {
            (gone(GoneWhy::Evicted(why.clone())), vec![])
        }
        // ---- evicting: the guard planned it; a want is kept and pinned
        (
            S::Evicting {
                why,
                since,
                digest,
                wanted,
                suspect,
            },
            Event::Want { consumer } | Event::Unwant { consumer },
        ) => {
            let add = matches!(e, Event::Want { .. });
            let fx = if add {
                vec![Effect::SendPins(machine.into())]
            } else {
                vec![]
            };
            (
                S::Evicting {
                    why: why.clone(),
                    since: *since,
                    digest: digest.clone(),
                    wanted: with(wanted, consumer, add),
                    suspect: suspect.clone(),
                },
                fx,
            )
        }
        (S::Evicting { .. }, Event::EvictPlanned { .. }) => (s.clone(), vec![]),
        (
            S::Evicting {
                why,
                since,
                digest,
                wanted,
                ..
            },
            Event::SourceMismatch { got },
        ) => (
            S::Evicting {
                why: why.clone(),
                since: *since,
                digest: digest.clone(),
                wanted: wanted.clone(),
                suspect: Some(got.clone()),
            },
            vec![],
        ),
        (
            S::Evicting {
                since,
                digest,
                wanted,
                suspect,
                ..
            },
            Event::EvictRefused { .. },
        ) => (
            S::Present {
                since: *since,
                verified: now,
                digest: digest.clone(),
                suspect: suspect.clone(),
            },
            wake(wanted),
        ),
        (
            S::Evicting {
                since,
                digest: have,
                wanted,
                suspect,
                ..
            },
            Event::Held { digest },
        ) => (
            S::Present {
                since: if have == digest { *since } else { now },
                verified: now,
                digest: digest.clone(),
                suspect: keep_mark(have, digest, suspect),
            },
            wake(wanted),
        ),
        (S::Evicting { wanted, .. }, Event::Evicted { why }) => {
            (gone(GoneWhy::Evicted(why.clone())), wake(wanted))
        }
        (S::Evicting { why, wanted, .. }, Event::NotHeld) => {
            (gone(GoneWhy::Evicted(why.clone())), wake(wanted))
        }
        // ---- stopping: its job was asked to stop; only its end ends the row
        (
            S::Stopping {
                job,
                wanted,
                expect,
                made,
            },
            Event::Want { consumer } | Event::Unwant { consumer },
        ) => (
            S::Stopping {
                job: job.clone(),
                wanted: with(wanted, consumer, matches!(e, Event::Want { .. })),
                expect: expect.clone(),
                made: made.clone(),
            },
            vec![],
        ),
        (S::Stopping { .. }, Event::NotHeld) => (s.clone(), vec![]),
        (S::Stopping { job, .. }, Event::CopyProgress { job: j, .. }) if j == job => {
            (s.clone(), vec![])
        }
        (
            S::Stopping {
                job,
                wanted,
                expect,
                ..
            },
            Event::Committed { built },
        ) => (
            S::Stopping {
                job: job.clone(),
                wanted: wanted.clone(),
                expect: expect.clone(),
                made: Some(built.digest.clone()),
            },
            anchor(built),
        ),
        (
            S::Stopping {
                job,
                wanted,
                expect,
                ..
            },
            Event::Held { digest },
        ) => (
            S::Stopping {
                job: job.clone(),
                wanted: wanted.clone(),
                expect: expect.clone(),
                made: Some(digest.clone()),
            },
            vec![],
        ),
        (
            S::Stopping {
                job, wanted, made, ..
            },
            Event::BuildEnded { job: j, passed },
        ) if j == job => {
            let next = match made {
                Some(d) if *passed => present(d),
                _ => gone(GoneWhy::Unwanted),
            };
            (next, wake(wanted))
        }
        (
            S::Stopping {
                job,
                wanted,
                expect,
                ..
            },
            Event::CopyEnded { job: j, result },
        ) if j == job => {
            let next = match (result, expect) {
                (Ok(got), Some(want)) if got == want => present(got),
                (Ok(got), Some(want)) => gone(GoneWhy::DigestMismatch {
                    want: want.clone(),
                    got: got.clone(),
                }),
                _ => gone(GoneWhy::Unwanted),
            };
            (next, wake(wanted))
        }
        // ---- gone: a want, a listing or a commit starts a new life
        (S::Gone { .. }, Event::Want { consumer }) => (
            S::Wanted {
                by: [consumer.clone()].into(),
            },
            vec![],
        ),
        (S::Gone { .. }, Event::Held { digest }) => (present(digest), vec![]),
        (S::Gone { .. }, Event::Committed { built }) => (present(&built.digest), anchor(built)),
        (S::Gone { .. }, Event::Unwant { .. } | Event::NotHeld) => (s.clone(), vec![]),
        _ => return refused(),
    })
}

/// What a hub restart does to copy S (spec §12): a copy that waits on a job waits on the job store's restart story of
/// that job (its end event ends the row); every other copy stays as it is.
pub fn on_restart(s: &CopyState) -> RestartStep {
    if matches!(s, CopyState::Busy { .. }) {
        return RestartStep::EndBusy;
    }
    match s.job() {
        Some(j) => RestartStep::CheckJob(j.to_string()),
        None => RestartStep::Keep,
    }
}
