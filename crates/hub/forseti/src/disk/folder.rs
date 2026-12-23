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
//!   +--layer-open--> Shared (layers: open, closed) --layer-close--> Shared
//!                    Shared, none open, a good one closed --merge-begin(newest good)--> Changing(Merge)
//!                         --merge-step(the chain's bottom layer)--> Changing(Merge), that layer gone
//!                         --end--> Settling{Built or Unknown(NoEvidence)}, layers gone
//!                         --failed--> Free{Unknown(Interrupted(Merge))}   (the host trashes the folder)
//!                         --restart--> Changing(Merge) as it was   (the merge resumes from the record)
//!                    Shared, none open, none good --layers-dropped--> Free{content as it was}
//!                    Shared with a good layer closed takes no new layer that does not stack (merge-waiting); a layer
//!                    that stacks on the newest good one (`over`: a writer while the chain is under its bound, a
//!                    read-only view) is taken unless a writer waits for the merge (`writer-waits`, ended by
//!                    merge-begin and by a restart); the merge waits for every open layer
//! ```
//!
//! The chain of a closed layer is that layer and, through `over`, the layers under it, to one over the folder's files
//! alone. A merge moves the chain of the newest good layer into the folder from the bottom, one `merge-step` a layer.
//!
//! The kernel's locks (`hold`, `seed`) say who is alive; this record says what the content is and what change is in
//! progress. A content claim (`Built`) is made only by an event that carries the evidence that the job wrote in the folder.
//! There is no trim: only whole folders go, by the disk plan.

use serde::{Deserialize, Serialize};

use crate::outputs::TrimDecl;
use crate::settle::MergeRates;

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
    /// The machine started again (its boot id changed) while files of the folder were not known durable: a file written
    /// before the reboot may be empty or short.
    Reboot,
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
            Why::Reboot => "the machine started again before its files were known durable",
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
    /// Jobs run in layers over it (an overlay file system): the folder's files change only by a merge (10.1 of the review).
    Shared,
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

/// How one layer over a folder stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayerState {
    /// A job runs over the folder in it; OWNER is the stage, share and worktree of that job. OVER: the closed good layer a
    /// read-only view stacks on (P6 B: the view sees that layer over the folder's files, before its merge); none for a job
    /// over the folder's files alone.
    Open {
        owner: Owner,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        over: Option<String>,
    },
    /// The job's result is sent; nothing of it is merged yet. GOOD: the job ended well and wrote something (the evidence
    /// rule); SOURCE names the record of the tree it built from, when GOOD. OVER: the layer it stacked on, kept from its
    /// open state (the chain). ENTRIES: the entries of its upper, as its release counted them (a merge's cost).
    Closed {
        source: Option<String>,
        good: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        over: Option<String>,
        #[serde(default)]
        entries: u64,
    },
}

/// One layer over a folder: ID is its name under the folder (`l1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerRec {
    pub id: String,
    pub state: LayerState,
}

/// The record of one folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub phase: Phase,
    pub content: Content,
    pub owner: Owner,
    /// The output's prune rule (and the order of the old trim), as the lend recorded it.
    pub trim: TrimDecl,
    /// The layers over the folder, empty unless it is `Shared` or being merged: the open ones in the order they began, the
    /// closed ones after them in the order they closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<LayerRec>,
    /// A writer of the folder's stage waits for the merge (P6 B, writers first): no new view stacks on the folder, so the
    /// merge starts when the views that are open end. The merge's end (or its failure) and a restart clear it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub writer_waits: bool,
    /// The newest layer of the chain that the merge moves, while it is `Changing(Merge)`: a merge that yielded or that a
    /// restart found goes on from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<String>,
    /// What the folder's merges cost by kind of call (the settle scheduler's cost order), written at each `MergeEnd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rates: Option<MergeRates>,
    /// What of the folder is known durable: written to the disk by a sync that the record saw (docs/develop/sleipnir.md,
    /// "Known durable"). After a reboot a folder that holds anything not covered goes.
    #[serde(default)]
    pub durable: Durable,
    /// The count of the changes of the folder's own files (a release, each start of a merge and its end, a prune): a sync
    /// covers them only when no change came between its look and its record.
    #[serde(default)]
    pub changes: u64,
}

/// What of a folder a sync covered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durable {
    /// The folder's own files (its data, under the layers).
    #[serde(default)]
    pub data: bool,
    /// The closed layers whose files are on the disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
}

