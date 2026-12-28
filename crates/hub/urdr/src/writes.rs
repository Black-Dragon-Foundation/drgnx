//! How a writable store commits (store batch 6, step 6a): the data of its one commit loop. Every write request of a
//! store runs in a group: the first write the thread takes, then every write that is already queued behind it, up to
//! [`Writes::group`], in one `BEGIN IMMEDIATE … COMMIT`. The thread never waits for more writes on a clock: what is queued
//! while a group commits is the next group. What a failed request does is [`Writes::on_fail`]. After the commit, in this
//! order: the group's [`Writes::publish`] hook, the reads after commit ([`crate::Handle::after_commit`]), then the answers
//! and the store's [`Acks`].

use crate::Connection;
use std::sync::Arc;

/// The group limit of a store whose owner names none: the `store.group-limit` setting's default.
pub const GROUP_DEFAULT: usize = 64;

/// What a failed write request does to its group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnFail {
    /// Each request runs in its own savepoint: a failure rolls back only that savepoint and answers only that request.
    #[default]
    Isolate,
    /// A failure aborts the whole group, answers none of it as written, and ends the store (`StoreState::Ended`): for a
    /// caller whose memory is ahead of the file, which must end and open again after a failed group. A group that finds
    /// another file at the path, or none, ends the store too (`End::FileChanged`): no other file is opened or made.
    EndStore,
}

/// A write's number: one more than the write before it, for the store's life (from 1). The order of the numbers is the
/// order in which the writes entered the store's queue.
pub type Seq = u64;

/// One committed write of a group, as the publish hook sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub seq: Seq,
    /// The rows it touched (`table`, `rowid`), as the connection's update hook named them (only when the store has a
    /// publish hook).
    pub rows: Vec<(String, i64)>,
}

/// The publish hook: called once after each group, on the store thread, with the committed connection, the group's writes
/// that did not fail and how long the `COMMIT` took (none: no write of the group changed the file, so the group was rolled
/// back and there is nothing new). It only tells others (a change on the bus) and counts; it does no other I/O.
pub type Publish = Arc<dyn Fn(&Connection, &[Done], Option<std::time::Duration>) + Send + Sync>;

/// What an owner's opening rule decided for the file (`Failed` is never tried again in this process).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OpenOutcome {
    Ready {
        schema: u32,
    },
    /// Tried again at the next group; its writes answer [`crate::Error::NotReady`] with the text.
    NotReady(String),
    /// Never tried again until the process restarts: the store ends (`Ended(Failed)`) with the reason.
    Failed(String),
}

/// An owner's opening rule ([`Writes::open`]), for a store whose schema the owner keeps itself (work.db's: norn's
/// `schema::open_rule`). It runs on the store's open with the owner connection and the file's path, again at each group
/// while the store is `NotReady`, and again after another file was put at the path. The store makes a missing file (0600,
/// WAL; or refuses it: [`crate::StoreSpec::must_exist`]) before it calls the rule, so the rule sees an empty database for a
/// new file. It may block (the schema manager reads and writes the file).
pub type OpenRule =
    Arc<dyn Fn(&saman::Blocking, &mut Connection, &std::path::Path) -> OpenOutcome + Send + Sync>;

/// The owner's wake on the store thread: called after each move of the [`Acks`], and once when a group ends the store
/// ([`OnFail::EndStore`]). A queue owner on its own thread (no runtime, so no wait on the watch) is woken by it, then
/// reads the acks and the state. It only wakes: it does no I/O and takes no lock that a write holds.
pub type OnAcks = Arc<dyn Fn() + Send + Sync>;

/// A test's hook on the store thread right before a group's `COMMIT`, with the group's request count.
#[cfg(any(test, feature = "test-hooks"))]
pub type BeforeCommit = Arc<dyn Fn(usize) + Send + Sync>;

/// How a writable store commits: the owner's data, given at the open ([`crate::Store::spawn_writes`]).
#[derive(Clone)]
pub struct Writes {
    pub on_fail: OnFail,
    /// At most this many write requests in one group (at least 1): the owner reads it from the `store.*` settings.
    pub group: usize,
    pub publish: Option<Publish>,
    /// The owner's opening rule (none: the spec's schema opens the file, as `urdr::schema` keeps it).
    pub open: Option<OpenRule>,
    /// The owner's wake after the acks ([`OnAcks`]).
    pub on_acks: Option<OnAcks>,
    /// A test's hook before each `COMMIT`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub before_commit: Option<BeforeCommit>,
}

impl Default for Writes {
    fn default() -> Writes {
        Writes {
            on_fail: OnFail::Isolate,
            group: GROUP_DEFAULT,
            publish: None,
            open: None,
            on_acks: None,
            #[cfg(any(test, feature = "test-hooks"))]
            before_commit: None,
        }
    }
}

impl std::fmt::Debug for Writes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writes")
            .field("on_fail", &self.on_fail)
            .field("group", &self.group)
            .field("publish", &self.publish.is_some())
            .field("open", &self.open.is_some())
            .field("on_acks", &self.on_acks.is_some())
            .finish()
    }
}

/// The store's acks: the highest [`Seq`] up to which every write has its final answer (written, or refused on its own
/// in [`OnFail::Isolate`]). It never goes back. A sync caller (a queue owner that hands writes to
/// [`crate::Handle::enqueue`]) waits on it, or is woken by it.
pub type Acks = tokio::sync::watch::Receiver<Seq>;
