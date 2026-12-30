//! The page `Delete a text` (docs/guide/clipboard.md, docs/develop/history.md): it shows each place that has a text, and
//! deletes the text at the places that the user selects. Each window has one, in a tab.
//!
//! A page has the text and one [`Stage`]. What it shows was read for it: after a delete everything is looked at again, so the
//! page never says that a text is gone because somebody was asked to delete it. A delete goes on when its page closes.
//! The text is in no message and in no log.

mod made;
mod page;
mod places;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hulda::Secret;
use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::history::{ForgetTextParams, ForgottenText};
use runstav::path_text;
use serde_json::json;
use skra::{DocId, WriterId};
use smidja::{How, OpenOpts, Ref, TabId};
use tafl::{AnyObj, Engine, Obj};
use tidindi::{DedupTag, Level, Notice};

use self::page::{Core, Page};
use self::places::{Found, Local, Open, Place, Stores, hub_rows};
use crate::clipboard::owner::Act;
use crate::frame::{App, Changed};
use crate::link::Link;
use crate::parts::{ENTER, Says, plural};
use crate::strip::name_of;

pub(crate) use self::page::ForgetRow;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "forget";

/// How long the hub has to look through its stores and git, or to clean them: longer than for a question of a row.
const HUB_DEADLINE: Duration = Duration::from_secs(120);
/// How many files the hub is asked for the commits of.
const PATHS: usize = 200;
/// How many characters of the text the page shows at most.
const SHOWN: usize = 8;

const NO_WAY_BACK: &str = "There is no way back.";

type Text = Arc<Secret<String>>;

/// What a page does. The number is that of its work: an answer to an older one is dropped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The user types the text.
    Asks,
    Looks(u64),
    Shows,
    Deletes(u64),
}

/// What a delete did: the places that were selected, with the names of their rows, and those where the text did not go.
#[derive(Clone)]
struct Done {
    places: Vec<(Place, String)>,
    failed: Vec<Place>,
}

struct View {
    os: u64,
    core: Core,
    text: Text,
    /// The file that the text was taken from, and the tab that the keys go back to.
    from: Option<PathBuf>,
    back: Option<TabId>,
    stage: Stage,
    places: Vec<Found>,
    done: Option<Done>,
    /// The whole set that the user is asked about.
    asks: Option<PathBuf>,
    /// The state of the pieces that the row of the clipboard is from.
    pieces: Option<u64>,
    /// The window works in this tab.
    front: bool,
    drawn: Page,
    rows: Vec<ForgetRow>,
    own: Vec<(u64, Obj<ForgetRow>)>,
}

/// The pages of all windows, by their tab.
#[derive(Default)]
pub(crate) struct Forgets {
    open: BTreeMap<u64, View>,
    slab: Option<tafl::SlabId>,
    spare: Vec<Core>,
    spare_rows: Vec<Obj<ForgetRow>>,
    last: u64,
    /// The folder of what drgnx put aside before an update.
    pub(crate) backups: Option<PathBuf>,
}

impl Forgets {
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: PAGE.into(),
                path: Arc::from(&[][..]),
            })
        });
        Core {
            rows: e.list::<ForgetRow>(),
            page: e.write(tafl::Origin::Model, |w| w.insert(page::blank_page())),
            words: e.state(slab, String::new()),
        }
    }

    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }
}

/// The first characters of TEXT, never all of them.
fn shown(text: &str) -> String {
    let text = text.trim_start();
    let most = SHOWN.min(text.chars().count() / 2);
    let first = text.lines().next().unwrap_or_default();
    let first: String = first.chars().take(most).collect();
    format!("{first}\u{2026}")
}

impl View {
    /// The places that are selected.
    fn chosen(&self) -> Vec<Place> {
        let on = self.places.iter().filter(|f| f.on);
        on.map(|f| f.place.clone()).collect()
    }

