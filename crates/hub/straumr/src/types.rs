//! What the bus carries (data-flow design §3, §8.4 to §8.6): a [`Change`] per commit, the [`Cursor`] a subscriber keeps,
//! and the [`Resync`] it gets when the cursor can no longer be served.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The name of the stream store (`spor`) on the bus: the edits and the agents' overlays.
pub const STREAMS: &str = "streams";

/// The name of the list of open projects on the bus. It has a store of its own: an editor that does not know
/// [`Delta::Projects`] does not follow it, so it drops no change of a store that it follows.
pub const PROJECTS: &str = "projects";

/// A store's name on the bus (`jobs`, `history`, `records`, a Hrafn index): the owner's, one per owner.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct StoreId(pub String);

impl StoreId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for StoreId {
    fn from(s: &str) -> StoreId {
        StoreId(s.to_string())
    }
}

/// What one commit changed, typed per store. A delta names the entities it wrote, never their rows: a subscriber reads
/// the owner at the change's version (or later) for the rest. Two deltas of one kind join into one, so a large import is
/// one entry in a ring instead of thousands ([`Delta::join`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Delta {
    /// work.db: records (entities of the graph) written.
    Records { ids: BTreeSet<String> },
    /// jobs.db job store: jobs written, and the checks (by id) whose record or whose jobs' ends changed with them.
    Jobs {
        ids: BTreeSet<String>,
        #[serde(default)]
        checks: BTreeSet<String>,
    },
    /// runtime.db sessions: sessions written.
    Sessions { ids: BTreeSet<String> },
    /// The rows of the Agents panel (store `agents`, `agents/rows`): the sessions, or connected outside agents,
    /// whose row changed or left.
    Agents { ids: BTreeSet<String> },
    /// Settings: keys set.
    Settings { keys: BTreeSet<String> },
    /// work.db's coordination tables (cards, messages, events, spend, lanes, agents, review marks): rows written, named
    /// `table:id`.
    Coord { rows: BTreeSet<String> },
    /// The privacy opt-ins: projects whose opt-in changed.
    Privacy { projects: BTreeSet<String> },
    /// The plugins: plugins whose approval, switch or hash changed.
    Plugins { names: BTreeSet<String> },
    /// The language packs (`packs/list`): packs whose state changed.
    Packs { names: BTreeSet<String> },
    /// The runners' registry: runners added, removed or changed.
    Runners { names: BTreeSet<String> },
    /// The user's presence (the away flag): keys changed.
    Presence { keys: BTreeSet<String> },
    /// The machines the Work space lists (reports, expiries, the local slots): machines added, removed or changed.
    Machines { names: BTreeSet<String> },
    /// The hub's stall ring (`stalls/list`): the rows (by id) the stall watchdog's judge added or ended.
    Stalls { ids: BTreeSet<String> },
    /// The projects the hub has open (store [`PROJECTS`]): the ids of the projects whose entry changed.
    Projects { ids: BTreeSet<String> },
    /// The folders the editors watch for the Explorer (`explorer/list` with `watch`): folders whose names changed (a name
    /// made, removed or renamed in them). The change names the folders; the editor lists them again.
    Folders { dirs: BTreeSet<String> },
    /// A code index's root state (Hrafn: idle, running, paused, stopped): the roots whose state changed, by store id. The
    /// state is read from `search/status`; the change names only the root.
    State { roots: BTreeSet<String> },
    /// streams.db (spor): streams whose state or events changed, and the documents (by id) that got events.
    Streams {
        streams: BTreeSet<String>,
        docs: BTreeSet<String>,
    },
    /// The hub's services (the processes it keeps): the ones whose state changed, by name. `services/list` reads them.
    /// Only the hub's store `services` publishes it: a reader of an older build drops a change of a kind it does not know,
    /// and its cursor can pass it with no resync.
    Services { names: BTreeSet<String> },
    /// The hub's language servers: the entries (folder and server) whose state changed. `servers/list` reads them.
    Servers { ids: BTreeSet<String> },
    /// What a language server said by itself about a file: the entries (folder, server and file) that changed.
    Diagnostics { ids: BTreeSet<String> },
    /// The operation list (store `edits`, `review/*` and `undo/*`): the sessions whose operations, keeps, undos or lines
    /// for the agent changed, and the undos whose run moved.
    Edits {
        sessions: BTreeSet<String>,
        #[serde(default)]
        operations: BTreeSet<String>,
    },
    /// A published snapshot (Hrafn): the change's version is its epoch; there is nothing to name.
    Snapshot,
    /// The editor's open documents (`mynd::DocStore`, in the editor's own process): the documents (by id) edited.
    Docs { ids: BTreeSet<String> },
    /// A store thread's pressure moved (`urdr::pressure`): a fact of this run, not a record. The store thread is the
    /// only publisher; the fact is the value itself (the thread keeps no other copy a reader could ask), so a reader takes
    /// the ring's newest change ([`crate::Bus::last`]). Two of them join into the newer.
    Pressure {
        /// The store's file, with its folder (`code/ab12.db`).
        store: String,
        /// `normal`, `elevated` or `saturated`.
        state: String,
        /// The reason in words, with its number (none for `normal`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        /// The time of day (milliseconds since the epoch) the state was entered.
        at_ms: u64,
    },
    /// A disk's pressure moved (`urdr::disk`): the state that every store on the disk shares, a fact of this run, not a
    /// record. The disk is the only publisher; the fact is the value itself, so the ring's newest change is the state. Two
    /// of them join into the newer.
    DiskPressure {
        /// The disk's device id, as text (`41`).
        disk: String,
        /// `normal`, `elevated` or `saturated`.
        state: String,
        /// The store whose level holds the disk (none for `normal`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_by: Option<String>,
        /// That store's reason in words, with its number (none for `normal`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        /// The time of day (milliseconds since the epoch) the state was entered.
        at_ms: u64,
    },
    /// A store's read lane has reads that hold their snapshot past the limit (`urdr::readers`): a fact of this run, not a
    /// record. The lane is the only publisher; the fact is the whole list (empty when the last one ended), so the ring's
    /// newest change is the state. Two of them join into the newer.
    Readers {
        /// The store's file, with its folder (`code/ab12.db`).
        store: String,
        /// The reads past the limit, the oldest first: at most 64 of them.
        held: Vec<HeldRead>,
        /// How many more reads hold their snapshot and are not named in `held`.
        #[serde(default)]
        more: u64,
    },
}