impl Folder {
    /// A folder no one has built in or claimed.
    pub fn new() -> Folder {
        Folder {
            phase: Phase::Free,
            content: Content::Empty,
            owner: Owner::default(),
            trim: TrimDecl::default(),
            layers: vec![],
            writer_waits: false,
            merge: None,
            rates: None,
            durable: Durable::default(),
            changes: 0,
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

    /// The folder has a good layer closed: it takes no new layer until that layer is merged (10.2, "a waiting merge is never
    /// starved"). The host names the wait `MergeWaiting`.
    pub fn merge_waiting(&self) -> bool {
        self.phase == Phase::Shared && self.newest_good().is_some()
    }

    /// The newest good layer by close order: the one a merge takes.
    pub fn newest_good(&self) -> Option<&LayerRec> {
        self.layers
            .iter()
            .rev()
            .find(|l| matches!(l.state, LayerState::Closed { good: true, .. }))
    }

    /// The closed layer a new read-only view stacks on (P6 B): the newest good one while the folder waits for its merge and
    /// no writer waits for it. None: a view reads the folder's files alone, or (a writer waits) takes another folder.
    pub fn view_stack(&self) -> Option<&LayerRec> {
        if self.writer_waits {
            return None;
        }
        self.merge_waiting().then(|| self.newest_good()).flatten()
    }

    /// The chain of layer ID, bottom first: the layers it stacks on through `over`, then itself. A name the record does
    /// not hold ends the chain there (the layers under it were merged).
    pub fn chain(&self, id: &str) -> Vec<String> {
        let mut out = vec![];
        let mut at = Some(id.to_string());
        while let Some(name) = at.take() {
            let Some(l) = self.layers.iter().find(|l| l.id == name) else {
                break;
            };
            // a loop in the record cannot be made by `transition` (a layer stacks only on one that is closed already)
            if out.contains(&name) {
                break;
            }
            at = match &l.state {
                LayerState::Open { over, .. } | LayerState::Closed { over, .. } => over.clone(),
            };
            out.push(name);
        }
        out.reverse();
        out
    }

    /// What the restart that made AFTER of this folder dropped from it, in words: its content with the reason, and each layer
    /// that left the record or that closed because its job is gone. None: nothing.
    pub fn dropped(&self, after: &Folder) -> Option<String> {
        let mut words = vec![];
        if let Content::Unknown { why } = &after.content
            && after.content != self.content
        {
            words.push(format!("its content is not known now ({})", why.text()));
        }
        for l in &self.layers {
            let stays = after.layers.iter().find(|a| a.id == l.id);
            let why = match (&l.state, stays.map(|a| &a.state)) {
                (LayerState::Open { .. }, None | Some(LayerState::Closed { .. })) => {
                    "its job is gone"
                }
                (LayerState::Closed { good: true, .. }, None) => "no sync covered it",
                (LayerState::Closed { .. }, None) => "its job did not end well",
                (_, Some(_)) => continue,
            };
            words.push(format!("layer {} ({why})", l.id));
        }
        (!words.is_empty()).then(|| words.join(", "))
    }

    /// The good closed layers that the merge of layer TOP leaves out: they are not in its chain, and the end of the merge
    /// forgets them with what their jobs built.
    pub fn left_out(&self, top: &str) -> Vec<String> {
        let chain = self.chain(top);
        self.layers
            .iter()
            .filter(|l| matches!(l.state, LayerState::Closed { good: true, .. }))
            .filter(|l| !chain.contains(&l.id))
            .map(|l| l.id.clone())
            .collect()
    }

    /// The depth of the chain of the newest good layer (0: none).
    pub fn depth(&self) -> u32 {
        self.newest_good()
            .map_or(0, |l| self.chain(&l.id).len() as u32)
    }

    /// The entries of the chain of the newest good layer, as the releases counted them.
    pub fn chain_entries(&self) -> u64 {
        let Some(l) = self.newest_good() else {
            return 0;
        };
        self.chain(&l.id)
            .iter()
            .filter_map(|id| self.layers.iter().find(|l| l.id == *id))
            .map(|l| match l.state {
                LayerState::Closed { entries, .. } => entries,
                LayerState::Open { .. } => 0,
            })
            .sum()
    }

    /// A layer of a job is open.
    pub fn layer_open(&self) -> bool {
        self.layers
            .iter()
            .any(|l| matches!(l.state, LayerState::Open { .. }))
    }

    /// Everything the folder holds is known durable: its own files (when a change wrote any) and each closed good layer were
    /// on the disk at a sync the record saw. An open layer is a job's of this boot, whose end no reboot keeps.
    pub fn known_durable(&self) -> bool {
        // no change since the folder was made, or content that claims nothing: nothing of its own to lose
        let data = self.changes == 0
            || self.durable.data
            || matches!(self.content, Content::Unknown { .. });
        let layers = self.layers.iter().all(|l| match &l.state {
            LayerState::Closed { good: true, .. } => self.durable.layers.contains(&l.id),
            _ => true,
        });
        data && layers
    }

    /// After a reboot the folder's own files may be empty or short: a change wrote them (or moved them in from a layer that no
    /// sync covered) and no sync covered them since, whatever the record says of their content. No job may meet them.
    pub fn lost_to_reboot(&self) -> bool {
        let covered = self.changes == 0 || self.durable.data;
        let moved = self.phase == Phase::Changing(Op::Merge)
            && self.merge.as_ref().is_some_and(|top| {
                self.chain(top)
                    .iter()
                    .any(|l| !self.durable.layers.contains(l))
            });
        // a job of the old boot wrote in it to the end
        self.phase == Phase::Lent || !covered || moved
    }

    /// The folder's files went with a reboot ([`Folder::lost_to_reboot`]) and the folder is still there: no job takes it, and
    /// the guard sets it aside.
    pub fn is_lost(&self) -> bool {
        self.content == Content::Unknown { why: Why::Reboot }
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
    /// A job takes a layer ID over the folder (an overlay file system): the folder stays as it is (its owner and content too);
    /// OWNER is the job's stage, share and worktree. OVER: a read-only view stacks on that closed good layer (P6 B).
    LayerOpen {
        id: String,
        owner: Owner,
        over: Option<String>,
    },
    /// A writer of the folder's stage found it waiting for its merge and waits too: new views stack on it no more.
    WriterWaits,
    /// The job of layer ID ended; GOOD, SOURCE and ENTRIES as in `LayerState::Closed`.
    LayerClose {
        id: String,
        source: Option<String>,
        good: bool,
        entries: u64,
    },
    /// No layer is open and none is good: the layers are removed and the folder is as it was.
    LayersDropped,
    PruneBegin,
    PruneEnd,
    PruneFailed,
    /// The merge of the chain of layer ID (the newest good closed one) into the folder begins, or goes on after an
    /// interruption: from here on files move, so a sync that began before covers nothing of the folder.
    MergeBegin {
        id: String,
    },
    /// Layer ID, the bottom of the chain that the merge moves, is in the folder: it leaves the record.
    MergeStep {
        id: String,
    },
    /// The chain is in the folder, which owes its walk (`Settling`); SOURCE as in `Release`; RATES: the folder's merge rates
    /// with this merge learned.
    MergeEnd {
        worktree: String,
        source: Option<String>,
        rates: Option<MergeRates>,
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
        /// The layers (names) whose `seed` lock a `job-exec` still holds.
        live_layers: Vec<String>,
        /// The machine's boot id is not the one the register last saw: the machine started again.
        rebooted: bool,
    },
    /// A sync of the file system ended, which the host began after it read the folder at CHANGES (its change count) with
    /// the closed LAYERS: those layers are durable, and the folder's own files too when no change came since.
    Synced {
        changes: u64,
        layers: Vec<String>,
    },
}

/// A merge call starts to move files into the folder N: a change for a sync that runs now. What a sync covered of the folder's
/// own files stays covered (a rename loses none of them), and a folder that no change wrote yet has nothing uncovered.
fn merge_starts(n: &mut Folder) {
    n.durable.data |= n.changes == 0;
    n.changes += 1;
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
    // the reboot rule (docs/develop/sleipnir.md, "Known durable"): after a reboot a folder whose own files no sync covered
    // goes, whatever its phase (no job of the old boot lives)
    let rebooted = matches!(e, Event::Restart { rebooted: true, .. });
    if rebooted && f.lost_to_reboot() {
        return Ok(Folder {
            content: Content::Unknown { why: Why::Reboot },
            owner: f.owner.clone(),
            trim: f.trim.clone(),
            rates: f.rates.clone(),
            changes: f.changes + 1,
            ..Folder::new()
        });
    }
    let mut n = f.clone();
    // the covered files under a layer that no sync covered stay a build: the layer goes, with the layers over it
    if rebooted {
        let uncovered = |id: &String| {
            f.layers.iter().any(|l| {
                l.id == *id
                    && matches!(l.state, LayerState::Closed { good: true, .. })
                    && !f.durable.layers.contains(id)
            })
        };
        n.layers.retain(|l| !f.chain(&l.id).iter().any(uncovered));
    }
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
        (Phase::Free | Phase::Shared, Event::LayerOpen { id, owner, over }) => {
            match over {
                // a writer's (or a plain view's) layer waits for the merge: a waiting merge is never starved (10.2)
                None if f.merge_waiting() => {
                    return Err(villa::Error::refused(
                        "a shared folder cannot take layer-open: merge-waiting",
                    ));
                }
                // P6 B, writers first: a writer waits for the merge, so no new view stacks
                Some(_) if f.writer_waits => {
                    return Err(villa::Error::refused(
                        "a shared folder cannot take a view: a writer waits for its merge",
                    ));
                }
                // a view stacks only on a layer that is closed and good: the merge waits for it, and nothing moves it
                Some(o)
                    if !f.layers.iter().any(|l| {
                        l.id == *o && matches!(l.state, LayerState::Closed { good: true, .. })
                    }) =>
                {
                    return Err(refuse());
                }
                _ => {}
            }
            if f.layers.iter().any(|l| l.id == *id) {
                return Err(refuse());
            }
            n.phase = Phase::Shared;
            n.layers.push(LayerRec {
                id: id.clone(),
                state: LayerState::Open {
                    owner: owner.clone(),
                    over: over.clone(),
                },
            });
        }
        // P6 B: a writer of the folder's stage waits for the merge; new views stack on it no more
        (Phase::Shared, Event::WriterWaits) if f.merge_waiting() => n.writer_waits = true,
        (
            Phase::Shared,
            Event::LayerClose {
                id,
                source,
                good,
                entries,
            },
        ) => {
            let Some(at) = f
                .layers
                .iter()
                .position(|l| l.id == *id && matches!(l.state, LayerState::Open { .. }))
            else {
                return Err(refuse());
            };
            let mut l = n.layers.remove(at);
            let over = match l.state {
                LayerState::Open { over, .. } => over,
                LayerState::Closed { .. } => None,
            };
            l.state = LayerState::Closed {
                source: source.clone().filter(|_| *good),
                good: *good,
                over,
                entries: *entries,
            };
            n.layers.push(l);
        }
        (Phase::Shared, Event::MergeBegin { id }) => {
            if f.layer_open() || f.newest_good().is_none_or(|l| l.id != *id) {
                return Err(refuse());
            }
            n.phase = Phase::Changing(Op::Merge);
            n.merge = Some(id.clone());
            // the writer's wait is over: the merge runs, and its end lends the folder
            n.writer_waits = false;
            merge_starts(&mut n);
        }
        // a merge that was interrupted (a yield, an error, a restart) goes on
        (Phase::Changing(Op::Merge), Event::MergeBegin { id }) => {
            if f.merge.as_ref() != Some(id) {
                return Err(refuse());
            }
            merge_starts(&mut n);
        }
        // the bottom of the chain only, and never its top: the end records the top with the folder's new content
        (Phase::Changing(Op::Merge), Event::MergeStep { id }) => {
            let chain = f.merge.as_deref().map(|m| f.chain(m)).unwrap_or_default();
            if chain.len() < 2 || chain[0] != *id {
                return Err(refuse());
            }
            n.layers.retain(|l| l.id != *id);
        }
        (Phase::Shared, Event::LayersDropped) => {
            if f.layer_open() || f.newest_good().is_some() {
                return Err(refuse());
            }
            n.phase = Phase::Free;
            n.layers.clear();
        }
        (
            Phase::Changing(Op::Merge),
            Event::MergeEnd {
                worktree,
                source,
                rates,
            },
        ) => {
            // the layer's files keep the modes that the job's tool gave them: the walk is owed by this same record
            n.phase = Phase::Settling;
            n.layers.clear();
            n.merge = None;
            if rates.is_some() {
                n.rates = rates.clone();
            }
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
            n.layers.clear();
            n.merge = None;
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
        (
            Phase::Lent,
            Event::Restart {
                hold_live: true, ..
            },
        ) => {}
        (
            Phase::Lent,
            Event::Restart {
                hold_live: false, ..
            },
        ) => {
            n.phase = Phase::Free;
            n.content = unknown(Why::Crashed);
        }
        // a merge resumes from its record: each entry is in one place after each rename, so the next merge moves the rest
        (Phase::Changing(Op::Merge), Event::Restart { .. }) => {}
        (Phase::Changing(op), Event::Restart { .. }) => {
            n.phase = Phase::Free;
            n.layers.clear();
            n.content = unknown(Why::Interrupted(op));
        }
        // 10.3: an open layer no job-exec holds closes as not good; then no layer open and none good: the layers go and the
        // folder is as it was; one good layer left waits for its merge
        (Phase::Shared, Event::Restart { live_layers, .. }) => {
            // a waiting writer is a job of the hub's queue: it asks again after the restart
            n.writer_waits = false;
            for l in &mut n.layers {
                if let LayerState::Open { over, .. } = &l.state
                    && !live_layers.contains(&l.id)
                {
                    l.state = LayerState::Closed {
                        source: None,
                        good: false,
                        over: over.clone(),
                        entries: 0,
                    };
                }
            }
            if !n.layer_open() && n.newest_good().is_none() {
                n.phase = Phase::Free;
                n.layers.clear();
            }
        }
        // a walk that did not end is owed still: it changes modes only, so the content is as it was
        (Phase::Settling, Event::Restart { .. }) => {}
        (Phase::Free, Event::Restart { .. }) => {}
        // a merge call moved files from the layers to the folder while the sync read them: the sync may have missed some
        (Phase::Changing(Op::Merge), Event::Synced { changes, .. }) if *changes != f.changes => {}
        // a sync the host began after it read the folder: the layers closed then are durable, and the folder's own
        // files when no change came since
        (_, Event::Synced { changes, layers }) => {
            for id in layers {
                let closed = f
                    .layers
                    .iter()
                    .any(|l| l.id == *id && matches!(l.state, LayerState::Closed { .. }));
                if closed && !n.durable.layers.contains(id) {
                    n.durable.layers.push(id.clone());
                }
            }
            if *changes == f.changes {
                n.durable.data = true;
            }
        }
        _ => return Err(refuse()),
    }
    // a change of the folder's own files: no sync before it covers them
    if matches!(
        e,
        Event::Lend { .. }
            | Event::Release { .. }
            | Event::Unfinished { .. }
            | Event::MergeStep { .. }
            | Event::MergeEnd { .. }
            | Event::MergeFailed
            | Event::PruneEnd
            | Event::PruneFailed
    ) {
        n.changes += 1;
        n.durable.data = false;
    }
    // a layer that left the record leaves what is durable too
    let kept: Vec<String> = n.layers.iter().map(|l| l.id.clone()).collect();
    n.durable.layers.retain(|id| kept.contains(id));
    Ok(n)
}

fn phase_word(p: Phase) -> &'static str {
    match p {
        Phase::Free => "free",
        Phase::Lent => "lent",
        Phase::Changing(Op::Prune) => "pruning",
        Phase::Changing(Op::Merge) => "merging",
        Phase::Shared => "shared",
        Phase::Settling => "settling",
    }
}

fn event_word(e: &Event) -> &'static str {
    match e {
        Event::Lend { .. } => "lend",
        Event::Release { .. } => "release",
        Event::Unfinished { .. } => "unfinished",
        Event::LayerOpen { .. } => "layer-open",
        Event::WriterWaits => "writer-waits",
        Event::LayerClose { .. } => "layer-close",
        Event::LayersDropped => "layers-dropped",
        Event::PruneBegin => "prune-begin",
        Event::PruneEnd => "prune-end",
        Event::PruneFailed => "prune-failed",
        Event::MergeBegin { .. } => "merge-begin",
        Event::MergeStep { .. } => "merge-step",
        Event::MergeEnd { .. } => "merge-end",
        Event::MergeFailed => "merge-failed",
        Event::SettleBegin => "settle-begin",
        Event::SettleEnd => "settle-end",
        Event::Plan => "plan",
        Event::SourceLost => "source-lost",
        Event::Restart { .. } => "restart",
        Event::Synced { .. } => "synced",
    }
}