    fn rows(&self) -> Vec<ForgetRow> {
        let last = self.places.len().saturating_sub(1);
        let mut before: Option<bool> = None;
        let mut out = Vec::with_capacity(self.places.len());
        for (i, f) in self.places.iter().enumerate() {
            let can = f.place.can();
            let heading = match (before == Some(can), can) {
                (true, _) => "",
                (false, true) => "drgnx deletes it here",
                (false, false) => "It stays here",
            };
            let says = match (can, f.on) {
                (true, true) => format!("{}, {}. Selected.", f.name, f.words),
                (true, false) => format!("{}, {}. Not selected.", f.name, f.words),
                (false, _) => format!("{}. It stays: {}.", f.name, f.words),
            };
            out.push(ForgetRow {
                heading: heading.to_owned(),
                below: before == Some(true) && !can,
                icon: f.icon,
                name: f.name.clone(),
                words: f.words.clone(),
                link: f.link.clone(),
                can,
                on: f.on,
                last: i == last,
                says,
            });
            before = Some(can);
        }
        out
    }

    /// What the page shows; ACT_KEY and BACK_KEY are the keys of its two buttons.
    fn page(&self, act_key: String, back_key: String) -> Page {
        let text = self.text.expose();
        let long = plural(text.chars().count(), "character");
        let shows = self.stage == Stage::Shows;
        let count = match self.places.len() {
            0 => long,
            n => format!("{long}, in {}", plural(n, "place")),
        };
        let none = match (self.stage, self.places.is_empty()) {
            (Stage::Asks, _) => "drgnx shows each place that has it before it deletes anything.",
            (_, false) => "",
            (Stage::Looks(_), _) => "drgnx looks for the text\u{2026}",
            (_, true) if self.done.is_some() => {
                "The text is gone from every place that drgnx looked at. Conversations with agents can still have it. If it is a key or a password, change it."
            }
            (_, true) => {
                "drgnx found this text at no place that it looked at. It does not look in conversations with agents."
            }
        };
        let foot = match (self.stage, &self.done) {
            (Stage::Asks | Stage::Looks(_), _) => Says::default(),
            (Stage::Deletes(_), _) => says("drgnx deletes the text\u{2026}", ""),
            (Stage::Shows, Some(done)) => {
                done.says(self.places.len(), self.places.iter().any(|f| f.on))
            }
            (Stage::Shows, None) if self.places.is_empty() => Says::default(),
            (Stage::Shows, None) => {
                let whole = self.places.iter().filter(|f| f.on && f.place.goes_whole());
                let more = match whole.count() {
                    0 => String::new(),
                    n => format!(
                        "At {} the whole text goes, not only what you look for.",
                        plural(n, "place")
                    ),
                };
                says(NO_WAY_BACK, &more)
            }
        };
        let set = |path: &PathBuf| {
            let (what, goes) = if name_of(path) == "replaced" {
                ("Delete all of these stores?", "All that is in them goes")
            } else {
                (
                    "Delete the whole set of backups?",
                    "All that drgnx kept before that update goes",
                )
            };
            Says::asks(what, format!("{goes}, not only this text. {NO_WAY_BACK}"))
        };
        let on = self.places.iter().filter(|f| f.on).count();
        let can = self.places.iter().any(|f| f.place.can());
        let said = match self.stage {
            Stage::Shows if self.done.is_some() => format!("{} {}", foot.what, foot.more),
            Stage::Shows if none.is_empty() => {
                format!("{}, {on} selected.", plural(self.places.len(), "place"))
            }
            _ => none.to_owned(),
        };
        Page {
            asks: self.stage == Stage::Asks,
            title: shown(text),
            count,
            none: none.to_owned(),
            foot,
            question: self.asks.as_ref().map(set).unwrap_or_default(),
            act: if can {
                format!("Delete in {}", plural(on, "place"))
            } else {
                String::new()
            },
            act_off: on == 0 || !shows,
            act_key,
            back: if self.done.is_some() {
                "Close"
            } else {
                "Cancel"
            }
            .to_owned(),
            back_key,
            said,
        }
    }

    /// A delete at the places CHOSEN, before it is done.
    fn goes_at(&self, chosen: &[Place]) -> Done {
        let places = self.places.iter().filter(|f| chosen.contains(&f.place));
        Done {
            places: places.map(|f| (f.place.clone(), f.name.clone())).collect(),
            failed: Vec::new(),
        }
    }
}

fn says(what: &str, more: &str) -> Says {
    Says {
        what: what.to_owned(),
        more: more.to_owned(),
        ..Says::default()
    }
}

