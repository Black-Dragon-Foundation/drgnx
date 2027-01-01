//! The calls that run off their connection's line (docs/develop/hub.md, "Calls that run beside the line"). The line
//! reads one call after the other, so a handler that waits for a program, a disk or a long read would hold every
//! other call of the editor. [`lane`] is the one place that says which methods run beside the line, and which of them
//! wait for each other: a call runs in order with those of its key, beside all others, or the newest of its kind wins.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, oneshot};

/// How many calls may wait for one key of one connection, and how many of one connection may be beside its line.
pub(crate) const WAITING_PER_KEY: usize = 32;
pub(crate) const BESIDE_PER_CONNECTION: usize = 128;

/// Where a call that leaves the line runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    /// Beside all others: a read, whose order with another call says nothing.
    Free,
    /// After the calls of the same key that were read before it.
    Turn(String),
    /// Beside all others, and it replaces the call of the same key that still runs: its handler is told.
    Newest(String),
}

/// The lane of METHOD with PARAMS; none: the call stays on the line.
///
/// What stays, and why: a terminal's key, text, paste, mouse, resize and acknowledgement only queue, and their order
/// matters; `term/attach`, `term/session-end` and `subscribe` move what a connection owns; `git/remote` answers at
/// once and `git/remote-stop`, `undo/stop`, `notebook/interrupt`, `notebook/input` and the stops of `debug/*` must
/// pass what runs; `lsp/hold` and `servers/*` only queue, and a later call counts on their order; the edits of the
/// streams (`streams/*`, `change/*`, `tx/*`) count on their order with every call.
pub(crate) fn lane(method: &str, params: &Value) -> Option<Lane> {
    let of = |names: &[&str]| {
        let held = names.iter().find_map(|n| params[*n].as_str());
        held.unwrap_or_default().to_owned()
    };
    let turn = |kind: &str, names: &[&str]| Some(Lane::Turn(format!("{kind}:{}", of(names))));
    match method {
        // the list comes from the network; an install, an update and a remove write the one record, in their order.
        // `extensions/stop` stays on the line: it must pass what runs
        "extensions/refresh" | "extensions/install" | "extensions/update" | "extensions/remove"
        | "extensions/add" | "extensions/back" => turn("extensions", &[]),
        // a parse may take seconds; the editor sends the next part or question after the answer
        "colours/open" | "colours/rows" | "colours/close" => Some(Lane::Free),
        "extensions/shelf" | "extensions/missing" | "extensions/page" | "extensions/inspect" => {
            Some(Lane::Free)
        }
        // a folder on a dead disk stops only its own listings
        "explorer/list" => turn("dir", &["dir"]),
        // the worker says hello within 20 s
        "term/open" => Some(Lane::Free),
        // the worker answers in the order it is asked
        "term/scroll" | "term/fetch" | "term/search" | "term/text-range" => turn("term", &["id"]),
        // Whatever writes a working tree or its repository: one after the other, all of them under one key. One tree has
        // many names (a link, a linked worktree, a session of an agent), and the line cannot resolve them.
        // `git/commit` runs the user's hooks
        "git/stage"
        | "git/unstage"
        | "git/discard"
        | "git/stage-hunk"
        | "git/undo-commit"
        | "git/commit"
        | "git/checkout"
        | "git/stash"
        | "git/delete-branch"
        | "history/revert/hunk"
        | "history/revert/apply"
        | "history/take"
        | "history/redo"
        | "history/fork"
        | "history/fork/drop"
        | "review/keep"
        | "review/unkeep"
        | "review/undo"
        | "review/take-back"
        | "undo/start"
        | "undo/continue" => Some(Lane::Turn("write".to_owned())),
        "git/blame"
        | "git/blame/line"
        | "git/branches"
        | "git/changes"
        | "git/log"
        | "git/blob"
        | "history/marks"
        | "history/blame"
        | "history/compare"
        | "history/revert/preview"
        | "history/hunks"
        | "history/op/hunks"
        | "history/provenance"
        | "history/hunks/head"
        | "history/eol-fit"
        | "history/line-positions"
        | "work/files"
        | "work/hunks"
        | "work/file-at"
        | "review/files"
        | "review/file"
        | "undo/state" => Some(Lane::Free),
        // what is asked while the user types: an older question has no reader any more
        "lsp/completion" | "lsp/hover" | "lsp/signature" | "lsp/references" => {
            Some(Lane::Newest(method.to_owned()))
        }
        "lsp/definition" | "lsp/resolve" | "lsp/diagnostics" | "lsp/format" | "lsp/actions" => {
            Some(Lane::Free)
        }
        "notebook/interrupt" | "notebook/input" => None,
        "notebook/kernels" | "notebook/tail" | "notebook/output" | "notebook/log" => {
            Some(Lane::Free)
        }
        m if m.starts_with("notebook/") => turn("notebook", &["id", "path"]),
        "debug/run/stop" | "debug/bisect/cancel" => None,
        // a stop passes a control of the same session that waits for an adapter
        "debug/control" if matches!(params["op"].as_str(), Some("stop" | "disconnect")) => {
            Some(Lane::Free)
        }
        // these go to a running program, and pass a start that waits
        "debug/control"
        | "debug/select"
        | "debug/breakpoints"
        | "debug/run-to-cursor"
        | "debug/data-breakpoint"
        | "debug/set-value" => turn("debug-control", &["session"]),
        "debug/start" | "debug/install" | "debug/hot-reload" | "debug/write-memory" => {
            turn("debug", &["session"])
        }
        m if m.starts_with("debug/fork") || m == "debug/compare" => turn("debug-fork", &[]),
        m if m.starts_with("debug/bisect") => turn("debug-bisect", &[]),
        m if m.starts_with("debug/heap") => turn("debug-heap", &[]),
        m if m.starts_with("debug/") => Some(Lane::Free),
        _ => None,
    }
}