/// One read that holds its snapshot (a [`Delta::Readers`] row).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct HeldRead {
    /// The code line that asked for the read (`file.rs:12`).
    pub label: String,
    /// The time of day (milliseconds since the epoch) the read began.
    pub since_ms: u64,
}

impl Delta {
    /// The entities this delta names.
    pub fn entities(&self) -> impl Iterator<Item = &str> {
        let extra = match self {
            Delta::Streams { docs, .. } => Some(docs),
            Delta::Jobs { checks, .. } => Some(checks),
            Delta::Edits { operations, .. } => Some(operations),
            _ => None,
        };
        let set = match self {
            Delta::Streams { streams, .. } => Some(streams),
            Delta::Jobs { ids, .. } => Some(ids),
            Delta::Records { ids }
            | Delta::Sessions { ids }
            | Delta::Agents { ids }
            | Delta::Docs { ids }
            | Delta::Stalls { ids }
            | Delta::Projects { ids }
            | Delta::Servers { ids }
            | Delta::Diagnostics { ids } => Some(ids),
            Delta::Settings { keys } | Delta::Presence { keys } => Some(keys),
            Delta::Coord { rows } => Some(rows),
            Delta::Privacy { projects } => Some(projects),
            Delta::Plugins { names }
            | Delta::Packs { names }
            | Delta::Runners { names }
            | Delta::Machines { names }
            | Delta::Services { names } => Some(names),
            Delta::State { roots } => Some(roots),
            Delta::Folders { dirs } => Some(dirs),
            Delta::Edits { sessions, .. } => Some(sessions),
            Delta::Snapshot
            | Delta::Pressure { .. }
            | Delta::DiskPressure { .. }
            | Delta::Readers { .. } => None,
        };
        set.into_iter().chain(extra).flatten().map(String::as_str)
    }

