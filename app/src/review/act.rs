//! What the user does in a review and in the card of an undo: the commands, the keys, and what is asked of the hub for them.
//!
//! Each act that keeps or undoes something goes through [`App::review_hub_act`], which lets a key or a click pass only when
//! the newest state of its page was on the screen before it. A held key keeps and undoes nothing.

use std::future::Future;

use lykill::{KeyCode, KeyEvent, Named};
use mynd::Anchor;
use runstav::methods::review::{
    FileRefusal, Kept, NoUndo, PartState, ReviewItem, ReviewText, RunState, Turns, UndoAnswer,
    UndoRun,
};
use serde_json::{Value, json};
use smidja::{How, OpenOpts, Ref, TabId};
use tafl::AnyObj;

use super::feed::{Answer, Choice, Want};
use super::page::{self, RowLook};
use super::rows::{Group, Pick};
use super::tab::{self, Act, Did, TabView};
use super::text::Change;
use super::{CARD, Of, REVIEW, SHOW, View};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::Link;

/// Which part of a review or of a card has the keys of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keys {
    No,
    /// A question over the page: only its buttons take keys.
    Asks,
    Review,
    /// The text of the review: the keys act on a change.
    Change,
    Card,
}

impl Keys {
    pub(crate) fn in_review(self) -> bool {
        matches!(self, Keys::Review | Keys::Change)
    }
}

/// Whether the command ID is one of these pages.
pub(crate) fn is_act(id: &str) -> bool {
    id.starts_with("review.") || id.starts_with("undo.")
}

fn invalid(why: &str) -> villa::Error {
    villa::Error::invalid(why)
}

const NOTHING_HERE: &str = "Open a review first.";
const NO_CARD: &str = "Open the card of an undo first.";
const CHANGED: &str = "The file changed just now. Nothing was done.";

/// The answer of the hub has another shape. The error of the shape itself can have a part of a text in it.
fn odd(_: serde_json::Error) -> villa::Error {
    villa::Error::internal("The hub answered in a way that this editor does not know.")
}

/// What a command of a review asks of the hub.
enum Does {
    Call {
        method: &'static str,
        params: Value,
        did: Did,
    },
    Ask(Box<tab::Asks>),
    /// Each of these files, when it has the text of this hash still.
    KeepAll(Vec<(String, Option<String>)>),
}

impl From<Act> for Does {
    fn from(act: Act) -> Does {
        match act {
            Act::Call(method, params) => Does::Call {
                method,
                params,
                did: Did::Undone,
            },
            Act::Ask(asks) => Does::Ask(asks),
        }
    }
}

/// The files of SESSION whose text is the one that the list showed are kept. The others come back as refused.
async fn keep_all(
    link: Link,
    session: String,
    files: Vec<(String, Option<String>)>,
) -> villa::Result<Value> {
    let mut items: Vec<ReviewItem> = Vec::new();
    let mut refused: Vec<FileRefusal> = Vec::new();
    for (path, hash) in files {
        let params = json!({ "session": session, "path": path });
        let text: ReviewText = link.hub().call("review/file", &params, DEADLINE).await?;
        if text.hash == hash {
            items.push(tab::whole(&text));
        } else {
            refused.push(FileRefusal {
                path,
                refused: NoUndo::Changed,
            });
        }
    }
    let params = tab::keeps(&session, &items);
    let mut kept: Kept = link.hub().call("review/keep", &params, DEADLINE).await?;
    refused.append(&mut kept.refused);
    kept.refused = refused;
    serde_json::to_value(kept).map_err(|_| villa::Error::internal("An answer has no shape."))
}