/// The lane of the call of METHOD that LINE holds. The line is read again only for a method that has a lane.
pub(crate) fn lane_of(method: &str, line: &str) -> Option<Lane> {
    lane(method, &Value::Null)?;
    let call: Value = serde_json::from_str(line).unwrap_or_default();
    lane(method, &call["params"])
}

type Key = (u64, String);

#[derive(Default)]
struct Held {
    no: u64,
    /// Each key's last turn (its number, and what ends when it ends) and how many of its turns have not ended.
    keys: HashMap<Key, (u64, Option<oneshot::Receiver<()>>, usize)>,
    /// The newest call of each key where the newest wins: its number, and what tells it that it is replaced.
    newest: HashMap<Key, (u64, Arc<Notify>)>,
    /// Each connection's calls beside its line, and whether it is gone.
    conns: HashMap<u64, (usize, Arc<AtomicBool>)>,
}

#[derive(Clone, Default)]
pub(crate) struct Turns(Arc<Mutex<Held>>);

/// Why a call cannot leave the line now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Full;

/// One call's place beside the line. Its end lets the next one of its key go.
pub(crate) struct Turn {
    before: Option<oneshot::Receiver<()>>,
    conn: u64,
    key: Option<(Key, u64)>,
    newest: Option<(Key, u64)>,
    replaced: Arc<Notify>,
    gone: Arc<AtomicBool>,
    /// Its drop ends the wait of the next turn.
    _done: oneshot::Sender<()>,
    turns: Turns,
}

impl Turns {
    /// A place in LANE for connection CONN. It is taken when the call is read, so the order is the calls'.
    pub(crate) fn take(&self, conn: u64, lane: &Lane) -> Result<Turn, Full> {
        let (done, next) = oneshot::channel();
        let mut held = saman::lock(&self.0);
        if held
            .conns
            .get(&conn)
            .is_some_and(|c| c.0 >= BESIDE_PER_CONNECTION)
        {
            return Err(Full);
        }
        let replaced = Arc::new(Notify::new());
        let mut newest = None;
        let (before, key) = match lane {
            Lane::Free => (None, None),
            Lane::Newest(key) => {
                let key = (conn, key.clone());
                held.no += 1;
                let no = held.no;
                if let Some((_, older)) = held.newest.insert(key.clone(), (no, replaced.clone())) {
                    older.notify_one();
                }
                newest = Some((key, no));
                (None, None)
            }
            Lane::Turn(key) => {
                let key = (conn, key.clone());
                if held.keys.get(&key).is_some_and(|k| k.2 >= WAITING_PER_KEY) {
                    return Err(Full);
                }
                held.no += 1;
                let no = held.no;
                let entry = held.keys.entry(key.clone()).or_insert((no, None, 0));
                let before = entry.1.replace(next);
                entry.0 = no;
                entry.2 += 1;
                (before, Some((key, no)))
            }
        };
        let of_conn = held.conns.entry(conn).or_default();
        of_conn.0 += 1;
        let gone = of_conn.1.clone();
        Ok(Turn {
            before,
            conn,
            key,
            newest,
            replaced,
            gone,
            _done: done,
            turns: self.clone(),
        })
    }

    /// CONN is gone: its turns know it.
    pub(crate) fn gone(&self, conn: u64) {
        if let Some(c) = saman::lock(&self.0).conns.get(&conn) {
            c.1.store(true, Ordering::Release);
        }
    }
}

impl Turn {
    /// Returns when the turn before this one of its key has ended.
    pub(crate) async fn wait(mut self) -> Turn {
        if let Some(before) = self.before.take() {
            // the sender sends nothing: its drop is the end
            drop(before.await);
        }
        self
    }

    /// Told (one permit) when a newer call of the same key replaces this one.
    pub(crate) fn replaced(&self) -> Arc<Notify> {
        self.replaced.clone()
    }