impl Done {
    /// What went and what did not, by the names of the rows. The page shows LEFT places now; NEXT: some are selected.
    fn says(&self, left: usize, next: bool) -> Says {
        let names = |failed: bool| {
            let mut out: Vec<&str> = Vec::new();
            for (place, name) in &self.places {
                // the hub can have a row for each of its documents
                if self.failed.contains(place) == failed && !out.contains(&name.as_str()) {
                    out.push(name);
                }
            }
            out.join(", ")
        };
        let gone = |p: &&(Place, String)| !self.failed.contains(&p.0);
        let gone = self.places.iter().filter(gone).count();
        let fails = !self.failed.is_empty();
        let mut more = Vec::new();
        match left {
            _ if fails && gone > 0 => more.push(format!("Deleted: {}.", names(false))),
            _ if fails => {}
            0 => {}
            1 => more.push("It can still be at the place above.".to_owned()),
            n => more.push(format!("It can still be at the {n} places above.")),
        }
        if next {
            more.push(NO_WAY_BACK.to_owned());
        }
        let what = if fails {
            format!("Not deleted: {}. Try again.", names(true))
        } else {
            format!("Deleted in {}.", plural(gone, "place"))
        };
        Says {
            failed: fails,
            ..says(&what, &more.join(" "))
        }
    }
}

/// The hub looks for TEXT, or deletes it in the documents FILES; none when it did not answer.
async fn ask_hub(
    link: &Link,
    text: &Text,
    delete: bool,
    files: Vec<String>,
    copies: bool,
    paths: Vec<String>,
) -> Option<ForgottenText> {
    let params = ForgetTextParams {
        text: Secret::new(text.expose().clone()),
        writer: None,
        from_seq: None,
        delete,
        copies,
        files,
        paths,
    };
    let call = link
        .hub()
        .call::<_, ForgottenText>("history/forget-text", &params, HUB_DEADLINE);
    call.await
        .inspect_err(|e| tracing::warn!("the hub did not look for a text: {e}"))
        .ok()
}

/// The hub deletes what WRITER typed in the document DOC from its event FROM on; false when it did not.
pub(crate) async fn typing_gone(link: &Link, doc: DocId, writer: WriterId, from: u64) -> bool {
    let params = ForgetTextParams {
        text: Secret::new(String::new()),
        writer: Some(format!("{:032x}", u128::from_be_bytes(writer.0))),
        from_seq: Some(from),
        delete: true,
        copies: false,
        files: vec![format!("{:016x}", doc.0)],
        paths: Vec::new(),
    };
    let call = link
        .hub()
        .call::<_, ForgottenText>("history/forget-text", &params, HUB_DEADLINE);
    call.await
        .inspect_err(|e| tracing::warn!("the hub did not delete a lost text: {e}"))
        .is_ok()
}

