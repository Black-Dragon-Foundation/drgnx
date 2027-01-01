//! The editor as the agents' settings tools reach it (unified-settings Task 32; design §13; docs/develop/hub.md,
//! "Agents change settings"): the subscribed connections (each a user's), the
//! `settings/proposed` and `settings/explain` events to them, and the answers a tool waits for (`settings/confirm`,
//! `settings/explained`). No subscriber: no editor.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use runstav::methods::settings::{EditorAnswer, Explain, Proposed, SettingScope};
use runstav::methods::ui::UiCall;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::Delivery;
use crate::attention::Attention;
use crate::event_line;
use crate::outbox::Outbox;
use crate::wire::Pacer;

/// What an agent's UI call came to ([`Editors::ui_call`]).
#[derive(Clone, Debug, PartialEq)]
pub enum UiAnswer {
    /// No editor is attached to the session: none shows it, or the one that did is gone.
    NoEditor,
    /// The editor had the call and did not answer in time.
    TimedOut,
    /// The editor that the session used is gone, or the call names a pane of it: the agent lists the panes again.
    EditorGone,
    /// The editor's result, or its error text.
    Answered(Result<Value, String>),
}

/// What a `wheel-save` came to ([`Editors::wheel_save`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The files left unsaved (none: all are saved), or no editor is connected that could hold one.
    Unsaved(Vec<String>),
    /// Each connection that was asked ended with no answer: nobody knows whether the files are saved.
    EditorGone,
    /// This give was taken back: the user took the wheel again, or gave it once more.
    Cancelled,
}

/// A give that waits for the editor's `agents/wheel/saved`.
struct Save {
    sid: String,
    /// The connections that were asked and are still there.
    asked: BTreeSet<u64>,
    answer: oneshot::Sender<Saved>,
}

/// A UI call waiting for its answer: the connection it went to, and where the answer goes.
type UiWaiter = (u64, oneshot::Sender<Result<Value, String>>);

/// The subscribers and the answers waited for.
#[derive(Default)]
pub struct Editors {
    subscribers: Mutex<BTreeMap<u64, Arc<Outbox>>>,
    /// Session id → the connections that asked for its `agent-entries`.
    entry_subs: Mutex<HashMap<String, std::collections::BTreeSet<u64>>>,
    /// Connection → the pace of the snapshots it gets for sessions it does not show.
    pacers: Mutex<HashMap<u64, Pacer>>,
    confirms: Mutex<HashMap<i64, oneshot::Sender<EditorAnswer>>>,
    explains: Mutex<HashMap<u64, oneshot::Sender<Vec<Value>>>>,
    /// The gives that wait for the editor, by request.
    saves: Mutex<HashMap<u64, Save>>,
    /// The agents' UI calls waiting for the editor's `ui/answered`, by request.
    ui_calls: Mutex<HashMap<u64, UiWaiter>>,
    next: AtomicU64,
    /// What waits on the user across the sessions, derived from their snapshots (`agents-attention`).
    attention: Mutex<Attention>,
    /// The same of the sessions that a program of an agent may read.
    attention_open: Mutex<Attention>,
    /// The sessions that hold the text of a conversation of a terminal: their events are the user's.
    users_sessions: Mutex<BTreeSet<String>>,
    /// The connections that read as an agent does.
    agent_readers: Mutex<BTreeSet<u64>>,
    /// The views of the sessions' conversations, and each session's editor for UI calls.
    holders: crate::holders::Holders,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// How many bytes may wait in a client's queue before [`Editors::send_to_lossy`] drops an event (a quarter of the queue's limit).
pub const LOSSY_BACKLOG: usize = 4 << 20;

impl Editors {
    /// Connection CONN gets the events from now on.
    pub fn subscribe(&self, conn: u64, out: Arc<Outbox>) {
        // what waits on the user now, when anything does: the editor starts from it
        let waits = if lock(&self.agent_readers).contains(&conn) {
            lock(&self.attention_open).current()
        } else {
            lock(&self.attention).current()
        };
        if let Some(line) = waits.and_then(|d| event_line("agents-attention", d)) {
            out.push(line);
        }
        lock(&self.subscribers).insert(conn, out);
    }

