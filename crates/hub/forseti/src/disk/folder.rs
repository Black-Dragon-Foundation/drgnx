//! The life of one pool output folder: what it holds, who has it and what is being done to it (the output-folder review,
//! docs/specs/drgnx/2026-12-19-output-folder-life-review.md, 6.1 to 6.6). Pure: the runner's register stores a [`Folder`]
//! in the folder's entry and calls [`transition`] to change it; nothing else writes it. It names no tool and no stage.
//!
//! ```text
//! Free --lend--> Lent --release(evidence)--> Free{Built}
//!   |             +----release(none)-------> Free{Unknown(NoEvidence)}
//!   |             +----unfinished----------> Free{Unknown(NotFinished)}
//!   +--prune-begin--> Changing(Prune) --end--> Free{Built}  |  --failed--> Free{Unknown(Interrupted(Prune))}
//!   +--settle-begin--> Settling --end--> Free{content as it was}   (a restart leaves it Settling: the walk is owed)
//!   +--merge-begin--> Changing(Merge) --end--> Free{Built or Unknown(NoEvidence)}
//!                                       --failed--> Free{Unknown(Interrupted(Merge))}   (the host trashes the folder)
//! ```
//!
//! The kernel's locks (`hold`, `seed`) say who is alive; this record says what the content is and what change is in
//! progress. A content claim (`Built`) is made only by an event that carries the evidence that the job wrote in the folder.
//! There is no trim: only whole folders go, by the disk plan.

use serde::{Deserialize, Serialize};

use crate::outputs::TrimDecl;

/// A change that rewrites files of a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Prune,
    Merge,
}

/// Why the content is not known to be a build of a source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// The job did not end well (an eviction, a cancel, an infra end).
    NotFinished,
    /// The runner stopped while a job held the folder.
    Crashed,
    /// The job ended and wrote nothing in the folder.
    NoEvidence,
    /// A prune or a merge did not end.
    Interrupted(Op),
    /// The source record the entry names is missing or unreadable.
    SourceLost,
    /// No record of it (a folder from before the record, or one made by a copy of nothing).
    Unrecorded,
}

impl Why {
    /// The reason in words, for `jobs why` and the lend fact.
    pub fn text(&self) -> &'static str {
        match self {
            Why::NotFinished => "the job that built in it did not end",
            Why::Crashed => "the runner stopped while a job held it",
            Why::NoEvidence => "the job wrote nothing in it",
            Why::Interrupted(Op::Prune) => "a removal of unused units did not end",
            Why::Interrupted(Op::Merge) => "a merge of a layer did not end",
            Why::SourceLost => "the record of its source is lost",
            Why::Unrecorded => "no record of what it holds",
        }
    }
}

/// What a folder holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// Nothing: a new folder that no job wrote in.
    Empty,
    /// A job built in it from a source tree; the digest names the source record (the manifest and the times), an
    /// immutable value the runner keeps beside the register.
    Built { source: String },
    /// Something is in it, and no source is known.
    Unknown { why: Why },
}

impl Content {
    /// The source record that the folder was built from: only `Built` has one. The one test of "warm".
    pub fn source(&self) -> Option<&str> {
        match self {
            Content::Built { source } => Some(source),
            _ => None,
        }
    }
}

/// What is being done to the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// No one: a job may take it, a pass may plan it.
    Free,
    /// A job writes in it.
    Lent,
    /// Files change under the runner's hand.
    Changing(Op),
    /// A job ended in it and its files are owed their write bits (a tool may copy a read-only input): the walk runs after
    /// the job's result is sent, and the folder is lent to no job until it ends.
    Settling,
}

/// The stage that last borrowed the folder, and what it keeps of it: the claim that makes the folder that stage's own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub stage: String,
    pub share: String,
    pub worktree: String,
}

/// The record of one folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub phase: Phase,
    pub content: Content,
    pub owner: Owner,
    /// The output's prune rule (and the order of the old trim), as the lend recorded it.
    pub trim: TrimDecl,
}

impl Folder {
    /// A folder no one has built in or claimed.
    pub fn new() -> Folder {
        Folder {
            phase: Phase::Free,
            content: Content::Empty,
            owner: Owner::default(),
            trim: TrimDecl::default(),
        }
    }

    /// A folder with no record: something may be in it, and nothing says what.
    pub fn unrecorded() -> Folder {
        Folder {
            content: Content::Unknown {
                why: Why::Unrecorded,
            },
            ..Folder::new()
        }
    }

    /// A pass may plan the folder for removal: no job and no change holds it.
    pub fn plannable(&self) -> bool {
        self.phase == Phase::Free
    }
}

impl Default for Folder {
    fn default() -> Folder {
        Folder::new()
    }
}