    /// Whether the connection that asked is gone.
    pub(crate) fn gone(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut held = saman::lock(&self.turns.0);
        if let Some((key, _)) = &self.key
            && let Some(k) = held.keys.get_mut(key)
        {
            k.2 -= 1;
            if k.2 == 0 {
                held.keys.remove(key);
            }
        }
        if let Some((key, no)) = &self.newest
            && held.newest.get(key).is_some_and(|k| k.0 == *no)
        {
            held.newest.remove(key);
        }
        if let Some(c) = held.conns.get_mut(&self.conn) {
            c.0 -= 1;
            if c.0 == 0 {
                held.conns.remove(&self.conn);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::oneshot::error::TryRecvError;

    fn key(name: &str) -> Lane {
        Lane::Turn(name.to_owned())
    }

    /// Proves: the call that the newest replaces is told, and no other one.
    #[test]
    fn the_newest_of_a_kind_replaces_the_one_before() {
        saman::block_on_current(async move {
            let turns = Turns::default();
            let newest = |name: &str| Lane::Newest(name.to_owned());
            let first = turns.take(1, &newest("hover")).expect("room");
            let other = turns.take(1, &newest("completion")).expect("room");
            let far = turns.take(2, &newest("hover")).expect("room");
            let second = turns.take(1, &newest("hover")).expect("room");
            let told = |t: &Turn| {
                let replaced = t.replaced();
                async move {
                    tokio::select! {
                        biased;
                        () = replaced.notified() => true,
                        () = std::future::ready(()) => false,
                    }
                }
            };
            assert!(told(&first).await);
            assert!(!told(&other).await && !told(&far).await && !told(&second).await);
            drop((first, second, other, far));
            assert!(saman::lock(&turns.0).newest.is_empty());
        })
    }

    /// Proves: a call waits for the one before it of the same key, and not for one of another key or a free one.
    #[test]
    fn a_key_waits_only_for_itself() {
        let turns = Turns::default();
        let first = turns.take(1, &key("slow")).expect("room");
        let mut second = turns.take(1, &key("slow")).expect("room");
        let other = turns.take(1, &key("fast")).expect("room");
        let free = turns.take(1, &Lane::Free).expect("room");
        assert!(other.before.is_none() && free.before.is_none());
        let mut before = second.before.take().expect("it has one before it");
        assert_eq!(before.try_recv(), Err(TryRecvError::Empty));
        drop(first);
        assert_eq!(before.try_recv(), Err(TryRecvError::Closed));
    }

    /// Proves: a key and a connection take no more calls than their limits, and take one again when one has ended.
    #[test]
    fn the_limits_hold_and_open_again() {
        let turns = Turns::default();
        let mut held: Vec<Turn> = (0..WAITING_PER_KEY)
            .map(|_| turns.take(1, &key("a")).expect("room"))
            .collect();
        assert_eq!(turns.take(1, &key("a")).err(), Some(Full));
        held.pop();
        held.push(turns.take(1, &key("a")).expect("room again"));
        while held.len() < BESIDE_PER_CONNECTION {
            held.push(turns.take(1, &Lane::Free).expect("room"));
        }
        assert_eq!(turns.take(1, &Lane::Free).err(), Some(Full));
        assert!(turns.take(2, &Lane::Free).is_ok(), "another connection");
        turns.gone(1);
        assert!(held[0].gone());
        held.clear();
        assert!(saman::lock(&turns.0).conns.is_empty());
        assert!(saman::lock(&turns.0).keys.is_empty());
    }

    /// Proves: what must pass a running call stays on the line, and each slow part has its key.
    #[test]
    fn the_lanes() {
        let params = json!({ "id": "t1", "root": "/r" });
        for stays in [
            "ping",
            "term/key",
            "term/paste",
            "view/ack",
            "git/remote-stop",
            "undo/stop",
            "notebook/interrupt",
            "debug/run/stop",
            "streams/edit",
        ] {
            assert_eq!(lane(stays, &params), None, "{stays}");
        }
        assert_eq!(lane("term/search", &params), Some(key("term:t1")));
        // Catches: two writers of one tree that run at once, because each names the tree in its own way
        for (writes, named) in [
            ("git/checkout", json!({ "root": "/r" })),
            ("git/discard", json!({ "root": "/link/to/r/" })),
            ("history/take", json!({ "worktree": "/r" })),
            ("history/revert/apply", json!({ "worktree": "/r/linked" })),
            ("review/undo", json!({ "session": "s" })),
            ("undo/start", json!({ "session": "s" })),
        ] {
            assert_eq!(lane(writes, &named), Some(key("write")), "{writes}");
        }
        assert_eq!(lane("git/branches", &params), Some(Lane::Free));
        assert_eq!(lane("term/open", &params), Some(Lane::Free));
        // a stop passes the control of its session that runs
        for op in ["stop", "disconnect"] {
            let call = json!({ "session": "s", "op": op });
            assert_eq!(lane("debug/control", &call), Some(Lane::Free), "{op}");
        }
        let pause = json!({ "session": "s", "op": "pause" });
        assert_eq!(lane("debug/control", &pause), Some(key("debug-control:s")));
    }
}