    /// Connection CONN reads as an agent does: said before it subscribes.
    pub fn reads_as_agent(&self, conn: u64) {
        lock(&self.agent_readers).insert(conn);
    }

    /// Session SID's events are the user's from now on: said at its start, before its first event.
    pub fn keep_for_user(&self, sid: &str) {
        lock(&self.users_sessions).insert(sid.to_owned());
    }

    /// EVENT of session SID: to every subscriber that may read the session.
    pub fn broadcast_of(&self, sid: &str, event: &str, data: Value) {
        if lock(&self.users_sessions).contains(sid) {
            self.broadcast_readers(event, data, false);
        } else {
            self.broadcast(event, data);
        }
    }

    /// EVENT to the subscribers that read as an agent does (AGENTS), or to the others.
    fn broadcast_readers(&self, event: &str, data: Value, agents: bool) {
        let Some(line) = event_line(event, data) else {
            return;
        };
        let readers = lock(&self.agent_readers).clone();
        lock(&self.subscribers)
            .retain(|c, out| readers.contains(c) != agents || out.push(line.clone()));
    }

    /// Connection CONN is gone.
    pub fn gone(&self, conn: u64) {
        lock(&self.subscribers).remove(&conn);
        lock(&self.agent_readers).remove(&conn);
        lock(&self.pacers).remove(&conn);
        lock(&self.entry_subs).retain(|_, set| {
            set.remove(&conn);
            !set.is_empty()
        });
        self.holders.gone(conn);
        // its calls end now: the waiter goes, and the call says so
        lock(&self.ui_calls).retain(|_, (to, _)| *to != conn);
        // a give that nobody is left to answer ends: after the subscribers, so that no give asks this one any more
        let mut saves = lock(&self.saves);
        let left: Vec<u64> = saves
            .iter_mut()
            .filter_map(|(req, save)| {
                save.asked.remove(&conn);
                save.asked.is_empty().then_some(*req)
            })
            .collect();
        for save in left.iter().filter_map(|req| saves.remove(req)) {
            saman::delivered(save.answer.send(Saved::EditorGone), "wheel-save");
        }
    }

    /// EVENT with DATA to every subscriber: queued for each before any is written (a queue never waits), so a newer
    /// event never reaches one subscriber before an older one. A closed connection is dropped.
    pub fn broadcast(&self, event: &str, data: Value) {
        let Some(line) = event_line(event, data) else {
            return;
        };
        lock(&self.subscribers).retain(|_, out| out.push(line.clone()));
    }

    /// [`Editors::broadcast`] to every subscriber but EXCEPT.
    pub fn broadcast_except(&self, event: &str, data: Value, except: Option<u64>) {
        let Some(line) = event_line(event, data) else {
            return;
        };
        lock(&self.subscribers).retain(|c, out| Some(*c) == except || out.push(line.clone()));
    }

    /// EVENT with DATA to connection CONN only, for a producer whose events can be dropped (a notebook's output): when the
    /// client's queue already holds [`LOSSY_BACKLOG`] bytes the event is dropped and the connection kept, where a push over
    /// the queue's own limit would close the connection and end every subscription it has.
    pub fn send_to_lossy(&self, conn: u64, event: &str, data: Value) -> Delivery {
        let Some(line) = event_line(event, data) else {
            return Delivery::Dropped;
        };
        let mut subs = lock(&self.subscribers);
        let Some(out) = subs.get(&conn) else {
            return Delivery::Gone;
        };
        if out.queued_bytes() + line.len() > LOSSY_BACKLOG {
            return Delivery::Dropped;
        }
        if out.push(line) {
            return Delivery::Sent;
        }
        subs.remove(&conn);
        Delivery::Gone
    }

