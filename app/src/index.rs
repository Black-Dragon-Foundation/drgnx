//! The open project's index: its typed state as a read model, and its controls as commands.
//!
//! The state is the hub's (`search/status`, and the bus store `hrafn-state/<id>`); the editor keeps a read model of it,
//! never a second store. [`Held`] is the model and [`Held::accept`] its one writer: the value is replaced only by a
//! `search/status` read made after the project was opened or after a newer change of the root's bus store (or a
//! resync), and an older read is dropped. There is no poll and no timer: the bus says when to read.
//!
//! The commands `index.pause`, `index.resume`, `index.stop` and `index.delete` are for the palette and keys, never for
//! agents. `index.delete` asks through `spurn` and sends `confirm: true` only on the user's answer. Every command
//! waits for nothing: the call is queued on the hub link and a task of the pool ends it.

use crate::link::{Link, Msg};
use runstav::methods::search::{IndexState, PauseWhy, StatusAnswer};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use straumr::{Cursor, Delivery};
use tafl::{Engine, Formula, InstanceKey, Obj, Origin, Stage, State};

#[cfg(test)]
mod controls_tests;
use tidindi::{DedupTag, Life, Notice, Notices};

/// How long the hub has to answer a read or a control.
const DEADLINE: Duration = Duration::from_secs(30);

tafl::model! {
    /// What the `index` document shows of the root's index: a view of [`Held`]'s read (its one writer is [`Held`]), never a
    /// source. `state` is the state's name (`none` before a read); `reason` says why it waits, from the typed
    /// [`PauseWhy`] ([`why_words`]), and `detail` is the hub's own words for it.
    pub struct Controls {
        pub state: String,
        pub reason: String,
        pub detail: String,
        pub files: u64,
        pub chunks: u64,
        pub can_pause: bool,
        pub can_resume: bool,
        pub can_stop: bool,
        pub can_delete: bool,
    }
}

/// The words for why an index waits: one for each [`PauseWhy`], so a new reason cannot go unsaid.
pub fn why_words(why: PauseWhy) -> &'static str {
    match why {
        PauseWhy::User => "You paused the index.",
        PauseWhy::Battery => "The index waits while the machine is on battery.",
        PauseWhy::Load => "The index waits while the machine is busy.",
        PauseWhy::DiskFloor => "The index waits because the disk is almost full.",
        PauseWhy::NoEmbedder => "The index waits because no embedder answers.",
        PauseWhy::Engine => "The index waits for the local engine.",
        PauseWhy::Failed => "The last pass failed; the index tries again when due.",
        PauseWhy::StoreSlow => "The index waits because a store's disk is slow.",
        PauseWhy::DenyList => "The index waits until the deny list file is right.",
    }
}

impl Controls {
    /// What the document shows for READ (none: no state has been read).
    pub fn of(read: Option<&View>) -> Controls {
        let Some(v) = read else {
            return Controls {
                state: "none".into(),
                reason: String::new(),
                detail: String::new(),
                files: 0,
                chunks: 0,
                can_pause: false,
                can_resume: false,
                can_stop: false,
                can_delete: false,
            };
        };
        let (reason, detail) = match &v.state {
            IndexState::Paused { why, text } => (why_words(*why).to_owned(), text.clone()),
            _ => (String::new(), v.gaps.clone()),
        };
        Controls {
            state: v.state.name().into(),
            reason,
            detail,
            files: v.files,
            chunks: v.chunks,
            can_pause: matches!(v.state, IndexState::Idle | IndexState::Running),
            can_resume: matches!(v.state, IndexState::Paused { .. } | IndexState::Stopped),
            can_stop: !matches!(v.state, IndexState::Stopped),
            can_delete: true,
        }
    }
}