impl App {
    /// Tab TAB of window OS has the page, in the document NAME.
    pub(crate) fn bind_forget(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(v) = self.forgets.open.get_mut(&tab) {
            v.os = os;
            return;
        }
        let core = self.forgets.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, core);
        let view = View {
            os,
            core,
            text: Arc::new(Secret::new(String::new())),
            from: None,
            back: None,
            stage: Stage::Asks,
            places: Vec::new(),
            done: None,
            asks: None,
            pieces: None,
            front: false,
            drawn: page::blank_page(),
            rows: Vec::new(),
            own: Vec::new(),
        };
        self.forgets.open.insert(tab, view);
    }

    /// Tab TAB is gone, and its page and the text with it.
    pub(crate) fn unbind_forget(&mut self, tab: u64) {
        let Some(v) = self.forgets.open.remove(&tab) else {
            return;
        };
        let (core, own) = (v.core, v.own);
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, core.rows, &own, &[]);
            for (_, o) in &own {
                o.update(w, |m| *m = page::blank_row());
            }
            core.page.update(w, |m| *m = page::blank_page());
            core.words.set(w, String::new());
        });
        self.forgets.spare_rows.extend(own.into_iter().map(|o| o.1));
        self.forgets.spare.push(core);
    }

    /// The tabs that have the page.
    pub(crate) fn forget_tabs(&self) -> Vec<u64> {
        self.forgets.open.keys().copied().collect()
    }

    /// Window OS closes: its page goes.
    pub(crate) fn close_forgets(&mut self, os: u64) {
        let open = self.forgets.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_forget(tab);
        }
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn forget_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &self.forgets.open {
            page::install(self.docs.documents(), &name(*tab), *tab, v.core);
        }
    }

    /// The tab of the page of window OS that has the keys, or that the window works in while the focus is nowhere.
    pub(crate) fn forget_at(&self, os: u64) -> Option<u64> {
        let mut open = self.forgets.open.iter().filter(|(_, v)| v.os == os);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, _)| self.has_forget_keys(os, **tab))
        };
        tab.map(|(tab, _)| *tab)
    }

    fn has_forget_keys(&self, os: u64, tab: u64) -> bool {
        let docs = self.docs.docs();
        let Some(b) = docs.focused(os) else {
            return false;
        };
        let mine = [page::group, page::list, page::button];
        docs.tag(b)
            .is_some_and(|t| mine.iter().any(|f| f(tab) == t))
            || docs
                .focus_press(os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("forget."))
    }

    /// The keys of window OS go to the page in tab TAB: to its field, or to its list.
    pub(crate) fn keys_to_forget(&mut self, os: u64, tab: TabId) {
        let asks = self.forgets.open.get(&tab.0);
        let asks = asks.is_some_and(|v| v.stage == Stage::Asks);
        let docs = self.docs.documents();
        if asks {
            docs.focus_field(os, &page::group(tab.0));
        } else {
            docs.want_list(os, &page::group(tab.0));
        }
    }

    /// `history.forget-text`: the page looks for the text that is selected in window OS, or asks for one.
    pub(crate) fn forget_command(&mut self, os: u64) -> villa::Result<Changed> {
        let docs = self.docs.documents();
        let Some(view) = docs.keys_view(os) else {
            if self.clip_at(os).is_some() {
                return Ok(self.clip_press(os, "clipboard.delete-everywhere", None));
            }
            return self.open_forget(os, None, None);
        };
        let text = docs.selected(view)?.map(|t| t.text);
        let from = self.file_of_view(view);
        self.open_forget(os, text, from)
    }

    /// The page of window OS shows where TEXT is, which is FROM a file; with no text the user types it there.
    pub(crate) fn open_forget(
        &mut self,
        os: u64,
        text: Option<String>,
        from: Option<PathBuf>,
    ) -> villa::Result<Changed> {
        let before = self.current_tab(os);
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        let Some(tab) = self.current_tab(os) else {
            return Ok(self.all_dirty());
        };
        let Some(v) = self.forgets.open.get_mut(&tab.0) else {
            return Err(villa::Error::internal("The page has no place."));
        };
        if before != Some(tab) {
            v.back = before;
        }
        (v.from, v.done, v.asks) = (from, None, None);
        match text.filter(|t| !t.trim().is_empty()) {
            Some(text) => self.look_for_text(tab.0, Arc::new(Secret::new(text))),
            None => (v.stage, v.places) = (Stage::Asks, Vec::new()),
        }
        self.keys_to(os, Some(tab));
        Ok(self.all_dirty())
    }

    fn stores(&self, text: Text, from: Option<PathBuf>) -> Stores {
        Stores {
            text,
            docs: self.docs.docs().store(),
            history: self.history.clone(),
            journals: self.unsaved.journals.clone(),
            backups: self.forgets.backups.clone(),
            from,
            drafts: Vec::new(),
        }
    }

    /// The page in tab TAB looks at every place for TEXT, off this thread: the disk, then the hub.
    fn look_for_text(&mut self, tab: u64, text: Text) {
        let number = self.forgets.number();
        let Some(v) = self.forgets.open.get_mut(&tab) else {
            return;
        };
        (v.text, v.stage, v.asks) = (Arc::clone(&text), Stage::Looks(number), None);
        v.places.clear();
        v.pieces = None;
        let (os, from) = (v.os, v.from.clone());
        self.docs.documents().clear_group(os, &page::group(tab));
        let mut stores = self.stores(Arc::clone(&text), from);
        stores.drafts = self.fields_with(text.expose());
        let unsaved = self.unsaved_texts();
        let docs = self.docs.docs();
        let mut open = Vec::new();
        for (path, doc) in self.open_texts() {
            let Ok(rope) = docs.text_doc(doc, |d| d.buffer().rope().clone()) else {
                continue;
            };
            open.push(Open {
                doc,
                unsaved: unsaved.contains(&path),
                path,
                text: Box::new(move || rope.to_vec()),
            });
        }
        let back = self.back_here();
        let started = saman::spawn_thread("app:forget-look", move |b| {
            let local = stores.look(b, open);
            back.run(move |app| app.looked_here(tab, number, local));
        });
        if let Err(e) = started {
            let all = (Place::HubKeeps, "The text".to_owned());
            let done = Done {
                places: vec![all],
                failed: Vec::new(),
            };
            self.no_thread(tab, done, &e);
        }
    }

    /// The work of the page in tab TAB has no thread: the page says that nothing of DONE was done.
    fn no_thread(&mut self, tab: u64, mut done: Done, e: &villa::Error) {
        tracing::error!("a text that is deleted has no thread: {e}");
        done.failed = done.places.iter().map(|p| p.0.clone()).collect();
        if let Some(v) = self.forgets.open.get_mut(&tab) {
            (v.stage, v.done) = (Stage::Shows, Some(done));
        }
    }

    /// The disk was looked at for the page in tab TAB: the hub is next, with the files that LOCAL names.
    fn looked_here(&mut self, tab: u64, number: u64, local: Local) {
        let v = self.forgets.open.get(&tab);
        let Some(v) = v.filter(|v| v.stage == Stage::Looks(number)) else {
            return;
        };
        let text = Arc::clone(&v.text);
        let Local { found, files } = local;
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            self.looked_all(tab, number, found, None);
            return;
        };
        let paths = files.iter().take(PATHS).map(path_text::encode).collect();
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:forget-look", async move {
            let told = ask_hub(&link, &text, false, Vec::new(), false, paths).await;
            back.run(move |app| app.looked_all(tab, number, found, told));
        })
        .detach("a look ends with the hub's answer");
    }

    fn looked_all(
        &mut self,
        tab: u64,
        number: u64,
        mut found: Vec<Found>,
        told: Option<ForgottenText>,
    ) {
        let v = self.forgets.open.get_mut(&tab);
        let Some(v) = v.filter(|v| v.stage == Stage::Looks(number)) else {
            return;
        };
        found.extend(hub_rows(told));
        found.sort_by_key(|f| f.place.rank());
        (v.places, v.stage) = (found, Stage::Shows);
        self.all_dirty();
    }

    /// The text goes at the selected places of the page in tab TAB. The editor's own come first: the hub reads them.
    fn delete_text(&mut self, os: u64, tab: u64) {
        let number = self.forgets.number();
        let Some(v) = self.forgets.open.get_mut(&tab) else {
            return;
        };
        let chosen = v.chosen();
        if v.stage != Stage::Shows || v.asks.is_some() || chosen.is_empty() {
            return;
        }
        let mut done = v.goes_at(&chosen);
        (v.stage, v.done) = (Stage::Deletes(number), None);
        let (text, from) = (Arc::clone(&v.text), v.from.clone());
        if chosen.contains(&Place::Clipboard) {
            self.forget_copies(os, text.expose());
            self.pieces.take(Act::Forget(text.expose().as_str().into()));
        }
        let hub = |p: &Place| match p {
            Place::Hub(id) => Some(id.clone()),
            _ => None,
        };
        let ids: Vec<String> = chosen.iter().filter_map(hub).collect();
        let copies: Vec<Place> = chosen
            .iter()
            .filter(|p| matches!(p, Place::Copies(_)))
            .cloned()
            .collect();
        // the fields of the chosen messages go first: their journals are forgotten by the delete
        let chosen_drafts: Vec<DocId> = chosen
            .iter()
            .filter_map(|p| match p {
                Place::Draft(doc) => Some(*doc),
                _ => None,
            })
            .collect();
        let fields = self.close_fields(&chosen_drafts);
        let open = self.open_texts().into_iter().collect();
        let stores = self.stores(Arc::clone(&text), from);
        let back = self.back_here();
        let lost = done.clone();
        let closed = chosen_drafts.clone();
        let started = saman::spawn_thread("app:forget", move |b| {
            drop(fields);
            done.failed = stores.delete(b, &chosen, &open);
            back.run(move |app| {
                app.fields_again(&chosen_drafts);
                app.delete_in_hub((tab, number), text, (ids, copies), done);
            });
        });
        if let Err(e) = started {
            self.fields_again(&closed);
            self.no_thread(tab, lost, &e);
        }
    }

    /// The hub deletes TEXT in the documents IDS, after the editor did.
    fn delete_in_hub(
        &mut self,
        of: (u64, u64),
        text: Text,
        (ids, copies): (Vec<String>, Vec<Place>),
        mut done: Done,
    ) {
        if ids.is_empty() && copies.is_empty() {
            self.deleted(of, done);
            return;
        }
        let mut in_hub: Vec<Place> = ids.iter().cloned().map(Place::Hub).collect();
        let copied = !copies.is_empty();
        in_hub.extend(copies);
        let copies = copied;
        let Some(link) = self.link.clone() else {
            done.failed.extend(in_hub);
            self.deleted(of, done);
            return;
        };
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:forget", async move {
            let mut clean = false;
            // a reader of the hub's store can hold its old pages one time
            for _ in 0..2 {
                let told = ask_hub(&link, &text, true, ids.clone(), copies, Vec::new()).await;
                clean = told.as_ref().is_some_and(|t| t.clean);
                if clean || told.is_none() {
                    break;
                }
            }
            if !clean {
                done.failed.extend(in_hub);
            }
            back.run(move |app| app.deleted(of, done));
        })
        .detach("a delete ends with the hub's answer");
    }

    /// A delete ended: its page looks at every place again. Without the page a notice says what failed.
    fn deleted(&mut self, (tab, number): (u64, u64), done: Done) {
        self.clip.read_again();
        let v = self.forgets.open.get_mut(&tab);
        if let Some(v) = v.filter(|v| v.stage == Stage::Deletes(number)) {
            let text = Arc::clone(&v.text);
            v.done = Some(done);
            self.look_for_text(tab, text);
            self.all_dirty();
            return;
        }
        if !done.failed.is_empty() {
            let says = done.says(0, false);
            self.notices.post(Notice {
                source: "editor".into(),
                level: Level::Warning,
                title: "The text is not deleted at all places".to_owned(),
                text: format!("{} {}", says.what, says.more).trim_end().to_owned(),
                key: Some(DedupTag("forget-text".to_owned())),
                ..Notice::default()
            });
        }
    }

    /// The whole set that the page in tab TAB asks about goes.
    fn delete_set(&mut self, tab: u64) {
        let number = self.forgets.number();
        let Some(v) = self.forgets.open.get_mut(&tab) else {
            return;
        };
        let Some(path) = v.asks.take() else {
            return;
        };
        let place = Place::Set(path.clone());
        let mut done = v.goes_at(std::slice::from_ref(&place));
        (v.stage, v.done) = (Stage::Deletes(number), None);
        let back = self.back_here();
        let lost = done.clone();
        let started = saman::spawn_thread("app:forget-set", move |b| {
            if let Err(e) = eitri::fs::remove_dir_all(b, &path) {
                tracing::warn!("a backup was not deleted: {e}");
                done.failed.push(place);
            }
            back.run(move |app| app.deleted((tab, number), done));
        });
        if let Err(e) = started {
            self.no_thread(tab, lost, &e);
        }
    }

    /// The command ID on the row ARG was pressed in window OS.
    pub(crate) fn forget_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let done = self.forget_act(os, id, arg);
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The command ID of the page in window OS, on the row ARG or on the selected one.
    pub(crate) fn forget_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let here = self.forgets.open.iter().find(|(_, v)| v.os == os);
        let Some(tab) = self.forget_at(os).or(here.map(|(tab, _)| *tab)) else {
            return Err(villa::Error::invalid(
                "The page is not open in this window.",
            ));
        };
        let group = page::group(tab);
        let row = arg.or_else(|| {
            let docs = self.docs.docs();
            docs.chosen_item(&mut self.engine, os, &group)
        });
        let Some(v) = self.forgets.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        let at = row.and_then(|o| v.own.iter().position(|(_, mine)| mine.erase() == o));
        let free = v.stage == Stage::Shows && v.asks.is_none();
        match id {
            "forget.look" => {
                let words = self.engine.peek(v.core.words);
                if v.stage != Stage::Asks || words.trim().is_empty() {
                    return Ok(Changed::Nothing);
                }
                let core = v.core;
                self.engine
                    .write(tafl::Origin::User, |w| core.words.set(w, String::new()));
                self.look_for_text(tab, Arc::new(Secret::new(words)));
                self.docs.documents().want_list(os, &group);
            }
            "forget.choose" => {}
            "forget.toggle" => {
                let places = &mut v.places;
                let place = at.and_then(|i| places.get_mut(i));
                if let Some(f) = place.filter(|f| free && f.place.can()) {
                    f.on = !f.on;
                    v.done = None;
                }
            }
            "forget.set" => {
                let place = at.and_then(|i| v.places.get(i)).filter(|_| free);
                if let Some(Place::Set(path)) = place.map(|f| &f.place) {
                    v.asks = Some(path.clone());
                    // the answer that changes nothing takes the keyboard
                    self.docs.documents().clear_focus(os);
                }
            }
            "forget.set-yes" => {
                self.delete_set(tab);
                self.docs.documents().want_list(os, &group);
            }
            "forget.yes" => self.delete_text(os, tab),
            "forget.back" if v.asks.take().is_some() => {
                self.docs.documents().want_list(os, &group);
            }
            "forget.back" => {
                let back = v.back;
                self.close_now(os, TabId(tab))
                    .map_err(|r| villa::Error::refused(r.to_string()))?;
                let snap = self.workbench.snapshot(&mut self.engine);
                let back = back.filter(|t| snap.parts().tabs.contains_key(t));
                if let Some(back) = back {
                    self.go_back_to(os, back);
                }
            }
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(self.all_dirty())
    }

    /// The next or the previous row of the page in window OS.
    pub(crate) fn forget_step(&mut self, b: &saman::Blocking, os: u64, back: bool) -> Changed {
        let way = if back { Named::Up } else { Named::Down };
        let ev = KeyEvent::plain(KeyCode::Named(way));
        self.docs.documents().key(b, &mut self.engine, os, ev);
        self.all_dirty()
    }

    /// The key EV in window OS, when its keys are in the page; none when the page does nothing of its own with it.
    pub(crate) fn forget_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let tab = self.forget_at(os)?;
        let plain = !ev.ctrl && !ev.alt && !ev.sup && !ev.shift;
        let named = match ev.key {
            KeyCode::Named(n) if plain => Some(n),
            _ => None,
        };
        let docs = self.docs.documents();
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        let has = |tag: String| at.is_some_and(|t| *t == tag);
        let (list, button) = (has(page::list(tab)), has(page::button(tab)));
        let field = docs.text_focused(os);
        match named {
            Some(Named::Enter) if field => {
                return Some(self.forget_press(os, "forget.look", None));
            }
            Some(Named::Enter) if list => {
                if docs.focus_unseen(os) {
                    return Some(Changed::Nothing);
                }
                return Some(self.forget_press(os, "forget.set", None));
            }
            Some(way @ (Named::Left | Named::Right)) if button => {
                let back = way == Named::Left;
                docs.walk_focus(os, back);
                let on = docs.focused(os).and_then(|b| docs.tag(b));
                if on.is_none_or(|t| *t != page::button(tab)) {
                    docs.walk_focus(os, !back);
                }
                return Some(self.all_dirty());
            }
            _ => {}
        }
        if list && crate::keys::typed(&ev).is_some_and(|t| t == " ") {
            return Some(self.forget_press(os, "forget.toggle", None));
        }
        self.run_chord(b, os, ev)
    }

    /// Each page shows what is so now; whether one of them changed.
    pub(crate) fn sync_forgets(&mut self) -> bool {
        let mut changed = false;
        for tab in self.forget_tabs() {
            let Some(mut v) = self.forgets.open.remove(&tab) else {
                continue;
            };
            let os = v.os;
            v.front = self.current_tab(os) == Some(TabId(tab));
            // the tab with the keys is the one that its window works in
            let moves = !v.front && self.has_forget_keys(os, tab);
            v.front |= moves;
            changed |= moves | self.sync_forget(&mut v);
            self.forgets.open.insert(tab, v);
            if moves {
                self.work_in_tab(os, TabId(tab));
            }
        }
        changed
    }

    fn sync_forget(&mut self, v: &mut View) -> bool {
        if v.stage == Stage::Shows && v.pieces != Some(self.pieces.revision()) {
            v.pieces = Some(self.pieces.revision());
            self.look_at_pieces(v);
        }
        let mut changed = false;
        let rows = v.rows();
        if rows != v.rows {
            v.rows.clone_from(&rows);
            self.write_places(v, rows);
            changed = true;
        }
        let act_key = self.chord_of("forget.yes").replace("Enter", ENTER);
        let back_key = self.chord_of("forget.back").replace("Escape", "Esc");
        let page = v.page(act_key, back_key);
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        changed
    }

    /// The row of the clipboard says what the pieces have now: they are in memory, and a piece that could not be deleted
    /// comes back.
    fn look_at_pieces(&self, v: &mut View) {
        let text = v.text.expose();
        let words = match self.pieces.with_text(text) {
            0 if self.pieces.clipboard_holds(text) => Some("what you copied last".to_owned()),
            0 => None,
            n => Some(plural(n, "piece")),
        };
        let mut rows = self.pieces.rows().into_iter();
        let stays = rows.any(|p| {
            p.text.contains(text.as_str()) && self.pieces.could_not_delete(p.id).is_some()
        });
        if let Some(done) = v.done.as_mut().filter(|_| stays) {
            let clipboard = |p: &Place| *p == Place::Clipboard;
            if done.places.iter().any(|(p, _)| clipboard(p)) && !done.failed.iter().any(clipboard) {
                done.failed.push(Place::Clipboard);
            }
        }
        let at = v.places.iter().position(|f| f.place == Place::Clipboard);
        match (words, at) {
            (Some(words), Some(i)) => v.places[i].words = words,
            (Some(words), None) => {
                let row = Found::new(Place::Clipboard, "clipboard", "Clipboard", words);
                v.places.insert(0, row);
            }
            (None, Some(i)) => {
                v.places.remove(i);
            }
            (None, None) => {}
        }
    }

    fn write_places(&mut self, v: &mut View, rows: Vec<ForgetRow>) {
        let (spare, list) = (&mut self.forgets.spare_rows, v.core.rows);
        let old = std::mem::take(&mut v.own);
        v.own = self.engine.write(tafl::Origin::Model, |w| {
            let mut own = Vec::with_capacity(rows.len());
            for (i, row) in rows.into_iter().enumerate() {
                let held = old.get(i).map(|(_, o)| *o).or_else(|| spare.pop());
                let o = match held {
                    Some(o) => {
                        o.update(w, |m| *m = row);
                        o
                    }
                    None => w.insert(row),
                };
                own.push((i as u64, o));
            }
            crate::models::order(w, list, &old, &own);
            for (_, o) in old.iter().skip(own.len()) {
                o.update(w, |m| *m = page::blank_row());
                spare.push(*o);
            }
            own
        });
    }

    /// What the page of window OS shows, for a test and a picture: whether it is at rest, and each row with its heading
    /// and its box.
    #[doc(hidden)]
    pub fn forget_rows(&self, os: u64) -> Option<(bool, Vec<String>)> {
        let v = self.forgets.open.values().find(|v| v.os == os)?;
        let rows = v.rows.iter().map(|r| {
            let sign = match (r.can, r.on) {
                (true, true) => "[x]",
                (true, false) => "[ ]",
                (false, _) => "-",
            };
            format!("{sign} {}: {}", r.name, r.words)
        });
        Some((v.stage == Stage::Shows, rows.collect()))
    }
}

