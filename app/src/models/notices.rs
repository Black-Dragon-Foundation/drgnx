//! The notices as the chrome shows them. The one store is `tidindi::Notices` (dedup, a ring of 200, a cap of 100 per
//! source, and a `version` that every change raises). The chrome's lists are a window of it, rebuilt when the version
//! moved: a window of an older version is a miss, never a stale list ([[fresh-over-cached]]). [`NoticeRow`] is that
//! window's row, a view of one notice that nothing edits: [`Rows::sync`] is its only writer, and it never invents a
//! notice. (A `Notice` model would be a second store, so none exists: `notices_have_one_store`.)

use std::sync::Arc;

use tafl::{Engine, Formula, InstanceKey, List, Obj, Origin, Rd, Stage, State};
use tidindi::{Entry, Notices};

/// How many notices the list shows.
pub const SHOWN: usize = 50;

/// How many toasts show at most, newest first.
pub const TOASTS: usize = 3;

tafl::model! {
    /// One notice of the window, as a document reads it.
    pub struct NoticeRow {
        pub id: u64,
        pub level: String,
        pub source: String,
        pub title: String,
        pub text: String,
        pub count: u32,
        /// `level: title (×N): text`: what search, copy and a screen reader read.
        pub line: String,
        /// The command that acts on the notice, when it has one.
        pub command: Option<String>,
        /// The words of its button, and the command of it; both empty when it has none.
        pub action_label: String,
        pub action: String,
        /// The words of a second button that only takes the notice away (empty: it has none).
        pub later: String,
        /// The path that the notice names, on one line of its own under the words; empty when it names none.
        pub path: String,
    }
}

/// The commands that a notice's button runs in the window that shows it. A notice of the hub can name others: those have
/// no button here.
const BUTTONS: [&str; 9] = [
    "agent.next-needs-you",
    "agent.copy-draft",
    "agent.copy-setup",
    "file.open-unsaved",
    "file.open-changed",
    "file.show-kept",
    "places.forget-now",
    "window.close",
    COPY_PATH,
];
/// The command that copies the path of a notice. The path is the last line of the text of a notice that has it.
pub(crate) const COPY_PATH: &str = "notices.copy-path";
/// The start of the command that opens the project whose folder comes after it, as path text.
pub(crate) const OPEN_PROJECT: &str = "project.open:";
/// The command of the second button.
const LATER: [&str; 1] = ["notices.dismiss"];

fn row_of(e: &Entry) -> NoticeRow {
    let starts = [
        OPEN_PROJECT,
        crate::review::SHOW,
        crate::agents::SHOW_AGENT,
        crate::rules::REMOVE,
        crate::rules::RESTORE,
    ];
    let button = |id: &str| BUTTONS.contains(&id) || starts.iter().any(|s| id.starts_with(s));
    let later = |id: &str| LATER.contains(&id);
    let of = |has: &dyn Fn(&str) -> bool, f: fn(&tidindi::Action) -> &String| {
        let mut all = e.notice.actions.iter();
        all.find(|a| has(&a.id) && !a.label.is_empty())
            .map(f)
            .cloned()
            .unwrap_or_default()
    };
    let action = of(&button, |a| &a.id);
    let whole = e.notice.text.as_str();
    let (text, path) = match whole.rsplit_once('\n') {
        Some(parts) if action == COPY_PATH => parts,
        _ => (whole, ""),
    };
    NoticeRow {
        id: e.id.0,
        level: e.notice.level.name().to_owned(),
        source: e.notice.source.clone(),
        title: e.notice.title.clone(),
        text: text.to_owned(),
        path: path.to_owned(),
        count: e.count,
        line: e.line(),
        command: e.notice.command.clone(),
        action_label: of(&button, |a| &a.label),
        action,
        later: of(&later, |a| &a.label),
    }
}

/// The two lists (the notice list and the toasts) and the version they are of.
#[derive(Clone, Copy)]
pub struct Rows {
    /// The newest [`SHOWN`] notices, newest first.
    pub list: List<NoticeRow>,
    /// The newest [`TOASTS`], newest first.
    pub toasts: List<NoticeRow>,
    /// The `tidindi` version the lists are of.
    pub version: State<u64>,
    /// How many notices the list keeps, and how many toasts show ([`Rows::limit`]).
    listed: usize,
    toasted: usize,
    /// The list's rows by id, for the writer.
    held: Formula<Vec<(u64, Obj<NoticeRow>)>>,
    held_toasts: Formula<Vec<(u64, Obj<NoticeRow>)>>,
    shown: Formula<Vec<NoticeRow>>,
    shown_toasts: Formula<Vec<NoticeRow>>,
}