impl App {
    /// The tab of the review or the card of window OS that has the keys, or that the window works in while the focus is
    /// nowhere.
    pub(crate) fn review_at(&self, os: u64) -> Option<u64> {
        let mut open = self.reviews.open.iter().filter(|(_, v)| v.os == os);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, _)| self.has_review_keys(os, **tab))
        };
        tab.map(|(tab, _)| *tab)
    }

    /// Whether the keys of window OS are in the review of tab TAB, its question included.
    pub(super) fn in_review(&self, os: u64, tab: u64) -> bool {
        let docs = self.docs.docs();
        let dialog = page::dialog(tab);
        let asks = docs.focused(os).and_then(|b| docs.tag(b));
        self.has_review_keys(os, tab) || asks.is_some_and(|t| *t == dialog)
    }

    pub(super) fn has_review_keys(&self, os: u64, tab: u64) -> bool {
        let docs = self.docs.docs();
        docs.focused(os)
            .is_some_and(|b| docs.is_in(b, &page::whole(tab)))
    }

    /// Which part of a review or a card has the keys of window OS.
    pub(crate) fn review_keys(&self, os: u64) -> Keys {
        let Some(tab) = self.review_at(os) else {
            return Keys::No;
        };
        let Some(v) = self.reviews.open.get(&tab) else {
            return Keys::No;
        };
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        match v.of {
            _ if v.drawn.ask.0.is_some() => Keys::Asks,
            Of::Card(_) => Keys::Card,
            Of::Review(_) if tag.is_some_and(|t| *t == page::text(tab)) => Keys::Change,
            Of::Review(_) => Keys::Review,
        }
    }

    /// The keys of window OS go to tab TAB: to its question, to its files, or to its text when that is all it shows.
    pub(crate) fn keys_to_review(&mut self, os: u64, tab: u64) {
        let Some(v) = self.reviews.open.get(&tab) else {
            return;
        };
        let text = !v.drawn.list && v.drawn.head.0.is_some();
        let asks = v.drawn.ask.0.is_some();
        self.keys_in_review(os, tab, asks, text || v.text_open);
    }

    fn keys_in_review(&mut self, os: u64, tab: u64, asks: bool, text: bool) {
        let docs = self.docs.documents();
        if asks {
            // the first button takes the focus that is nowhere
            docs.clear_focus(os);
        } else if text {
            docs.want_list(os, &page::text(tab));
        } else {
            docs.want_list(os, &page::files(tab));
        }
    }

    /// A question of V came or went: its first button has the keys, or the part that asked has them again.
    pub(super) fn review_home(&mut self, os: u64, tab: u64, v: &View) {
        let asks = v.drawn.ask.0.is_some();
        let text = match v.of {
            Of::Review(_) => !v.lines.is_empty(),
            Of::Card(_) => !v.drawn.list || v.text_open,
        };
        self.keys_in_review(os, tab, asks, text);
    }

    /// The command ID on the object ARG was pressed in window OS.
    pub(crate) fn review_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        self.review_act(os, id, arg)
            .unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The tab that a command in window OS on the object ARG is about.
    fn review_of(&self, os: u64, arg: Option<AnyObj>) -> Option<u64> {
        let mut open = self.reviews.open.iter().filter(|(_, v)| v.os == os);
        if let Some(it) = arg {
            return open.find(|(_, v)| v.has(it)).map(|(tab, _)| *tab);
        }
        self.review_at(os)
            .or_else(|| open.find(|(_, v)| v.front).map(|(tab, _)| *tab))
    }

    /// The command ID of a review or a card in window OS, on the object ARG or on what is selected.
    pub(crate) fn review_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        // an act is about what the hub said last
        self.sync_reviews();
        if id == "review.undo-all" {
            let session = self.undo_target(os)?;
            return self.open_card(os, &session, Choice::Session, None);
        }
        let none = if id.starts_with("undo.") {
            NO_CARD
        } else {
            NOTHING_HERE
        };
        let tab = self.review_of(os, arg).ok_or_else(|| invalid(none))?;
        let Some(mut v) = self.reviews.open.remove(&tab) else {
            return Ok(Changed::Nothing);
        };
        let done = self.review_view_act(os, tab, &mut v, (id, arg));
        self.reviews.open.insert(tab, v);
        match done? {
            Some(did) => Ok(did),
            None => self.review_hub_act(os, tab, id, arg),
        }
    }

    /// What the command ID changes in the view V itself; none when it is an act of the hub.
    fn review_view_act(
        &mut self,
        os: u64,
        tab: u64,
        v: &mut View,
        (id, arg): (&str, Option<AnyObj>),
    ) -> villa::Result<Option<Changed>> {
        let pick = arg.and_then(|a| v.pick_of(a)).or_else(|| v.pick.clone());
        match id {
            "review.select" => match pick {
                Some(Pick::Group(_)) => v.fold(pick, None),
                Some(pick) => {
                    v.choose(pick);
                    // the menu of a row does not move the list's own selection
                    (v.text_open, v.select) = (true, true);
                    // in a narrow page the text comes in the place of the files, which had the keys
                    if self.docs.docs().tagged(os, &page::text(tab)).is_empty() {
                        self.docs.documents().want_list(os, &page::text(tab));
                    }
                }
                None => {}
            },
            "review.fold" => v.fold(pick, None),
            "review.to-files" => {
                (v.text_open, v.dirty) = (false, true);
                self.docs.documents().want_list(os, &page::files(tab));
            }
            "review.part" => {
                let change = arg.and_then(|a| v.change_of(a));
                if let (Some(change), Some(path), Of::Review(t)) = (change, &v.file, &mut v.of) {
                    t.on = Some((path.clone(), change));
                    v.dirty = true;
                }
            }
            "review.not-reviewed" | "review.all" => {
                if let Of::Review(t) = &mut v.of {
                    (t.all, t.said) = (id == "review.all", None);
                    v.open.remove(&Group::Reviewed);
                    v.dirty = true;
                }
            }
            "review.no" => {
                match &mut v.of {
                    Of::Review(t) => t.asks = None,
                    Of::Card(c) => c.asks = None,
                }
                v.dirty = true;
            }
            "review.read-again" => self.reviews.feed.again(&v.agent.session),
            "review.tick" | "review.tick-this" => {
                let pick = match (id, &v.file) {
                    ("review.tick-this", Some(path)) => Some(Pick::File(path.clone())),
                    _ => pick,
                };
                self.tick_review(v, pick);
            }
            "review.close" => {
                let back = v.back;
                self.close_now(os, TabId(tab))
                    .map_err(|r| villa::Error::refused(r.to_string()))?;
                let snap = self.workbench.snapshot(&mut self.engine);
                if let Some(back) = back.filter(|t| snap.parts().tabs.contains_key(t)) {
                    self.go_back_to(os, back);
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(self.all_dirty()))
    }

    /// The box of PICK in the card V is checked, or it is not any more.
    fn tick_review(&self, v: &mut View, pick: Option<Pick>) {
        let (Some(pick), Some(stamp)) = (pick, v.stamp.clone()) else {
            return;
        };
        let Of::Card(c) = &v.of else {
            return;
        };
        let feed = &self.reviews.feed;
        let got = feed.peek(&Want::Card(v.agent.session.clone(), c.choice));
        let run = c.run.map(|op| feed.peek(&Want::Run(op)));
        let Some(card) = got.card() else {
            return;
        };
        let run = run.as_ref().and_then(|r| r.run());
        let mut new = c.clone();
        self.with_ctx(v, &stamp, &|_| String::new(), |ctx| {
            let paths = match &pick {
                Pick::File(path) => vec![path.clone()],
                Pick::Group(group) => super::card::paths(&new, card, run, ctx, *group),
                Pick::Note => Vec::new(),
            };
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            new.toggle(&paths, card, ctx, run);
        });
        (v.of, v.dirty) = (Of::Card(new), true);
    }

    /// Whether the key or the click that runs now came after the newest state of V was on the screen of window OS.
    fn saw_review(&self, os: u64, v: &View) -> bool {
        match self.agents_press_now() {
            Some((held, seen)) => !held && seen >= v.changed_at,
            None => self.review_seen(os) >= v.changed_at,
        }
    }

    /// The command ID of tab TAB that the hub does. It does nothing when the user did not see what is there now.
    fn review_hub_act(
        &mut self,
        os: u64,
        tab: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let Some(v) = self.reviews.open.get(&tab) else {
            return Ok(Changed::Nothing);
        };
        // to stop an undo is always right
        if (id != "undo.stop" && !self.saw_review(os, v)) || v.busy {
            // a held key says nothing
            if self.agents_press_now().is_some_and(|(held, _)| held) {
                return Ok(Changed::Nothing);
            }
            return Err(villa::Error::refused(
                "Nothing was done: the page changed just now, or it still works. Look, then press again.",
            ));
        }
        if self.agents_away() {
            return Err(villa::Error::unavailable("The hub is not connected."));
        }
        match &v.of {
            Of::Card(_) => self.card_act(os, tab, id),
            Of::Review(t) => {
                let change = arg.and_then(|a| v.change_of(a));
                let Some(does) = self.review_does(v, t, id, change)? else {
                    return Ok(Changed::Nothing);
                };
                self.do_review(os, tab, id, does)
            }
        }
    }

    /// What the command ID of the review V asks of the hub, for CHANGE or for the one that is chosen in it.
    fn review_does(
        &self,
        v: &View,
        t: &TabView,
        id: &str,
        change: Option<Change>,
    ) -> villa::Result<Option<Does>> {
        let session = v.agent.session.clone();
        let files = self.reviews.feed.peek(&Want::Files(session.clone()));
        let none = || invalid("Select a file first.");
        let call = |method, params, did| {
            Ok(Some(Does::Call {
                method,
                params,
                did,
            }))
        };
        match id {
            "review.keep-all" => {
                let rows = files
                    .files()
                    .map(|f| f.files.as_slice())
                    .unwrap_or_default();
                let of = |g: Group| rows.iter().filter(move |r| super::rows::group_of(r) == g);
                let keeps = of(Group::NotReviewed).map(|r| (r.path.clone(), r.hash.clone()));
                let keeps: Vec<_> = keeps.collect();
                if keeps.is_empty() {
                    return Err(invalid("Look at the files first: each of them needs it."));
                }
                return Ok(Some(Does::KeepAll(keeps)));
            }
            "review.yes" | "review.leave" => {
                let Some(asks) = &t.asks else {
                    return Ok(None);
                };
                let params = match id {
                    "review.leave" => asks.leave.clone(),
                    _ => Some(asks.yes.clone()),
                };
                let did = if asks.method == "review/take-back" {
                    Did::PutBack
                } else {
                    Did::Undone
                };
                let Some(params) = params else {
                    return Ok(None);
                };
                return call(asks.method, params, did);
            }
            _ => {}
        }
        let path = v.file.clone().ok_or_else(none)?;
        let got = self
            .reviews
            .feed
            .peek(&Want::Text(session.clone(), path.clone()));
        let text = got.text().ok_or_else(none)?;
        let change = change.or_else(|| t.on(text));
        let part = match change {
            Some(Change::Part(i)) => text.parts.get(i),
            _ => None,
        };
        let stamp = v.stamp.clone().ok_or_else(none)?;
        let undo = |act: Option<Act>| match act {
            Some(act) => Ok(Some(Does::from(act))),
            None => Err(invalid("This change cannot be undone here.")),
        };
        self.with_ctx(v, &stamp, &|_| String::new(), |ctx| match id {
            "review.keep" => {
                let open = part.is_none_or(|p| p.state == PartState::Open);
                let item = change.and_then(|c| tab::one(text, c)).filter(|_| open);
                let item = item.ok_or_else(|| invalid("This change is reviewed already."))?;
                call("review/keep", tab::keeps(&session, &[item]), Did::Kept)
            }
            "review.keep-file" => {
                let item = tab::whole(text);
                if item.parts.is_empty() && item.name.is_none() {
                    return Err(invalid("This file is reviewed already."));
                }
                call("review/keep", tab::keeps(&session, &[item]), Did::Kept)
            }
            "review.unkeep" => match part.map(|p| &p.state) {
                Some(PartState::Kept { keep }) => {
                    call("review/unkeep", json!({ "keep": keep }), Did::Kept)
                }
                _ => Err(invalid("This change is not reviewed yet.")),
            },
            "review.take-back" => match part.map(|p| &p.state) {
                Some(PartState::Undone { operation, .. }) => call(
                    "review/take-back",
                    json!({ "operation": operation, "also": [] }),
                    Did::PutBack,
                ),
                _ => Err(invalid("This change is not undone.")),
            },
            "review.undo" => undo(change.and_then(|c| tab::undo_one(text, c, ctx))),
            "review.undo-file" => undo(tab::undo_file(text, ctx)),
            "review.undo-both" => {
                let old = files.files().and_then(|f| tab::taken(t, &got, f));
                let old = old.map(|old| {
                    let want = Want::Text(session.clone(), old);
                    self.reviews.feed.peek(&want)
                });
                let old = old.as_ref().and_then(|o| o.text());
                undo(old.and_then(|old| tab::undo_both(text, old, ctx)))
            }
            _ => Err(villa::Error::unavailable("The editor cannot do this yet.")),
        })
    }

    /// The review in tab TAB does DOES, for the command ID of window OS.
    fn do_review(&mut self, os: u64, tab: u64, id: &str, does: Does) -> villa::Result<Changed> {
        let Some(v) = self.reviews.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        v.dirty = true;
        let session = v.agent.session.clone();
        let file = v.file.clone().unwrap_or_default();
        let Of::Review(t) = &mut v.of else {
            return Ok(Changed::Nothing);
        };
        (t.said, t.asks) = (None, None);
        let (method, params, did) = match does {
            Does::Ask(asks) => {
                t.asks = Some(asks);
                return Ok(self.all_dirty());
            }
            Does::KeepAll(files) => {
                let of = session.clone();
                self.ask_review(
                    (os, Some(tab)),
                    (id, &session),
                    move |link| keep_all(link, of, files),
                    move |app, value| {
                        let kept: Kept = serde_json::from_value(value).map_err(odd)?;
                        app.review_refused((os, tab), Did::Kept, "", &kept.refused, true);
                        Ok(())
                    },
                )?;
                return Ok(self.all_dirty());
            }
            Does::Call {
                method,
                params,
                did,
            } => (method, params, did),
        };
        // an answer that asks names no operation: it is the one that was asked about
        let of = params.get("operation").and_then(Value::as_u64);
        let call = move |link: Link| async move {
            link.hub().call::<_, Value>(method, &params, DEADLINE).await
        };
        self.ask_review((os, Some(tab)), (id, &session), call, move |app, value| {
            let (refused, ask, operation) = match method {
                "review/keep" => {
                    let kept: Kept = serde_json::from_value(value).map_err(odd)?;
                    (kept.refused, Vec::new(), None)
                }
                "review/unkeep" => {
                    if value != Value::Bool(true) {
                        return Err(invalid("This change was not marked as reviewed any more."));
                    }
                    (Vec::new(), Vec::new(), None)
                }
                _ => {
                    let a: UndoAnswer = serde_json::from_value(value).map_err(odd)?;
                    (a.refused, a.ask, a.operation.or(of))
                }
            };
            app.review_answered((os, tab), did, &file, (&refused, &ask, operation));
            Ok(())
        })?;
        Ok(self.all_dirty())
    }

    /// The hub did DID in tab TAB, but for the files REFUSED, or it asks about the later operations ASK first.
    fn review_answered(
        &mut self,
        (os, tab): (u64, u64),
        did: Did,
        file: &str,
        (refused, ask, operation): (&[FileRefusal], &[u64], Option<u64>),
    ) {
        if ask.is_empty() {
            self.review_refused((os, tab), did, file, refused, false);
            return;
        }
        let v = self.reviews.open.get_mut(&tab);
        if let Some(v) = v
            && let Of::Review(t) = &mut v.of
            && let (Did::PutBack, Some(op)) = (did, operation)
        {
            t.asks = Some(Box::new(tab::take_back_asks(op, ask, &v.agent.name)));
            v.dirty = true;
            return;
        }
        // the lines have another writer than the page said
        let changed = [FileRefusal {
            path: file.to_owned(),
            refused: NoUndo::NewWriter,
        }];
        self.review_refused((os, tab), did, file, &changed, false);
    }

    /// The hub did not do DID with the files REFUSED: the page says why, or a notice when the page is gone. GOES: the first
    /// of them is selected.
    fn review_refused(
        &mut self,
        (os, tab): (u64, u64),
        did: Did,
        file: &str,
        refused: &[FileRefusal],
        goes: bool,
    ) {
        let Some(first) = refused.first() else {
            return;
        };
        let path = if first.path.is_empty() {
            file
        } else {
            &first.path
        };
        let v = self.reviews.open.get_mut(&tab);
        let Some(v) = v.filter(|v| v.shows) else {
            let id = match did {
                Did::Kept => "review.keep",
                Did::Undone => "review.undo",
                Did::PutBack => "review.take-back",
            };
            self.command_failed_in(os, id, &villa::Error::refused(CHANGED));
            return;
        };
        if goes {
            v.choose(Pick::File(path.to_owned()));
            v.select = true;
        }
        if let Of::Review(t) = &mut v.of {
            t.said = Some((path.to_owned(), did, first.refused.clone()));
        }
        v.dirty = true;
    }

    /// The command ID of the card in tab TAB.
    fn card_act(&mut self, os: u64, tab: u64, id: &str) -> villa::Result<Changed> {
        let Some(v) = self.reviews.open.get(&tab) else {
            return Ok(Changed::Nothing);
        };
        let Of::Card(c) = &v.of else {
            return Err(invalid(NO_CARD));
        };
        let session = v.agent.session.clone();
        let feed = &self.reviews.feed;
        let got = c.run.map(|op| feed.peek(&Want::Run(op)));
        let run = got.as_ref().and_then(|g| g.run());
        let on = |of: fn(&RunState) -> bool| run.filter(|r| of(&r.run)).map(|r| r.operation);
        let (method, params) = match id {
            "undo.start" => {
                let live = run.is_some_and(|r| !matches!(r.run, RunState::Done { .. }));
                let card = feed.peek(&Want::Card(session.clone(), c.choice));
                let (Some(card), Some(stamp), false) = (card.card(), v.stamp.clone(), live) else {
                    return Ok(Changed::Nothing);
                };
                // a run whose state is not here yet can go on still
                if c.run.is_some() && run.is_none() {
                    return Ok(Changed::Nothing);
                }
                let start =
                    self.with_ctx(v, &stamp, &|_| String::new(), |ctx| c.start(card, ctx, run));
                let start = start.ok_or_else(|| invalid("Select a file first."))?;
                ("undo/start", start)
            }
            "undo.stop" | "undo.continue" => {
                let (method, op) = if id == "undo.stop" {
                    let runs = |s: &RunState| matches!(s, RunState::Running { .. });
                    ("undo/stop", on(runs))
                } else {
                    let stopped = |s: &RunState| matches!(s, RunState::Stopped { .. });
                    ("undo/continue", on(stopped))
                };
                let Some(op) = op else {
                    return Ok(Changed::Nothing);
                };
                (method, json!({ "operation": op }))
            }
            "undo.take-back" => {
                let ended = |s: &RunState| !matches!(s, RunState::Running { .. });
                let op = on(ended).ok_or_else(|| invalid("There is no undo to take back."))?;
                ("review/take-back", json!({ "operation": op, "also": [] }))
            }
            "undo.take-back-yes" => {
                let Some((op, also)) = &c.asks else {
                    return Ok(Changed::Nothing);
                };
                ("review/take-back", json!({ "operation": op, "also": also }))
            }
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        };
        let of = params.get("operation").and_then(Value::as_u64);
        if let Some(v) = self.reviews.open.get_mut(&tab) {
            if let Of::Card(c) = &mut v.of {
                c.asks = None;
            }
            v.dirty = true;
        }
        let call = move |link: Link| async move {
            link.hub().call::<_, Value>(method, &params, DEADLINE).await
        };
        self.ask_review((os, Some(tab)), (id, &session), call, move |app, value| {
            if matches!(method, "undo/stop" | "undo/continue") {
                let run: UndoRun = serde_json::from_value(value).map_err(odd)?;
                app.review_put(Want::Run(run.operation), Answer::Run(run));
                return Ok(());
            }
            let answer: UndoAnswer = serde_json::from_value(value).map_err(odd)?;
            match method {
                "undo/start" => app.undo_started(tab, &answer),
                _ => {
                    app.undo_taken_back(tab, of.unwrap_or_default(), answer);
                    Ok(())
                }
            }
        })?;
        Ok(self.all_dirty())
    }

    /// The undo of the card in tab TAB began as ANSWER says.
    fn undo_started(&mut self, tab: u64, answer: &UndoAnswer) -> villa::Result<()> {
        let v = self.reviews.open.get_mut(&tab);
        match (answer.operation, v) {
            (Some(op), Some(v)) => {
                if let Of::Card(c) = &mut v.of {
                    c.run = Some(op);
                }
                (v.dirty, v.left) = (true, None);
                Ok(())
            }
            // the notice of the undo says how it went
            (Some(_), None) => Ok(()),
            (None, _) => Err(villa::Error::refused(
                "The files changed just now. Nothing was undone.",
            )),
        }
    }

    /// The undo OP was taken back as ANSWER says, from the card in tab TAB.
    pub(crate) fn undo_taken_back(&mut self, tab: u64, op: u64, answer: UndoAnswer) {
        let Some(v) = self.reviews.open.get_mut(&tab) else {
            return;
        };
        let Of::Card(c) = &mut v.of else {
            return;
        };
        if answer.ask.is_empty() {
            c.starts_again(answer.refused);
            // a take-back of a run is a run of its own, and the card shows how far it is
            c.run = answer.operation.filter(|back| *back != op);
            v.left = Some(op);
        } else {
            c.asks = Some((op, answer.ask));
        }
        v.dirty = true;
    }

    /// MAKE asks the hub something for the command ID of window OS, about SESSION. THEN takes the answer, also when the tab
    /// is gone; one that failed is a notice. While it is on its way, TAB takes no other act.
    pub(crate) fn ask_review<F>(
        &mut self,
        (os, tab): (u64, Option<u64>),
        (id, session): (&str, &str),
        make: impl FnOnce(Link) -> F,
        then: impl FnOnce(&mut App, Value) -> villa::Result<()> + Send + 'static,
    ) -> villa::Result<()>
    where
        F: Future<Output = villa::Result<Value>> + Send + 'static,
    {
        let link = self.link.clone().filter(|l| l.connection().is_some());
        let link = link.ok_or_else(|| villa::Error::unavailable("The hub is not connected."))?;
        if let Some(v) = tab.and_then(|t| self.reviews.open.get_mut(&t)) {
            (v.busy, v.dirty) = (true, true);
        }
        let back = self.back_here();
        let pool = link.pool().clone();
        let call = make(link);
        let (id, session) = (id.to_owned(), session.to_owned());
        pool.spawn("app:review-act", async move {
            let answer = call.await;
            back.run(move |app| {
                if let Some(v) = tab.and_then(|t| app.reviews.open.get_mut(&t)) {
                    (v.busy, v.dirty) = (false, true);
                }
                app.reviews.feed.again(&session);
                if let Err(e) = answer.and_then(|value| then(app, value)) {
                    app.command_failed_in(os, &id, &e);
                }
                app.all_dirty();
            });
        })
        .detach("an act on a review ends with the hub's answer");
        Ok(())
    }

    /// The page KIND with the key KEY opens in window OS, or the tab that has it comes to the front.
    fn open_review_page(&mut self, os: u64, kind: &str, key: String) -> villa::Result<u64> {
        let before = self.current_tab(os);
        let page = Ref::Page {
            page_kind: kind.to_owned(),
            key: Some(key),
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        let none = || villa::Error::internal("The page has no place.");
        let tab = self.current_tab(os).ok_or_else(none)?;
        let v = self.reviews.open.get_mut(&tab.0).ok_or_else(none)?;
        if before != Some(tab) {
            v.back = before;
        }
        Ok(tab.0)
    }

    /// The review of the changes of SESSION opens in window OS.
    pub(crate) fn open_review(&mut self, os: u64, session: &str) -> villa::Result<Changed> {
        let tab = self.open_review_page(os, REVIEW, session.to_owned())?;
        self.keys_to(os, Some(TabId(tab)));
        Ok(self.all_dirty())
    }

    /// The card for an undo of CHOICE of SESSION opens in window OS; RUN is the undo that it goes on with.
    pub(crate) fn open_card(
        &mut self,
        os: u64,
        session: &str,
        choice: Choice,
        run: Option<u64>,
    ) -> villa::Result<Changed> {
        let tab = self.open_review_page(os, CARD, choice.key(session))?;
        let feed = &self.reviews.feed;
        if let Some(v) = self.reviews.open.get_mut(&tab)
            && let Of::Card(c) = &mut v.of
        {
            let ended = |op: u64| {
                let got = feed.peek(&Want::Run(op));
                let done = |r: &UndoRun| matches!(r.run, RunState::Done { .. });
                got.run().is_some_and(done)
            };
            match (run, c.run) {
                (Some(op), _) => (c.run, v.left) = (Some(op), None),
                // the user asks for an undo again after one that is done
                (None, Some(old)) if ended(old) => {
                    c.starts_again(Vec::new());
                    v.left = Some(old);
                }
                (None, _) => {}
            }
            v.dirty = true;
        }
        self.keys_to(os, Some(TabId(tab)));
        Ok(self.all_dirty())
    }

    /// The undo OP of CHOICE of SESSION is taken back from outside its card, which opens when there is more to say.
    pub(crate) fn take_back_undo(
        &mut self,
        os: u64,
        session: &str,
        choice: Choice,
        op: u64,
    ) -> villa::Result<()> {
        let call = move |link: Link| async move {
            let params = json!({ "operation": op, "also": [] });
            link.hub()
                .call::<_, Value>("review/take-back", &params, DEADLINE)
                .await
        };
        let of = session.to_owned();
        self.ask_review(
            (os, None),
            ("undo.take-back", session),
            call,
            move |app, value| {
                let answer: UndoAnswer = serde_json::from_value(value).map_err(odd)?;
                if answer.ask.is_empty() && answer.refused.is_empty() {
                    return Ok(());
                }
                app.open_card(os, &of, choice, Some(op))?;
                if let Some(tab) = app.current_tab(os) {
                    app.undo_taken_back(tab.0, op, answer);
                }
                Ok(())
            },
        )
    }

    /// The action of the notice of an undo: its card shows in window OS.
    pub(crate) fn show_undo(&mut self, os: u64, action: &str) -> Changed {
        let op = action.strip_prefix(SHOW).and_then(|n| n.parse().ok());
        let runs = self.reviews.feed.peek(&Want::Runs);
        let runs = runs.runs().map(|r| r.runs.as_slice()).unwrap_or_default();
        let Some(run) = runs.iter().find(|r| Some(r.operation) == op) else {
            return Changed::Nothing;
        };
        let (session, choice) = (run.session.clone(), Choice::of(&run.choice));
        self.open_card(os, &session, choice, op)
            .unwrap_or_else(|e| self.command_failed_in(os, "undo.show", &e))
    }

    /// `agent.undo`: the card for the last turn, or the last step, of an agent that changed files.
    pub(crate) fn undo_command(&mut self, os: u64, args: &Value) -> villa::Result<Changed> {
        let session = self.undo_target(os)?;
        if args.get("choice").and_then(Value::as_str) == Some("step") {
            let step = self.last_step(os, &session);
            let step = step.ok_or_else(|| {
                invalid("Open the conversation of the agent first: no step of it that changed a file shows.")
            })?;
            return self.open_card(os, &session, Choice::Step(step), None);
        }
        let of = session.clone();
        let call = move |link: Link| async move {
            let params = json!({ "session": of });
            link.hub()
                .call::<_, Value>("undo/turns", &params, DEADLINE)
                .await
        };
        let of = session.clone();
        self.ask_review(
            (os, None),
            ("agent.undo", &session),
            call,
            move |app, value| {
                let turns: Turns = serde_json::from_value(value).map_err(odd)?;
                let (turn, run) = crate::agents::last_turn(&turns)?;
                app.open_card(os, &of, Choice::Turn(turn), run).map(|_| ())
            },
        )?;
        Ok(self.all_dirty())
    }

    /// The agent that an undo command in window OS is about: the one of the review with the keys, else the one of the
    /// conversation or the panel.
    fn undo_target(&self, os: u64) -> villa::Result<String> {
        let v = self.review_of(os, None).map(|tab| &self.reviews.open[&tab]);
        match v {
            Some(v) => Ok(v.agent.session.clone()),
            None => self.agent_in(os),
        }
    }

    /// The key EV in window OS, when its keys are in a review or a card; none when that does nothing of its own with it.
    pub(crate) fn review_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let keys = self.review_keys(os);
        let tab = self.review_at(os)?;
        if keys == Keys::Asks {
            return self.review_ask_key(os, tab, ev);
        }
        // a key before this one in the same turn may have moved the selection
        self.sync_reviews();
        let plain = !ev.ctrl && !ev.alt && !ev.sup && !ev.shift;
        let named = match ev.key {
            KeyCode::Named(n) if plain => Some(n),
            _ => None,
        };
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        let tag = tag.map(str::to_owned);
        let has = |of: String| tag.as_ref().is_some_and(|t| *t == of);
        let (list, text) = (has(page::files(tab)), has(page::text(tab)));
        let button = has(page::button(tab));
        let space = crate::keys::typed(&ev).is_some_and(|t| t == " ");
        let v = self.reviews.open.get_mut(&tab)?;
        let on = v.pick.clone();
        let card = matches!(v.of, Of::Card(_));
        match named {
            Some(Named::Enter) if list => {
                if self.docs.docs().focus_unseen(os) {
                    return Some(Changed::Nothing);
                }
                if matches!(on, Some(Pick::Group(_))) {
                    v.fold(on, None);
                } else if v.drawn.head.0.is_some() {
                    (v.text_open, v.dirty) = (true, true);
                    self.docs.documents().want_list(os, &page::text(tab));
                }
                return Some(self.all_dirty());
            }
            Some(way @ (Named::Left | Named::Right)) if list => {
                v.fold(on, Some(way == Named::Right));
                return Some(self.all_dirty());
            }
            Some(Named::Escape | Named::Left) if text && v.drawn.list => {
                return Some(self.review_press(os, "review.to-files", None));
            }
            Some(way @ (Named::Up | Named::Down)) if text && !card => {
                if let Some(did) = self.step_review(os, tab, way == Named::Up) {
                    return Some(did);
                }
            }
            Some(Named::Enter | Named::Delete) if text && card => return Some(Changed::Nothing),
            Some(way @ (Named::Left | Named::Right)) if button => {
                let back = way == Named::Left;
                let docs = self.docs.documents();
                docs.walk_focus(os, back);
                let on = docs.focused(os).and_then(|b| docs.tag(b));
                if on.is_none_or(|t| *t != page::button(tab)) {
                    docs.walk_focus(os, !back);
                }
                return Some(self.all_dirty());
            }
            _ => {}
        }
        if space && card && (list || text) {
            let id = if list {
                "review.tick"
            } else {
                "review.tick-this"
            };
            return Some(self.review_press(os, id, None));
        }
        if space && list {
            if matches!(on, Some(Pick::Group(_)))
                && let Some(v) = self.reviews.open.get_mut(&tab)
            {
                v.fold(on, None);
            }
            return Some(self.all_dirty());
        }
        self.run_chord(b, os, ev)
    }

    /// The keys of the review in tab TAB act on the next change of its text, or on the one BEFORE it, and it comes to the
    /// top; none when there is no other one.
    fn step_review(&mut self, os: u64, tab: u64, before: bool) -> Option<Changed> {
        let v = self.reviews.open.get_mut(&tab)?;
        let path = v.file.clone()?;
        let want = Want::Text(v.agent.session.clone(), path.clone());
        let got = self.reviews.feed.peek(&want);
        let Of::Review(t) = &mut v.of else {
            return None;
        };
        let to = t.step(got.text()?, before)?;
        t.on = Some((path, to));
        v.dirty = true;
        let at = v.lines.iter().position(|(_, c)| *c == Some(to))?;
        let key = v.own_lines.get(at)?.1.key();
        let offset = kvardi::Lp(0.0);
        let group = page::text(tab);
        let docs = self.docs.documents();
        docs.put_list_at(os, &group, Anchor { key, offset });
        Some(self.all_dirty())
    }

    /// The key EV while a question stands over tab TAB: it is for the question's buttons only.
    fn review_ask_key(&mut self, os: u64, tab: u64, ev: KeyEvent) -> Option<Changed> {
        let back = match ev.key {
            // the button that has the keys, once a frame showed that it has them
            KeyCode::Named(Named::Enter) => return None,
            KeyCode::Named(Named::Escape) => return Some(self.review_press(os, "review.no", None)),
            KeyCode::Named(Named::Tab) => ev.shift,
            KeyCode::Named(Named::Left) => true,
            KeyCode::Named(Named::Right) => false,
            _ => return Some(Changed::Nothing),
        };
        let buttons: Vec<_> = {
            let docs = self.docs.docs();
            let tagged = docs.tagged(os, &page::dialog(tab));
            tagged.into_iter().filter(|b| docs.focusable(*b)).collect()
        };
        let docs = self.docs.documents();
        let at = docs.focused(os);
        let at = at.and_then(|f| buttons.iter().position(|b| *b == f));
        let n = buttons.len();
        let next = match at {
            Some(at) if back => (at + n - 1) % n,
            Some(at) => (at + 1) % n,
            None => 0,
        };
        if let Some(b) = buttons.get(next) {
            docs.set_focus(os, *b);
        }
        Some(self.all_dirty())
    }
}

impl View {
    /// The group PICK opens (OPEN), closes, or does what it did not (none). A file with "close" goes to its group.
    fn fold(&mut self, pick: Option<Pick>, open: Option<bool>) {
        let at = pick.and_then(|p| self.rows.iter().position(|(r, _)| *r == p));
        let Some(at) = at else {
            return;
        };
        let group = |at: usize| match (&self.rows[at].0, &self.rows[at].1.look.0) {
            (Pick::Group(g), RowLook::Group { open, .. }) => Some((*g, *open)),
            _ => None,
        };
        match (group(at), open) {
            (Some((g, is)), want) => {
                self.open.insert(g, want.unwrap_or(!is));
                (self.pick, self.select, self.dirty) = (Some(Pick::Group(g)), true, true);
            }
            (None, Some(false)) => {
                let over = (0..at).rev().find_map(group);
                if let Some((g, _)) = over {
                    self.choose(Pick::Group(g));
                    self.select = true;
                }
            }
            (None, _) => {}
        }
    }
}

macro_rules! review_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "review": $id })),
        }
    };
}