/// The root's index as the editor last read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    /// The project's root, as the hub was asked.
    pub root: String,
    /// The typed state: never a word to match.
    pub state: IndexState,
    pub files: u64,
    pub chunks: u64,
    /// What the index does not hold as it should: the first of the status's `coverage_errors` and how many more
    /// (empty: nothing).
    pub gaps: String,
    /// The change of the root's bus store this read answers (or the resync's head); none for the read made at open.
    pub version: Option<Cursor>,
}

/// The read model: the one place the editor keeps the index's state, a cell of the UI thread's engine. The pool's tasks
/// never touch it: they post their reads ([`crate::link::Msg::Index`]), and the UI thread's [`Held::accept`] is the one
/// writer.
#[derive(Clone, Copy)]
pub struct Held {
    cell: State<Option<View>>,
    /// What the `index` document shows: written with the cell, in the same step ([`Held::accept`], [`Held::clear`]).
    controls: Obj<Controls>,
    now: Formula<Controls>,
}

impl Held {
    /// The cell, holding no read yet.
    pub fn new(e: &mut Engine) -> Held {
        let slab = e.slab(InstanceKey {
            doc: "index".into(),
            path: Arc::from(&[][..]),
        });
        let controls = e.write(Origin::Model, |w| w.insert(Controls::of(None)));
        let now = e.formula(slab, Stage::Formula, move |r| controls.get(r));
        Held {
            cell: e.durable(slab, None),
            controls,
            now,
        }
    }

    /// What the controls hold now.
    pub fn shown(&self, e: &mut Engine) -> Controls {
        e.pull(self.now)
    }

    /// What the `index` document shows (an argument of that document).
    pub fn controls(&self) -> Obj<Controls> {
        self.controls
    }

    /// The controls hold what the cell holds.
    fn show(&self, e: &mut Engine, read: Option<&View>) {
        let now = Controls::of(read);
        e.write(Origin::Model, |w| self.controls.update(w, |m| *m = now));
    }

    /// The cell, to read inside a formula.
    pub fn cell(&self) -> State<Option<View>> {
        self.cell
    }

    /// The state as last read.
    pub fn get(&self, e: &Engine) -> Option<View> {
        e.peek(self.cell)
    }

    /// The project changed: the old project's read is gone.
    pub fn clear(&self, e: &mut Engine) {
        if e.peek(self.cell).is_some() {
            e.write(Origin::Model, |w| self.cell.set(w, None));
            self.show(e, None);
        }
    }

    /// The one writer. A read of another root, of another instance of the store, or of the same or a newer version
    /// replaces the value; an older read is dropped. True when it replaced.
    pub fn accept(&self, e: &mut Engine, read: View) -> bool {
        let held = e.peek(self.cell);
        let newer = match (held.as_ref(), &read.version) {
            (None, _) => true,
            (Some(h), _) if h.root != read.root => true,
            (Some(h), v) => match (&h.version, v) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(a), Some(b)) => a.instance_id != b.instance_id || b.version >= a.version,
            },
        };
        if newer {
            self.show(e, Some(&read));
            e.write(Origin::Model, |w| self.cell.set(w, Some(read)));
        }
        newer
    }
}

/// Why the editor has no state to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Missing {
    /// No project is open.
    NoProject,
    /// The hub link is not ready: its own typed state says what it waits on.
    Hub(erindi::State),
    /// The link is ready and the first read has not come back yet.
    NotRead,
}

/// What an index command does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Pause,
    Resume,
    Stop,
    Delete,
}

impl Verb {
    fn method(self) -> &'static str {
        match self {
            Verb::Pause => "search/pause",
            Verb::Resume => "search/resume",
            Verb::Stop => "search/stop",
            Verb::Delete => "search/delete",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Verb::Pause => "pause",
            Verb::Resume => "resume",
            Verb::Stop => "stop",
            Verb::Delete => "delete",
        }
    }

    /// The verb an `index.*` command's action names.
    pub fn parse(v: &Value) -> villa::Result<Verb> {
        match v["index"].as_str() {
            Some("pause") => Ok(Verb::Pause),
            Some("resume") => Ok(Verb::Resume),
            Some("stop") => Ok(Verb::Stop),
            Some("delete") => Ok(Verb::Delete),
            _ => Err(villa::Error::invalid("An index action names no verb.")),
        }
    }
}