impl Rows {
    pub fn new(e: &mut Engine) -> Rows {
        let slab = e.slab(InstanceKey {
            doc: "notices".into(),
            path: Arc::from(&[][..]),
        });
        let (list, toasts) = (e.list::<NoticeRow>(), e.list::<NoticeRow>());
        let held = |l: List<NoticeRow>| {
            move |r: &Rd| -> Vec<(u64, Obj<NoticeRow>)> {
                let n = l.len(r);
                l.window(r, 0..n)
                    .iter()
                    .map(|o| (o.id(r), o))
                    .collect::<Vec<_>>()
            }
        };
        let held_list = e.formula(slab, Stage::Formula, held(list));
        let held_toasts = e.formula(slab, Stage::Formula, held(toasts));
        let shown_of = |l: List<NoticeRow>| {
            move |r: &Rd| -> Vec<NoticeRow> {
                let n = l.len(r);
                l.window(r, 0..n).iter().map(|o| o.get(r)).collect()
            }
        };
        let shown = e.formula(slab, Stage::Formula, shown_of(list));
        let shown_toasts = e.formula(slab, Stage::Formula, shown_of(toasts));
        Rows {
            list,
            toasts,
            version: e.durable(slab, 0),
            listed: SHOWN,
            toasted: TOASTS,
            held: held_list,
            held_toasts,
            shown,
            shown_toasts,
        }
    }

    /// The notice list's rows now, newest first.
    pub fn rows(&self, e: &mut Engine) -> Vec<NoticeRow> {
        e.pull(self.shown)
    }

    /// The toasts' rows now, newest first.
    pub fn toast_rows(&self, e: &mut Engine) -> Vec<NoticeRow> {
        e.pull(self.shown_toasts)
    }

    /// The id of the notice that the toast object O shows (none: it is no toast now).
    pub fn id_of(&self, e: &mut Engine, o: Obj<NoticeRow>) -> Option<u64> {
        e.pull(self.held_toasts)
            .iter()
            .find(|(_, x)| x.erase() == o.erase())
            .map(|(id, _)| *id)
    }

    /// The object of the toast that shows the notice ID.
    pub(crate) fn toast(&self, e: &mut Engine, id: u64) -> Option<Obj<NoticeRow>> {
        let held = e.pull(self.held_toasts);
        held.iter().find(|(n, _)| *n == id).map(|(_, o)| *o)
    }

    /// The list keeps LISTED notices and SHOWN toasts show, from the next [`sync`](Self::sync) on.
    pub fn limit(&mut self, e: &mut Engine, listed: usize, shown: usize) {
        if (self.listed, self.toasted) == (listed, shown) {
            return;
        }
        (self.listed, self.toasted) = (listed, shown);
        // no version of the notices is this one: the next sync makes the lists again
        let version = self.version;
        e.write(Origin::Model, |wr| version.set(wr, u64::MAX));
    }

    /// The one writer: bring the lists to the list NOTICES now holds, when its version moved. True when they changed.
    pub fn sync(&self, e: &mut Engine, notices: &Notices) -> bool {
        if e.peek(self.version) == notices.version() {
            return false;
        }
        let w = notices.window(0, self.listed);
        self.reconcile(e, self.list, self.held, &w.entries);
        let toasts: Vec<Entry> = w.entries.iter().take(self.toasted).cloned().collect();
        self.reconcile(e, self.toasts, self.held_toasts, &toasts);
        e.write(Origin::Model, |wr| self.version.set(wr, w.version));
        true
    }

    /// LIST holds the rows of WANT, in order: a row of a notice that is gone is removed, a new one inserted, a changed
    /// one patched in place, and one out of place moved.
    fn reconcile(
        &self,
        e: &mut Engine,
        list: List<NoticeRow>,
        held: Formula<Vec<(u64, Obj<NoticeRow>)>>,
        want: &[Entry],
    ) {
        let have = e.pull(held);
        e.write(Origin::Model, |w| {
            // a notice that is on the list already keeps its object (its row is patched); a new one gets one
            let objs: Vec<(u64, Obj<NoticeRow>)> = want
                .iter()
                .map(|entry| {
                    let row = row_of(entry);
                    match have.iter().find(|(id, _)| *id == entry.id.0) {
                        Some((id, o)) => {
                            o.update(w, |m| *m = row);
                            (*id, *o)
                        }
                        None => (entry.id.0, w.insert(row)),
                    }
                })
                .collect();
            crate::models::order(w, list, &have, &objs);
        });
    }
}