review_command!(
    "review.keep",
    "Keep the change",
    "Mark the change that the review points at as reviewed. The file stays as it is.",
    Palette
);
review_command!(
    "review.unkeep",
    "Mark the change as not reviewed",
    "Take the mark of a change that you kept away. The file stays as it is.",
    Palette
);
review_command!(
    "review.undo",
    "Undo the change",
    "Put the old text of the change that the review points at back into the file. You can take it back, but not when the text that goes looks like a password or key: then you are asked first.",
    Palette
);
review_command!(
    "review.keep-file",
    "Keep the file",
    "Mark all changes of the file that the review shows as reviewed.",
    Palette
);
review_command!(
    "review.undo-file",
    "Undo the changes of the file",
    "Put the old text back at all changes of the file that the review shows and that you did not review.",
    Palette
);
review_command!(
    "review.keep-all",
    "Keep all files that need no look",
    "Mark the changes of all files as reviewed, but for the files under Look at these first.",
    Palette
);
review_command!(
    "review.undo-all",
    "Undo all work of the agent\u{2026}",
    "Open the card that shows what an undo of all work of an agent does. No file changes before you press its button.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 7)
);
review_command!(
    "review.take-back",
    "Take the undo of the change back",
    "Put the text that an undo took away at this change into the file again.",
    Palette
);
review_command!(
    "review.undo-both",
    "Undo both files",
    "Undo a file and the new file that stands at its old place.",
    KeyOnly
);
review_command!(
    "review.yes",
    "Undo as the question says",
    "The button of a question of the review: undo also what the question names.",
    KeyOnly
);
review_command!(
    "review.leave",
    "Leave the lines of others",
    "The button of a question of the review: undo the file without the lines that others changed later.",
    KeyOnly
);
review_command!(
    "review.no",
    "Cancel the question",
    "The button of a question of the review: nothing changes.",
    KeyOnly
);
review_command!(
    "review.close",
    "Close the review",
    "Close the review or the card of an undo, and go back to the tab before it. An undo that runs goes on.",
    KeyOnly
);
review_command!(
    "review.read-again",
    "Read the changes again",
    "Ask the hub again for the changes that it could not say.",
    KeyOnly
);
review_command!(
    "review.select",
    "Show the file",
    "Show the changes of the file of this row.",
    KeyOnly
);
review_command!(
    "review.fold",
    "Open or close the group",
    "Show or hide the files of a group of the list.",
    KeyOnly
);
review_command!(
    "review.tick",
    "Select the file for the undo",
    "Select the file of this row, or all files of the group, or select them no more.",
    KeyOnly
);
review_command!(
    "review.tick-this",
    "Select this file for the undo",
    "Select the file whose text shows, or select it no more.",
    KeyOnly
);
review_command!(
    "review.part",
    "Point at the change",
    "The keys of the review act on this change.",
    KeyOnly
);
review_command!(
    "review.to-files",
    "Go back to the files",
    "Go from the text of a file back to the list of files.",
    KeyOnly
);
review_command!(
    "review.not-reviewed",
    "Show the changes that you did not review",
    "Show only the changes that you did not keep or undo yet.",
    Palette
);
review_command!(
    "review.all",
    "Show all changes of the agent",
    "Show the changes that you kept or undid too.",
    Palette
);
review_command!(
    "undo.start",
    "Undo the selected files",
    "Put the old text back into the files that are selected in the card. You can take the undo back, but for the files of which the card says that you cannot.",
    Palette
);
review_command!(
    "undo.stop",
    "Stop the undo",
    "Stop the undo that the card shows, after the file that it writes now.",
    Palette
);
review_command!(
    "undo.continue",
    "Continue the undo",
    "Go on with an undo that stopped.",
    Palette
);
review_command!(
    "undo.take-back",
    "Take the undo back",
    "Put the text that the undo of the card took away into the files again.",
    Palette
);
review_command!(
    "undo.take-back-yes",
    "Take the undo back with the later changes",
    "The button of the question of the card: the later changes that the question names go too.",
    KeyOnly
);
review_command!(
    "undo.show",
    "Show the undo",
    "Open the card of an undo that a notice or a conversation names.",
    KeyOnly
);

bod::command! {
    id: "agent.undo",
    title: "Undo the last work of the agent\u{2026}",
    doc: "Open the card that shows what an undo of the last turn of an agent does. No file changes before you press its button.",
    args: bod::ArgSpec {
        args: vec![bod::Arg {
            name: "choice".to_owned(),
            kind: bod::ArgKind::Choice,
            required: false,
            doc: "What the undo takes: `turn`, the last turn that changed files (this is the default), or `step`, the last step that did.".to_owned(),
        }],
    },
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Agents, 2, 6),
    handler: |_cx, _args| Ok(json!({ "review": "agent.undo" })),
}