fn action(verb: &str) -> villa::Result<Value> {
    Ok(json!({ "index": verb }))
}

bod::command! {
    id: "index.pause",
    title: "Pause the index",
    doc: "Stop filling the open project's index with vectors until it is resumed. The text search stays current.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Help, 2, 1),
    handler: |_cx, _args| action("pause"),
}

bod::command! {
    id: "index.resume",
    title: "Resume the index",
    doc: "Let the open project's index fill with vectors again.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Help, 2, 2),
    handler: |_cx, _args| action("resume"),
}

bod::command! {
    id: "index.stop",
    title: "Stop the index",
    doc: "Stop the open project's index until the next change of a file or a new index request.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action("stop"),
}

bod::command! {
    id: "index.delete",
    title: "Delete the index",
    doc: "Delete the open project's index after the user says yes. The files of the project stay.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action("delete"),
}

/// The task that keeps the open project's index current: it only reads and posts. Dropping it ends it.
pub struct Index {
    _watch: Option<saman::Task<()>>,
}

impl Index {
    /// No project: nothing is read.
    pub fn none() -> Index {
        Index { _watch: None }
    }

    /// The index of ROOT: one read at once, then one read at each change of the root's bus store. Each read is posted
    /// to the UI thread, whose [`Held`] decides if it is newer.
    pub fn open(link: &Link, root: String) -> Index {
        Index {
            _watch: Some(watch(link, root)),
        }
    }
}

/// The task: the first read, which names the index (its id is the hub's own, so a worktree's root finds its index too),
/// then a read at each delivery of `hrafn-state/<id>`.
fn watch(link: &Link, root: String) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:index-watch", async move {
        let Some(first) = status(&link, &root).await else {
            return;
        };
        let id = first.id.clone();
        link.tell(Msg::Index(Box::new(view(&root, first, None))));
        let store = format!("hrafn-state/{id}");
        let mut changes = link.hub().follow(&[store.as_str()]);
        while let Some(d) = changes.recv().await {
            let at = latest(d, || changes.try_recv().ok());
            // one read for the delivery, queued after it: its answer is at least as new as the change
            if let Some(a) = status(&link, &root).await {
                link.tell(Msg::Index(Box::new(view(&root, a, Some(at)))));
            }
        }
    })
}

/// `search/status` of ROOT. A read whose connection was lost before the answer is made again on the next one. None
/// when the hub did not answer it on a connection that stands, or the link ended.
async fn status(link: &Link, root: &str) -> Option<StatusAnswer> {
    let mut states = link.hub().watch_state();
    loop {
        let on = link.connection_of_a_call();
        let answer = link
            .hub()
            .call::<_, StatusAnswer>("search/status", &json!({ "root": root }), DEADLINE)
            .await;
        match answer {
            Ok(a) => return Some(a),
            Err(e) if e.kind() == villa::Kind::Unavailable && link.connection() != Some(on) => {
                while link.connection().is_none_or(|now| now == on) {
                    states.changed().await.ok()?;
                }
            }
            Err(e) => {
                tracing::warn!("the index's state was not read: {e}");
                return None;
            }
        }
    }
}

/// The place in the store that DELIVERY is: a change's cursor, or the head a resync names.
fn cursor_of(delivery: Delivery) -> Cursor {
    match delivery {
        Delivery::Change(c) => Cursor {
            store: c.store,
            instance_id: c.instance_id,
            version: c.version,
        },
        Delivery::Resync(r) => r.head,
    }
}