    /// Whether OTHER is of the same kind (so [`Delta::join`] takes it).
    pub fn same_kind(&self, other: &Delta) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    /// Joins OTHER into this delta when it is of the same kind (the union of the entities); false, and nothing changed,
    /// when it is not.
    pub fn join(&mut self, other: &Delta) -> bool {
        match (self, other) {
            (
                Delta::Jobs {
                    ids: ia,
                    checks: ca,
                },
                Delta::Jobs {
                    ids: ib,
                    checks: cb,
                },
            ) => {
                ia.extend(ib.iter().cloned());
                ca.extend(cb.iter().cloned());
                true
            }
            (Delta::Records { ids: a }, Delta::Records { ids: b })
            | (Delta::Sessions { ids: a }, Delta::Sessions { ids: b })
            | (Delta::Agents { ids: a }, Delta::Agents { ids: b })
            | (Delta::Docs { ids: a }, Delta::Docs { ids: b })
            | (Delta::Stalls { ids: a }, Delta::Stalls { ids: b })
            | (Delta::Projects { ids: a }, Delta::Projects { ids: b })
            | (Delta::Servers { ids: a }, Delta::Servers { ids: b })
            | (Delta::Diagnostics { ids: a }, Delta::Diagnostics { ids: b })
            | (Delta::Settings { keys: a }, Delta::Settings { keys: b })
            | (Delta::Presence { keys: a }, Delta::Presence { keys: b })
            | (Delta::Coord { rows: a }, Delta::Coord { rows: b })
            | (Delta::Privacy { projects: a }, Delta::Privacy { projects: b })
            | (Delta::Plugins { names: a }, Delta::Plugins { names: b })
            | (Delta::Packs { names: a }, Delta::Packs { names: b })
            | (Delta::Runners { names: a }, Delta::Runners { names: b })
            | (Delta::Machines { names: a }, Delta::Machines { names: b })
            | (Delta::Services { names: a }, Delta::Services { names: b })
            | (Delta::Folders { dirs: a }, Delta::Folders { dirs: b })
            | (Delta::State { roots: a }, Delta::State { roots: b }) => {
                a.extend(b.iter().cloned());
                true
            }
            (
                Delta::Streams {
                    streams: sa,
                    docs: da,
                },
                Delta::Streams {
                    streams: sb,
                    docs: db,
                },
            ) => {
                sa.extend(sb.iter().cloned());
                da.extend(db.iter().cloned());
                true
            }
            (
                Delta::Edits {
                    sessions: sa,
                    operations: oa,
                },
                Delta::Edits {
                    sessions: sb,
                    operations: ob,
                },
            ) => {
                sa.extend(sb.iter().cloned());
                oa.extend(ob.iter().cloned());
                true
            }
            (Delta::Snapshot, Delta::Snapshot) => true,
            // a pressure fact is the whole state of its store: the newer replaces the older
            (this @ Delta::Pressure { .. }, other @ Delta::Pressure { .. })
            | (this @ Delta::DiskPressure { .. }, other @ Delta::DiskPressure { .. })
            | (this @ Delta::Readers { .. }, other @ Delta::Readers { .. }) => {
                *this = other.clone();
                true
            }
            _ => false,
        }
    }

    /// About how many bytes this delta takes in a ring.
    pub fn bytes(&self) -> usize {
        self.entities().map(|e| e.len() + 32).sum::<usize>() + 16
    }
}

/// The change another store's commit caused (data-flow design §8.4): a subscriber applies a change only after it has
/// applied its cause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cause {
    pub store: StoreId,
    pub version: u64,
}

/// One commit as the bus carries it: whose, which instance of the store, which version, what caused it and what it
/// wrote. Built by the owner's `transition`, after its commit, and only there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub store: StoreId,
    /// The store's instance: made with the file, new when it is made again (a restore, a clone, a reset).
    pub instance_id: String,
    /// One more than the commit before it (the store's own counter: work.db's `tx` id, `urdr::version`, Hrafn's epoch).
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    pub delta: Delta,
}

impl Change {
    /// A change of STORE's instance INSTANCE_ID at VERSION that wrote DELTA, caused by CAUSE.
    pub fn new(
        store: StoreId,
        instance_id: String,
        version: u64,
        cause: Option<Cause>,
        delta: Delta,
    ) -> Change {
        Self {
            store,
            instance_id,
            version,
            cause,
            delta,
        }
    }

    /// About how many bytes this change takes in a ring.
    pub fn bytes(&self) -> usize {
        self.store.0.len() + self.instance_id.len() + self.delta.bytes() + 48
    }
}

/// A subscriber's place in one store: every change after `version` of `instance_id` is still to come.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub store: StoreId,
    pub instance_id: String,
    pub version: u64,
}

impl Cursor {
    /// The cursor of a subscriber that has seen nothing of STORE: it names no instance, so its first delivery is a
    /// [`Resync`] to the head.
    pub fn start(store: StoreId) -> Cursor {
        Cursor {
            store,
            instance_id: String::new(),
            version: 0,
        }
    }
}

/// Why a cursor can no longer be served from the ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The ring no longer holds that far back, or the subscriber waited too long on a cause.
    Behind,
    /// The store is another instance than the cursor's (a restore, a clone, a reset), or the cursor is new.
    InstanceChanged,
}

/// One typed answer to a cursor the bus cannot serve (data-flow design §3, §8.6). `head` is the snapshot handle: the
/// subscriber reads the owner's state at that version or later, and continues from `head`. Nothing is pushed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resync {
    pub store: StoreId,
    pub reason: Reason,
    pub head: Cursor,
}

/// What a subscription yields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    Change(Change),
    Resync(Resync),
}

#[cfg(test)]
mod services_tests {
    use super::*;

    fn services(names: &[&str]) -> Delta {
        Delta::Services {
            names: names.iter().map(|n| n.to_string()).collect(),
        }
    }

    #[test]
    fn a_change_of_services_names_them_and_two_join() {
        let mut d = services(&["runners"]);
        assert_eq!(d.entities().collect::<Vec<_>>(), ["runners"]);
        assert!(d.join(&services(&["index"])));
        assert_eq!(d, services(&["index", "runners"]));
    }
}