/// What happens to a folder.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A job of OWNER takes it to write in it (the record of the source is unknown until the job ends well).
    Lend {
        owner: Owner,
        trim: TrimDecl,
    },
    /// The job ended (pass or red) on WORKTREE; SOURCE names the record of the tree it built from when the folder holds
    /// evidence that it wrote there, else none.
    Release {
        worktree: String,
        source: Option<String>,
    },
    /// The job did not end well.
    Unfinished {
        worktree: String,
    },
    PruneBegin,
    PruneEnd,
    PruneFailed,
    MergeBegin,
    /// The layer is in the folder; SOURCE as in `Release`.
    MergeEnd {
        worktree: String,
        source: Option<String>,
    },
    MergeFailed,
    /// The folder is free and its files are owed their write bits.
    SettleBegin,
    /// The walk ended: the content is as it was, and a job may take the folder.
    SettleEnd,
    /// A pass names the folder for removal: refused unless it is free.
    Plan,
    /// The source record the entry names is gone or unreadable.
    SourceLost,
    /// The runner started again; HOLD_LIVE: a `job-exec` of the runner still holds the folder.
    Restart {
        hold_live: bool,
    },
}

/// The folder after event E. An exit the diagram has not is refused, with the phase and the event named.
pub fn transition(f: &Folder, e: &Event) -> villa::Result<Folder> {
    let refuse = || {
        villa::Error::refused(format!(
            "a {} folder cannot take {}",
            phase_word(f.phase),
            event_word(e)
        ))
    };
    let mut n = f.clone();
    let unknown = |why| Content::Unknown { why };
    match (f.phase, e) {
        (Phase::Free, Event::Lend { owner, trim }) => {
            n.phase = Phase::Lent;
            n.owner = owner.clone();
            n.trim = trim.clone();
        }
        (Phase::Lent, Event::Release { worktree, source }) => {
            n.phase = Phase::Free;
            n.owner.worktree = worktree.clone();
            n.content = match source {
                Some(source) => Content::Built {
                    source: source.clone(),
                },
                None => unknown(Why::NoEvidence),
            };
        }
        (Phase::Lent, Event::Unfinished { worktree }) => {
            n.phase = Phase::Free;
            n.owner.worktree = worktree.clone();
            n.content = unknown(Why::NotFinished);
        }
        (Phase::Free, Event::PruneBegin) => n.phase = Phase::Changing(Op::Prune),
        (Phase::Changing(Op::Prune), Event::PruneEnd) => n.phase = Phase::Free,
        (Phase::Changing(Op::Prune), Event::PruneFailed) => {
            n.phase = Phase::Free;
            n.content = unknown(Why::Interrupted(Op::Prune));
        }
        (Phase::Free, Event::MergeBegin) => n.phase = Phase::Changing(Op::Merge),
        (Phase::Changing(Op::Merge), Event::MergeEnd { worktree, source }) => {
            n.phase = Phase::Free;
            n.owner.worktree = worktree.clone();
            n.content = match source {
                Some(source) => Content::Built {
                    source: source.clone(),
                },
                None => unknown(Why::NoEvidence),
            };
        }
        (Phase::Changing(Op::Merge), Event::MergeFailed) => {
            n.phase = Phase::Free;
            n.content = unknown(Why::Interrupted(Op::Merge));
        }
        (Phase::Free, Event::SettleBegin) => n.phase = Phase::Settling,
        (Phase::Settling, Event::SettleEnd) => n.phase = Phase::Free,
        (Phase::Free, Event::Plan) => {}
        (_, Event::SourceLost) => {
            if matches!(f.content, Content::Built { .. }) {
                n.content = unknown(Why::SourceLost);
            }
        }
        // 6.6: a lent folder no job holds crashed; one a job-exec holds stays lent; a change that did not end is interrupted
        (Phase::Lent, Event::Restart { hold_live: true }) => {}
        (Phase::Lent, Event::Restart { hold_live: false }) => {
            n.phase = Phase::Free;
            n.content = unknown(Why::Crashed);
        }
        (Phase::Changing(op), Event::Restart { .. }) => {
            n.phase = Phase::Free;
            n.content = unknown(Why::Interrupted(op));
        }
        // a walk that did not end is owed still: it changes modes only, so the content is as it was
        (Phase::Settling, Event::Restart { .. }) => {}
        (Phase::Free, Event::Restart { .. }) => {}
        _ => return Err(refuse()),
    }
    Ok(n)
}

fn phase_word(p: Phase) -> &'static str {
    match p {
        Phase::Free => "free",
        Phase::Lent => "lent",
        Phase::Changing(Op::Prune) => "pruning",
        Phase::Changing(Op::Merge) => "merging",
        Phase::Settling => "settling",
    }
}

fn event_word(e: &Event) -> &'static str {
    match e {
        Event::Lend { .. } => "lend",
        Event::Release { .. } => "release",
        Event::Unfinished { .. } => "unfinished",
        Event::PruneBegin => "prune-begin",
        Event::PruneEnd => "prune-end",
        Event::PruneFailed => "prune-failed",
        Event::MergeBegin => "merge-begin",
        Event::MergeEnd { .. } => "merge-end",
        Event::MergeFailed => "merge-failed",
        Event::SettleBegin => "settle-begin",
        Event::SettleEnd => "settle-end",
        Event::Plan => "plan",
        Event::SourceLost => "source-lost",
        Event::Restart { .. } => "restart",
    }
}