macro_rules! forget_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            handler: |_cx, _args| Ok(json!({ "forget": $id })),
        }
    };
}

forget_command!(
    "history.forget-text",
    "Delete a text everywhere",
    "Show each place where drgnx has the selected text (the Clipboard, the histories of files, the hub, the kept texts), and delete it at the places that you select. With no selection you type the text.",
    Palette
);
forget_command!(
    "forget.look",
    "Look for the text",
    "Show each place that has the text that you typed.",
    KeyOnly
);
forget_command!(
    "forget.choose",
    "Select the place",
    "Select the row that was clicked.",
    KeyOnly
);
forget_command!(
    "forget.toggle",
    "Delete the text there, or not",
    "Turn the box of the selected place on or off.",
    KeyOnly
);
forget_command!(
    "forget.set",
    "Delete the whole set",
    "Ask before a whole backup that drgnx made goes. drgnx does not look into a backup.",
    KeyOnly
);
forget_command!(
    "forget.set-yes",
    "Say yes to the delete of the set",
    "Say yes to the question before a whole backup goes.",
    KeyOnly
);
forget_command!(
    "forget.yes",
    "Delete the text",
    "Delete the text at the places whose box is on. There is no way back.",
    KeyOnly
);
forget_command!(
    "forget.back",
    "Leave the page",
    "Say no to the question, or close the page and go back to the text.",
    KeyOnly
);
forget_command!(
    "forget.next",
    "Next place",
    "Select the row below.",
    KeyOnly
);
forget_command!(
    "forget.previous",
    "Previous place",
    "Select the row above.",
    KeyOnly
);