    /// Completes when connection CONN's queue holds less than half of [`LOSSY_BACKLOG`] again, so an event that
    /// [`Editors::send_to_lossy`] dropped can be sent: woken by the writes. At once when CONN is not subscribed (the next
    /// send says it is gone).
    pub async fn room(&self, conn: u64) {
        let out = lock(&self.subscribers).get(&conn).cloned();
        if let Some(out) = out {
            out.below(LOSSY_BACKLOG / 2).await;
        }
    }

    /// EVENT with DATA to connection CONN only; false when it is not subscribed or its connection is closed.
    pub fn send_to(&self, conn: u64, event: &str, data: Value) -> bool {
        let Some(line) = event_line(event, data) else {
            return false;
        };
        let mut subs = lock(&self.subscribers);
        let Some(out) = subs.get(&conn) else {
            return false;
        };
        if out.push(line) {
            return true;
        }
        subs.remove(&conn);
        false
    }

    /// Session SID's snapshot DATA (`agent`) to every subscriber.  A connection that shows the session (it asked for
    /// its entries) gets it at once; any other gets at most [`SNAPSHOTS_PER_WINDOW`] a window of the sessions it does
    /// not show, the latest state of each when the window opens (on the hub's clock).
    pub fn broadcast_agent(self: &Arc<Self>, sid: &str, data: Value) {
        // the derived list, told whenever it changes (not paced: it changes with a permission, not a chunk)
        let users = lock(&self.users_sessions).contains(sid);
        let changed = lock(&self.attention).note(sid, &data["session"]);
        if let Some(d) = changed {
            self.broadcast_readers("agents-attention", d, false);
        }
        if !users {
            let changed = lock(&self.attention_open).note(sid, &data["session"]);
            if let Some(d) = changed {
                self.broadcast_readers("agents-attention", d, true);
            }
        }
        let Some(line) = event_line("agent", data) else {
            return;
        };
        let shown = lock(&self.entry_subs).get(sid).cloned().unwrap_or_default();
        let readers = lock(&self.agent_readers).clone();
        let conns: Vec<(u64, Arc<Outbox>)> = lock(&self.subscribers)
            .iter()
            .filter(|(c, _)| !(users && readers.contains(c)))
            .map(|(c, o)| (*c, o.clone()))
            .collect();
        let now = crate::clock::now();
        let mut closed = Vec::new();
        for (conn, out) in conns {
            let (send, arm) = if shown.contains(&conn) {
                if let Some(p) = lock(&self.pacers).get_mut(&conn) {
                    p.forget(sid);
                }
                (Some(line.clone()), None)
            } else {
                let o = lock(&self.pacers)
                    .entry(conn)
                    .or_default()
                    .offer(now, sid, line.clone());
                (o.send, o.arm)
            };
            if send.is_some_and(|l| !out.push(l)) {
                closed.push(conn);
            }
            if let Some(after) = arm {
                self.arm_snapshots(conn, after);
            }
        }
        if !closed.is_empty() {
            lock(&self.subscribers).retain(|c, _| !closed.contains(c));
        }
    }

    /// Call [`Editors::flush_snapshots`] for CONN after AFTER on the hub's clock.
    fn arm_snapshots(self: &Arc<Self>, conn: u64, after: Duration) {
        let me = self.clone();
        crate::clock::spawn("editors:snapshots", async move {
            crate::clock::sleep(after).await;
            me.flush_snapshots(conn);
        });
    }

    fn flush_snapshots(self: &Arc<Self>, conn: u64) {
        let Some(out) = lock(&self.subscribers).get(&conn).cloned() else {
            lock(&self.pacers).remove(&conn);
            return;
        };
        let (lines, again) = match lock(&self.pacers).get_mut(&conn) {
            Some(p) => p.flush(crate::clock::now()),
            None => return,
        };
        for l in lines {
            if !out.push(l) {
                lock(&self.subscribers).remove(&conn);
                return;
            }
        }
        if let Some(after) = again {
            self.arm_snapshots(conn, after);
        }
    }