/// Where one read answers for FIRST and the deliveries that came while the last read ran (WAITING takes the next one,
/// none when none is queued): the newest of them. A read answers at least as new as the change it follows, so the ones in
/// between need none of their own.
fn latest(first: Delivery, mut waiting: impl FnMut() -> Option<Delivery>) -> Cursor {
    let mut at = cursor_of(first);
    while let Some(next) = waiting() {
        at = cursor_of(next);
    }
    at
}

fn view(root: &str, a: StatusAnswer, version: Option<Cursor>) -> View {
    let gaps = match a.coverage_errors.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} (and {} more)", rest.len()),
    };
    View {
        gaps,
        root: root.to_owned(),
        state: a.state,
        files: a.files,
        chunks: a.chunks,
        version,
    }
}

/// Run VERB for ROOT. The hub's answer is not read: the bus announces the new state. A delete asks first, through ASK,
/// and sends `confirm: true` only when the user answers yes; with nothing to ask through, the index stays.
pub fn control(
    link: &Link,
    verb: Verb,
    root: String,
    ask: Option<spurn::Ask>,
    notices: Arc<Notices>,
) {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:index-control", async move {
        let params = if verb == Verb::Delete {
            match confirmed(ask, &root).await {
                Ok(true) => json!({ "root": root, "confirm": true }),
                Ok(false) => return,
                Err(e) => return said(&notices, verb, &e.to_string()),
            }
        } else {
            json!({ "root": root })
        };
        if let Err(e) = link
            .hub()
            .call::<_, Value>(verb.method(), &params, DEADLINE)
            .await
        {
            said(&notices, verb, &e.to_string());
        }
    })
    .detach("a control ends with the hub's answer");
}

/// Whether the user said yes to deleting ROOT's index.
async fn confirmed(ask: Option<spurn::Ask>, root: &str) -> villa::Result<bool> {
    let Some(ask) = ask else {
        return Err(villa::Error::unavailable(
            "Nothing can ask you yet, so the index is kept.",
        ));
    };
    let q = spurn::Question::new(
        "Delete the index?",
        &format!("This deletes the search index of {root}. The files of the project stay."),
        vec![
            spurn::Choice::new("delete", "Delete the index"),
            spurn::Choice::new("keep", "Keep it"),
        ],
        "keep",
        None,
        spurn::Origin::User,
    )?;
    let a = ask.choose(q).await?;
    Ok(a.choice == "delete" && a.by == spurn::AnswerBy::User)
}

fn said(notices: &Notices, verb: Verb, why: &str) {
    notices.post(Notice {
        source: "editor".into(),
        level: tidindi::Level::Warning,
        life: Life::Session,
        title: "The index did not change".into(),
        text: format!("The index did not {}: {why}", verb.word()),
        key: Some(DedupTag("index-control".into())),
        ..Notice::default()
    });
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;
    use straumr::{Change, Delta, Reason, Resync, StoreId};

    fn change(version: u64) -> Delivery {
        Delivery::Change(Change::new(
            StoreId::from("hrafn-state/abc"),
            "i".to_owned(),
            version,
            None,
            Delta::Snapshot,
        ))
    }

    /// The deliveries that piled up behind one are one read, at the newest of them (a resync's head included).
    #[test]
    fn the_deliveries_that_wait_are_one_read_at_the_newest() {
        let mut queue: std::collections::VecDeque<Delivery> = (2..=5).map(change).collect();
        let at = latest(change(1), || queue.pop_front());
        assert_eq!(at.version, 5);
        assert!(queue.is_empty(), "all of them were taken");
        let head = Cursor {
            store: StoreId::from("hrafn-state/abc"),
            instance_id: "j".to_owned(),
            version: 1,
        };
        let mut queue = std::collections::VecDeque::from([Delivery::Resync(Resync {
            store: StoreId::from("hrafn-state/abc"),
            reason: Reason::InstanceChanged,
            head: head.clone(),
        })]);
        assert_eq!(latest(change(9), || queue.pop_front()), head);
        let none = || None;
        assert_eq!(
            latest(change(3), none).version,
            3,
            "nothing waits: the first"
        );
    }
}