    /// Connection CONN gets session SID's `agent-entries` from now on.
    pub fn subscribe_entries(&self, sid: &str, conn: u64) {
        lock(&self.entry_subs)
            .entry(sid.to_string())
            .or_default()
            .insert(conn);
        if let Some(p) = lock(&self.pacers).get_mut(&conn) {
            p.forget(sid);
        }
    }

    /// A number no other fold of this run of the hub has had (from 1; 0 is a saved conversation's).
    pub fn next_epoch(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Connection CONN no longer gets session SID's `agent-entries`.
    pub fn unsubscribe_entries(&self, sid: &str, conn: u64) {
        let mut subs = lock(&self.entry_subs);
        if let Some(set) = subs.get_mut(sid) {
            set.remove(&conn);
            if set.is_empty() {
                subs.remove(sid);
            }
        }
    }

    /// The connections that get session SID's `agent-entries`.
    pub fn entry_subscribers(&self, sid: &str) -> Vec<u64> {
        lock(&self.entry_subs)
            .get(sid)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    /// EVENT with DATA to one subscriber, the first (the oldest connection): a change is written by one editor, not
    /// by each open one. A closed connection is dropped and the next one tried; false when none took it.
    fn send_one(&self, event: &str, data: Value) -> bool {
        let Some(line) = event_line(event, data) else {
            return false;
        };
        let mut subs = lock(&self.subscribers);
        while let Some((&conn, out)) = subs.iter().next() {
            if out.push(line.clone()) {
                return true;
            }
            subs.remove(&conn);
        }
        false
    }

    /// The oldest editor connection, if any.
    pub fn first(&self) -> Option<u64> {
        lock(&self.subscribers).keys().next().copied()
    }

    /// Whether an editor is connected.
    pub fn present(&self) -> bool {
        !lock(&self.subscribers).is_empty()
    }

    /// `settings/proposed` P to one editor (the first subscribed), and its `settings/confirm` waited for at most WAIT;
    /// unconfirmed in time, the change stays pending.
    pub async fn propose(&self, p: Proposed, wait: Duration) -> EditorAnswer {
        if !self.present() {
            return EditorAnswer::NoEditor;
        }
        let tx = p.tx;
        // waited for before it is sent, so an answer never comes before its waiter
        let rx = (!wait.is_zero()).then(|| {
            let (s, r) = oneshot::channel();
            lock(&self.confirms).insert(tx, s);
            r
        });
        if !self.send_one("settings/proposed", json!(p)) {
            lock(&self.confirms).remove(&tx);
            return EditorAnswer::NoEditor;
        }
        let Some(rx) = rx else {
            return EditorAnswer::Sent;
        };
        let got = crate::clock::timeout(wait, rx).await;
        lock(&self.confirms).remove(&tx);
        match got {
            Ok(Ok(a)) => a,
            _ => EditorAnswer::Sent,
        }
    }

    /// The editor's `settings/confirm` of TX: to the tool waiting for it, if one is.
    pub fn confirmed(&self, tx: i64, ok: bool, error: Option<String>) {
        if let Some(s) = lock(&self.confirms).remove(&tx) {
            annall::done(s.send(EditorAnswer::Confirmed { ok, error }), "s send");
        }
    }

    /// `settings/explain` to the editors, and the first `settings/explained` waited for at most WAIT; `None` with no
    /// editor or no answer in time.
    pub async fn explain(
        &self,
        scope: SettingScope,
        names: Option<Vec<String>>,
        root: Option<String>,
        wait: Duration,
    ) -> Option<Vec<Value>> {
        if !self.present() {
            return None;
        }
        let req = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (s, rx) = oneshot::channel();
        lock(&self.explains).insert(req, s);
        self.broadcast(
            "settings/explain",
            json!(Explain {
                req,
                scope,
                names,
                root
            }),
        );
        let got = crate::clock::timeout(wait, rx).await;
        lock(&self.explains).remove(&req);
        got.ok()?.ok()
    }

    /// `wheel-save` to the editors (the user gives back session SID's wheel; it works in WORKTREE), and the first
    /// `agents/wheel/saved`. No clock ends this wait: it ends with the answer, with the end of each connection that was
    /// asked, or with [`Editors::cancel_wheel_save`]. No answer never counts as "nothing is unsaved".
    pub async fn wheel_save(&self, sid: &str, worktree: &str) -> Saved {
        // one give of a session waits at a time
        self.cancel_wheel_save(sid);
        let req = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (s, rx) = oneshot::channel();
        {
            // under the lock of the saves: a connection that ends from here on is taken out of `asked`
            let mut saves = lock(&self.saves);
            let asked: BTreeSet<u64> = lock(&self.subscribers).keys().copied().collect();
            if asked.is_empty() {
                return Saved::Unsaved(Vec::new());
            }
            let save = Save {
                sid: sid.to_owned(),
                asked,
                answer: s,
            };
            saves.insert(req, save);
        }
        self.broadcast(
            "wheel-save",
            json!(runstav::methods::agents::WheelSave {
                req,
                id: sid.to_string(),
                worktree: worktree.to_string(),
            }),
        );
        rx.await.unwrap_or(Saved::EditorGone)
    }

    /// The give of session SID that waits for its editor ends, as [`Saved::Cancelled`]; false when none waits.
    pub fn cancel_wheel_save(&self, sid: &str) -> bool {
        let mut saves = lock(&self.saves);
        let of_session: Vec<u64> = saves
            .iter()
            .filter(|(_, save)| save.sid == sid)
            .map(|(req, _)| *req)
            .collect();
        let mut cancelled = false;
        for save in of_session.iter().filter_map(|req| saves.remove(req)) {
            cancelled |= save.answer.send(Saved::Cancelled).is_ok();
        }
        cancelled
    }

    /// A view of CONN holds session SID's conversation (`agents/talk/open`).
    pub fn hold(&self, conn: u64, holder: &str, sid: &str) {
        self.holders.hold(conn, holder, sid);
    }

    /// The view HOLDER of CONN holds nothing now; false when it held nothing.
    pub fn close_view(&self, conn: u64, holder: &str) -> bool {
        self.holders.close(conn, holder)
    }

    /// The user's last key or click was in the view HOLDER of CONN.
    pub fn focus_view(&self, conn: u64, holder: &str) -> bool {
        self.holders.focus(conn, holder)
    }

    /// The connections with a view of session SID.
    pub fn holding(&self, sid: &str) -> Vec<u64> {
        self.holders.conns(sid)
    }

    /// `ui-call` CALL to the editor that session SID is bound to (one with a view of it, or one that asked for its
    /// entries with `agents/entries/subscribe`), and its `ui/answered` waited for at most WAIT. The session keeps that
    /// editor for its later calls. Never another connection: a session no editor shows has no editor.
    pub async fn ui_call(&self, sid: &str, call: UiCall, wait: Duration) -> UiAnswer {
        let lists = call.command == "ui.panes";
        let names = call.args.get("pane").is_some()
            || matches!(call.command.as_str(), "ui.poll" | "ui.unsubscribe");
        let showing = self.entry_subscribers(sid);
        let chosen = {
            let subs = lock(&self.subscribers);
            self.holders
                .choose(sid, &showing, |c| subs.contains_key(&c), lists, names)
        };
        let Some(chosen) = chosen else {
            return UiAnswer::NoEditor;
        };
        if chosen.stale {
            return UiAnswer::EditorGone;
        }
        let conn = chosen.conn;
        let req = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (s, rx) = oneshot::channel();
        // waited for before it is sent, so an answer never comes before its waiter
        lock(&self.ui_calls).insert(req, (conn, s));
        let call = UiCall { req, ..call };
        if !self.send_to(conn, "ui-call", json!(call)) {
            lock(&self.ui_calls).remove(&req);
            return UiAnswer::NoEditor;
        }
        let got = crate::clock::timeout(wait, rx).await;
        lock(&self.ui_calls).remove(&req);
        match got {
            Ok(Ok(Ok(mut v))) => {
                // the answer says whose pane ids these are
                if let Some(o) = v.as_object_mut() {
                    o.insert("editor".into(), json!(conn));
                }
                UiAnswer::Answered(Ok(v))
            }
            Ok(Ok(Err(why))) => UiAnswer::Answered(Err(why)),
            // the connection ended and its waiter went with it: the command may have run
            Ok(Err(_)) => UiAnswer::EditorGone,
            Err(_) => UiAnswer::TimedOut,
        }
    }

    /// The editor's `ui/answered` for REQ, from connection CONN: true when a tool was waiting for it. Only the
    /// connection the call went to may answer it: another's answer is dropped and the call keeps waiting.
    pub fn ui_answered(&self, conn: u64, req: u64, answer: Result<Value, String>) -> bool {
        let mut calls = lock(&self.ui_calls);
        match calls.get(&req) {
            Some((to, _)) if *to == conn => {}
            _ => return false,
        }
        match calls.remove(&req) {
            Some((_, s)) => s.send(answer).is_ok(),
            None => false,
        }
    }

    /// The editor's `agents/wheel/saved` for REQ: true when a give was waiting for it.
    pub fn wheel_saved(&self, req: u64, unsaved: Vec<String>) -> bool {
        match lock(&self.saves).remove(&req) {
            Some(save) => save.answer.send(Saved::Unsaved(unsaved)).is_ok(),
            None => false,
        }
    }

    /// The editor's `settings/explained` for REQ: true when a tool was waiting for it.
    pub fn explained(&self, req: u64, rows: Vec<Value>) -> bool {
        match lock(&self.explains).remove(&req) {
            Some(s) => s.send(rows).is_ok(),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposed(tx: i64) -> Proposed {
        Proposed {
            tx,
            scope: SettingScope::Global,
            name: "fill-column".into(),
            value: "80".into(),
            root: None,
            agent: "agent:s1".into(),
            reason: "r".into(),
        }
    }

    fn lines(out: &Outbox) -> Vec<Value> {
        out.take_lines()
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    mod wire {
        use super::*;

        /// [D] A targeted send reaches the one connection, not the others; an unknown or gone one takes nothing.
        #[test]
        fn send_to_reaches_one_connection() {
            let e = Editors::default();
            let (a, b) = (Arc::new(Outbox::new(1)), Arc::new(Outbox::new(2)));
            e.subscribe(1, a.clone());
            e.subscribe(2, b.clone());
            assert!(e.send_to(2, "agent-entries", json!({"id": "s1"})));
            assert!(lines(&a).is_empty());
            let got = lines(&b);
            assert_eq!(got.len(), 1);
            assert_eq!(got[0]["event"], "agent-entries");
            assert!(!e.send_to(9, "agent-entries", json!({})));
            e.gone(2);
            assert!(!e.send_to(2, "agent-entries", json!({})));
        }
    }

    #[test]
    fn no_subscriber_is_no_editor() {
        saman::block_on_current(async move {
            let e = Editors::default();
            assert_eq!(
                e.propose(proposed(1), Duration::from_secs(5)).await,
                EditorAnswer::NoEditor
            );
            assert_eq!(
                e.explain(SettingScope::Global, None, None, Duration::from_secs(5))
                    .await,
                None
            );
            assert!(!e.explained(1, vec![]));
        })
    }

    /// Catches: a give that goes on as if all were saved, because the editor did not answer within some seconds.
    #[test]
    fn a_give_waits_for_the_editor_and_never_reads_silence_as_saved() {
        crate::clock::on_virtual(async {
            let e = Arc::new(Editors::default());
            let nothing = Saved::Unsaved(Vec::new());
            assert_eq!(e.wheel_save("s1", "/w").await, nothing, "no editor");
            let out = Arc::new(Outbox::new(7));
            e.subscribe(7, out.clone());
            let give = || {
                let e = e.clone();
                saman::spawn("test:give", async move { e.wheel_save("s1", "/w").await })
            };
            let asked = async || loop {
                if let Some(l) = lines(&out).first() {
                    return l["data"]["req"].as_u64().unwrap();
                }
                tokio::task::yield_now().await;
            };
            let waiting = give();
            let req = asked().await;
            crate::clock::advance(Duration::from_secs(3600)).await;
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
            assert!(!waiting.is_finished(), "an hour of silence ends no give");
            assert!(e.wheel_saved(req, vec!["a.rs".into()]), "it still waits");
            let unsaved = Saved::Unsaved(vec!["a.rs".into()]);
            assert_eq!(waiting.await.unwrap(), unsaved);

            let waiting = give();
            asked().await;
            assert!(!e.cancel_wheel_save("s2"));
            assert!(e.cancel_wheel_save("s1"));
            assert_eq!(waiting.await.unwrap(), Saved::Cancelled);

            let waiting = give();
            asked().await;
            e.gone(7);
            assert_eq!(waiting.await.unwrap(), Saved::EditorGone);
        })
    }

    #[test]
    fn a_confirm_reaches_the_waiting_tool() {
        saman::block_on_current(async move {
            let e = Arc::new(Editors::default());
            let out = Arc::new(Outbox::new(7));
            e.subscribe(7, out.clone());
            assert!(e.present());
            let waiting = {
                let e = e.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    e.propose(proposed(5), Duration::from_secs(10)).await
                })
            };
            // the event goes out first: on this single-threaded runtime the spawned `propose` runs as soon as this task
            // yields, and it sends the event before its first wait (the answer's)
            tokio::task::yield_now().await;
            let sent = lines(&out);
            assert_eq!(sent[0]["event"], "settings/proposed");
            assert_eq!(sent[0]["data"]["tx"], 5);
            e.confirmed(4, true, None); // another tx's: nobody waits for it
            e.confirmed(5, false, Some("not an integer".into()));
            assert_eq!(
                waiting.await.unwrap(),
                EditorAnswer::Confirmed {
                    ok: false,
                    error: Some("not an integer".into())
                }
            );
            // no wait: sent, nothing waits
            assert_eq!(
                e.propose(proposed(6), Duration::ZERO).await,
                EditorAnswer::Sent
            );
            assert!(lock(&e.confirms).is_empty());
            // no answer in time: sent, the waiter gone
            assert_eq!(
                e.propose(proposed(8), Duration::from_millis(20)).await,
                EditorAnswer::Sent
            );
            assert!(lock(&e.confirms).is_empty());
            e.gone(7);
            assert!(!e.present());
        })
    }

    fn ui_call(command: &str) -> UiCall {
        UiCall {
            req: 0,
            agent: "agent:s1".into(),
            grants: vec!["file.*".into()],
            command: command.into(),
            args: json!({}),
        }
    }

    #[test]
    fn an_agent_ui_call_is_routed_to_the_owning_editor() {
        saman::block_on_current(async move {
            let e = Arc::new(Editors::default());
            // no editor shows the session: a typed answer, and nothing waits
            assert_eq!(
                e.ui_call("s1", ui_call("ui.panes"), Duration::from_secs(5))
                    .await,
                UiAnswer::NoEditor
            );
            // two editors; the second one shows session s1 (it asked for its entries), the first does not
            let (first, second) = (Arc::new(Outbox::new(1)), Arc::new(Outbox::new(2)));
            e.subscribe(1, first.clone());
            e.subscribe(2, second.clone());
            e.subscribe_entries("s1", 2);
            // a session no editor shows has no editor, though two are connected: never "the oldest connection"
            assert_eq!(
                e.ui_call("s9", ui_call("ui.panes"), Duration::from_secs(5))
                    .await,
                UiAnswer::NoEditor
            );
            let waiting = {
                let e = e.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    e.ui_call("s1", ui_call("ui.panes"), Duration::from_secs(10))
                        .await
                })
            };
            tokio::task::yield_now().await;
            // the editor of s1 has the call, with the agent, its grants and a request number; the other has none
            let sent = lines(&second);
            let call = sent
                .iter()
                .find(|l| l["event"] == "ui-call")
                .expect("the call");
            assert_eq!(call["data"]["command"], "ui.panes");
            assert_eq!(call["data"]["agent"], "agent:s1");
            assert_eq!(call["data"]["grants"], json!(["file.*"]));
            assert!(lines(&first).iter().all(|l| l["event"] != "ui-call"));
            let req = call["data"]["req"].as_u64().unwrap();
            assert!(
                !e.ui_answered(2, req + 1, Ok(json!({}))),
                "another request's answer"
            );
            assert!(
                !e.ui_answered(1, req, Ok(json!({ "panes": ["not yours"] }))),
                "an editor that did not get the call cannot answer it"
            );
            assert!(e.ui_answered(2, req, Ok(json!({ "panes": [] }))));
            // the answer names the editor whose pane ids it holds
            assert_eq!(
                waiting.await.unwrap(),
                UiAnswer::Answered(Ok(json!({ "panes": [], "editor": 2 })))
            );
            // the editor's refusal is the answer
            let refused = {
                let e = e.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    e.ui_call("s1", ui_call("ui.run"), Duration::from_secs(10))
                        .await
                })
            };
            tokio::task::yield_now().await;
            let req = lines(&second)
                .iter()
                .rev()
                .find(|l| l["event"] == "ui-call")
                .and_then(|l| l["data"]["req"].as_u64())
                .unwrap();
            assert!(e.ui_answered(2, req, Err("not granted".into())));
            assert_eq!(
                refused.await.unwrap(),
                UiAnswer::Answered(Err("not granted".into()))
            );
            // no answer in time: said so, and the waiter is gone
            assert_eq!(
                e.ui_call("s1", ui_call("ui.panes"), Duration::from_millis(20))
                    .await,
                UiAnswer::TimedOut
            );
            assert!(lock(&e.ui_calls).is_empty());
            // the editor that showed the session is gone: no editor again
            e.gone(2);
            assert_eq!(
                e.ui_call("s1", ui_call("ui.panes"), Duration::from_secs(5))
                    .await,
                UiAnswer::NoEditor
            );
        })
    }

    #[test]
    fn a_proposal_goes_to_one_editor() {
        saman::block_on_current(async move {
            let e = Editors::default();
            let (a, b) = (Arc::new(Outbox::new(1)), Arc::new(Outbox::new(2)));
            e.subscribe(2, b.clone());
            e.subscribe(1, a.clone());
            assert_eq!(
                e.propose(proposed(9), Duration::ZERO).await,
                EditorAnswer::Sent
            );
            assert_eq!(lines(&a).len(), 1);
            assert!(lines(&b).is_empty());
        })
    }

    #[test]
    fn an_explain_answer_reaches_the_waiting_tool() {
        saman::block_on_current(async move {
            let e = Arc::new(Editors::default());
            let out = Arc::new(Outbox::new(3));
            e.subscribe(3, out.clone());
            let waiting = {
                let e = e.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    e.explain(
                        SettingScope::Shared,
                        Some(vec!["tab-width".into()]),
                        Some("/w/a".into()),
                        Duration::from_secs(10),
                    )
                    .await
                })
            };
            // as above: the request goes out before the spawned `explain` first waits
            tokio::task::yield_now().await;
            let sent = lines(&out);
            assert_eq!(sent[0]["event"], "settings/explain");
            assert_eq!(
                sent[0]["data"],
                json!({"req": 1, "scope": "shared", "names": ["tab-width"], "root": "/w/a"})
            );
            assert!(!e.explained(2, vec![]));
            assert!(e.explained(1, vec![json!({"name": "tab-width", "value": "4"})]));
            assert_eq!(
                waiting.await.unwrap(),
                Some(vec![json!({"name": "tab-width", "value": "4"})])
            );
            // no answer in time
            assert_eq!(
                e.explain(SettingScope::Global, None, None, Duration::from_millis(20))
                    .await,
                None
            );
            assert!(lock(&e.explains).is_empty());
        })
    }
}
