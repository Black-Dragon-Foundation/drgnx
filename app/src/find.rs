//! Find in file (docs/guide/typing.md, "Find in a file"; docs/develop/text-pane.md). The card of a tab has a field;
//! what is typed is looked for through the whole text, on a thread of its own when the text is large. The view marks
//! the places that show ([`mynd::Found`]), and the cursors stay until a command moves them. This module is the one
//! writer of what a card shows and of what its view marks.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use mynd::view::ViewModel;
use mynd::{FindScan, Found, Obj, PLACES_MOST, thousands};
use tafl::{Engine, Origin, State};

use crate::frame::{App, Changed};
use crate::link::Msg;

/// The group and the tag of a card's field.
pub(crate) const FIELD: &str = "find";

/// A text of at most this many bytes is looked through at once.
const AT_ONCE: usize = 256 << 10;

/// A look that runs on its thread. Dropping it stops it.
struct Running {
    number: u64,
    stop: Arc<AtomicBool>,
    got: mpsc::Receiver<Option<Vec<usize>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The open card of one tab.
struct Card {
    os: u64,
    view: Obj<ViewModel>,
    /// What the places are of: the text looked for, and the version of the file's text.
    needle: String,
    version: u64,
    /// Where the user was when the card opened (chars).
    origin: usize,
    places: Vec<usize>,
    /// The place that is gone to, in `places`.
    current: Option<usize>,
    running: Option<Running>,
    /// The field is still to select its whole text, after its first frame.
    select: bool,
}

/// The cards, by their tab.
#[derive(Default)]
pub(crate) struct Finds {
    cards: HashMap<u64, Card>,
    /// The field of each tab that had a card: its text stays for the next one.
    words: HashMap<u64, State<String>>,
    slab: Option<tafl::SlabId>,
    last: u64,
}

impl Finds {
    /// The text of the field of tab TAB's card: made once, when the tab's place is made.
    pub(crate) fn words(&mut self, e: &mut Engine, tab: u64) -> State<String> {
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: FIELD.into(),
                path: Arc::from(&[][..]),
            })
        });
        *self
            .words
            .entry(tab)
            .or_insert_with(|| e.state(slab, String::new()))
    }

    /// Tab TAB is gone.
    pub(crate) fn drop_tab(&mut self, tab: u64) {
        self.cards.remove(&tab);
        self.words.remove(&tab);
    }
}

/// What a card says of the place CURRENT among PLACES.
fn count(places: &[usize], current: Option<usize>, running: bool, empty: bool) -> String {
    if empty {
        return String::new();
    }
    if running {
        return "Looking\u{2026}".to_owned();
    }
    if places.is_empty() {
        return "No match".to_owned();
    }
    let more = if places.len() == PLACES_MOST { "+" } else { "" };
    let all = format!("{}{more}", thousands(places.len()));
    match current {
        Some(i) => format!("{} of {all}", thousands(i + 1)),
        None => all,
    }
}

/// The place of PLACES that is at or after AT, else the first one.
fn at_or_after(places: &[usize], at: usize) -> Option<usize> {
    if places.is_empty() {
        return None;
    }
    Some(places.partition_point(|p| *p < at) % places.len())
}

impl App {
    /// Run the find command ID in window OS.
    pub(crate) fn find_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        if id == "find.open" {
            return self.find_open(os);
        }
        let tab = self
            .shown_view(os)
            .map(|(tab, _)| tab.0)
            .filter(|t| self.finds.cards.contains_key(t));
        let Some(tab) = tab else {
            // with no card, next and previous open one
            return match id {
                "find.next" | "find.previous" => self.find_open(os),
                _ => Ok(Changed::Nothing),
            };
        };
        match id {
            "find.next" => self.find_step(tab, true),
            "find.previous" => self.find_step(tab, false),
            "find.close" => self.find_close(tab, true),
            "find.back" => self.find_close(tab, false),
            "find.select-all" => return Ok(self.find_all(tab)),
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(self.all_dirty())
    }

    /// Open the card of the tab that shows in window OS. When it is open already, the keys change between its field and
    /// the text.
    fn find_open(&mut self, os: u64) -> villa::Result<Changed> {
        let shown = self.shown_view(os);
        let (tab, view) = shown.ok_or_else(|| villa::Error::invalid("No file is open."))?;
        if self.finds.cards.contains_key(&tab.0) {
            if self.find_field_has_keys(os) {
                if let Some(cell) = self.view_cell(tab) {
                    self.docs.documents().focus_view(os, cell);
                }
            } else {
                self.docs.documents().focus_field(os, FIELD);
            }
            return Ok(self.all_dirty());
        }
        let Some(model) = self.find_model(tab.0) else {
            return Err(villa::Error::unavailable("This text has no find yet."));
        };
        let words = self.finds.words(&mut self.engine, tab.0);
        let at = self.docs.documents().find_at(view);
        let origin = at.as_ref().map_or(0, |a| a.from);
        if let Some(selection) = at.and_then(|a| a.selection) {
            self.engine.write(Origin::User, |w| words.set(w, selection));
        }
        self.engine.write(Origin::Model, |w| {
            model.update(w, |s| {
                s.find = true;
                s.count = String::new();
            });
        });
        self.finds.cards.insert(
            tab.0,
            Card {
                os,
                view,
                needle: String::new(),
                version: 0,
                origin,
                places: Vec::new(),
                current: None,
                running: None,
                select: true,
            },
        );
        self.docs.documents().focus_field(os, FIELD);
        Ok(self.all_dirty())
    }

    /// Whether the field of a card has the keys of window OS.
    pub(crate) fn find_field_has_keys(&self, os: u64) -> bool {
        let docs = self.docs.docs();
        self.keys_field(os)
            .is_some_and(|b| docs.tag(b) == Some(FIELD))
    }

    /// Go to the next place of the card of tab TAB, or with FORWARD not set to the one before.
    fn find_step(&mut self, tab: u64, forward: bool) {
        let Some(card) = self.finds.cards.get_mut(&tab) else {
            return;
        };
        let n = card.places.len();
        if n == 0 {
            return;
        }
        let to = match card.current {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => at_or_after(&card.places, card.origin).unwrap_or(0),
        };
        card.current = Some(to);
        self.find_show(tab);
    }

    /// The view of tab TAB marks and shows the current place, and its card counts it.
    fn find_show(&mut self, tab: u64) {
        let Some(card) = self.finds.cards.get(&tab) else {
            return;
        };
        let at = card.current.map(|i| card.places[i]);
        let running = card.running.is_some();
        let said = count(&card.places, card.current, running, card.needle.is_empty());
        let (view, needle, origin) = (card.view, card.needle.clone(), card.origin);
        let docs = self.docs.documents();
        docs.set_found(
            view,
            Some(Found {
                needle,
                current: at,
            }),
        );
        // with no match the text goes back to the old place
        docs.show_place(view, at.unwrap_or(origin));
        if let Some(model) = self.find_model(tab) {
            self.engine.write(Origin::Model, |w| {
                model.update(w, |s| s.count = said);
            });
        }
    }

    /// Close the card of tab TAB: STAY leaves the user at the place, which is selected; else the old place shows again.
    fn find_close(&mut self, tab: u64, stay: bool) {
        let Some(card) = self.finds.cards.remove(&tab) else {
            return;
        };
        let docs = self.docs.documents();
        docs.set_found(card.view, None);
        match card.current.map(|i| card.places[i]) {
            Some(at) if stay => {
                let end = at + card.needle.chars().count();
                docs.select_place(&mut self.engine, card.view, at..end);
            }
            _ if !stay => docs.show_place(card.view, card.origin),
            _ => {}
        }
        if let Some(model) = self.find_model(tab) {
            self.engine.write(Origin::Model, |w| {
                model.update(w, |s| s.find = false);
            });
        }
        if let Some(cell) = self.view_cell(smidja::TabId(tab)) {
            self.docs.documents().focus_view(card.os, cell);
        }
        self.sync_chrome();
    }

    /// The card of the tab that shows in window OS goes, and the user stays where they are: Escape from the text.
    /// Whether there was one.
    pub(crate) fn find_drop(&mut self, os: u64) -> bool {
        let tab = self.shown_view(os).map(|(tab, _)| tab.0);
        let Some(tab) = tab.filter(|t| self.finds.cards.contains_key(t)) else {
            return false;
        };
        if let Some(card) = self.finds.cards.get_mut(&tab) {
            card.current = None;
        }
        self.find_close(tab, true);
        true
    }

    /// A cursor at each place of the card of tab TAB, and the card closes.
    fn find_all(&mut self, tab: u64) -> Changed {
        let Some(card) = self.finds.cards.get(&tab) else {
            return Changed::Nothing;
        };
        if card.places.is_empty() {
            return Changed::Nothing;
        }
        let n = card.needle.chars().count();
        let first = card.current.unwrap_or(0);
        // the current place is the main cursor
        let places: Vec<_> = card.places[first..]
            .iter()
            .chain(&card.places[..first])
            .map(|at| *at..*at + n)
            .collect();
        let view = card.view;
        if let Err(asked) = self
            .docs
            .documents()
            .select_places(&mut self.engine, view, &places)
        {
            return self.too_many(&asked);
        }
        if let Some(card) = self.finds.cards.get_mut(&tab) {
            card.current = None;
        }
        self.find_close(tab, true);
        self.all_dirty()
    }

    /// Each turn: a card whose text, or whose file's text, is another one looks again. Whether anything changed.
    pub(crate) fn sync_find(&mut self) -> bool {
        let tabs: Vec<u64> = self.finds.cards.keys().copied().collect();
        let mut changed = false;
        for tab in tabs {
            changed |= self.sync_card_of(tab);
        }
        changed
    }

    fn sync_card_of(&mut self, tab: u64) -> bool {
        let Some(view) = self.view_of_tab(smidja::TabId(tab)) else {
            return false;
        };
        let words = self.finds.words(&mut self.engine, tab);
        let needle = self.engine.peek(words);
        let Some(at) = self.docs.documents().find_at(view) else {
            return false;
        };
        let Some(card) = self.finds.cards.get_mut(&tab) else {
            return false;
        };
        // the field selects its whole text once it is there
        if card.select {
            let os = card.os;
            let docs = self.docs.documents();
            if let Some(field) = docs.tagged(os, FIELD).first().copied() {
                card.select = false;
                docs.field_select_all(&self.engine, field);
            }
        }
        if card.needle == needle && card.version == at.version && card.view == view {
            return false;
        }
        // after an edit the place that was current stays the current one; a new text starts where the user was
        let from = if card.needle == needle {
            card.current.map_or(card.origin, |i| card.places[i])
        } else {
            card.origin
        };
        card.view = view;
        card.needle.clone_from(&needle);
        card.version = at.version;
        card.places.clear();
        card.current = None;
        card.running = None;
        if !needle.is_empty()
            && let Some(scan) = self.docs.documents().find_scan(view, needle)
        {
            self.find_look(tab, scan, from);
        }
        self.find_show(tab);
        true
    }

    /// SCAN for the card of tab TAB: at once, or on a thread of its own. FROM is where its first place is looked for.
    fn find_look(&mut self, tab: u64, scan: FindScan, from: usize) {
        if scan.bytes() <= AT_ONCE {
            let found = scan.run(&AtomicBool::new(false)).unwrap_or_default();
            self.find_took(tab, found, from);
            return;
        }
        self.finds.last += 1;
        let number = self.finds.last;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, got) = mpsc::channel();
        let (post, end) = (self.post.clone(), Arc::clone(&stop));
        let started = saman::spawn_thread("app:find", move |_| {
            // nobody takes it when another look came in its place
            if tx.send(scan.run(&end)).is_ok() {
                post.send(Msg::Found(number));
            }
        });
        match started {
            Ok(thread) => drop(thread),
            Err(e) => {
                tracing::warn!("a file is not looked through: {e}");
                return;
            }
        }
        if let Some(card) = self.finds.cards.get_mut(&tab) {
            card.running = Some(Running { number, stop, got });
        }
    }

    fn find_took(&mut self, tab: u64, places: Vec<usize>, from: usize) {
        if let Some(card) = self.finds.cards.get_mut(&tab) {
            card.current = at_or_after(&places, from);
            card.places = places;
            card.running = None;
        }
    }

    /// Look NUMBER of a card ended.
    pub(crate) fn find_came(&mut self, number: u64) -> Changed {
        let of = self.finds.cards.iter().find_map(|(tab, c)| {
            let r = c.running.as_ref().filter(|r| r.number == number)?;
            Some((*tab, r.got.try_recv().ok().flatten()?, c.origin))
        });
        let Some((tab, places, from)) = of else {
            return Changed::Nothing;
        };
        self.find_took(tab, places, from);
        self.find_show(tab);
        self.all_dirty()
    }

    /// Whether a look of a card runs: for a test.
    #[doc(hidden)]
    pub fn is_finding(&self) -> bool {
        self.finds.cards.values().any(|c| c.running.is_some())
    }
}

macro_rules! find_command {
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
            handler: |_cx, _args| Ok(serde_json::json!({})),
        }
    };
}

find_command!(
    "find.open",
    "Find in the file",
    "Open the card that looks for a text in this file. With the card open, change between its field and the text."
);
find_command!(
    "find.next",
    "Go to the next match",
    "Show the next place of the text that the card looks for."
);
find_command!(
    "find.previous",
    "Go to the previous match",
    "Show the place before this one."
);
find_command!(
    "find.close",
    "Close Find and stay",
    "Close the card. The current match is selected."
);
find_command!(
    "find.back",
    "Close Find and go back",
    "Close the card and show the place where you were."
);
find_command!(
    "find.select-all",
    "Put a cursor at each match",
    "Close the card with a cursor at each place that it found."
);

#[cfg(test)]
mod tests {
    //! test-pattern: example
    use super::{at_or_after, count};

    #[test]
    fn the_count_names_the_current_place_and_the_cap() {
        assert_eq!(count(&[1, 5, 9], Some(1), false, false), "2 of 3");
        assert_eq!(count(&[], None, false, false), "No match");
        assert_eq!(count(&[], None, true, false), "Looking\u{2026}");
        assert_eq!(count(&[], None, false, true), "");
    }

    #[test]
    fn the_first_place_is_the_one_at_or_after_the_user_and_else_the_first() {
        assert_eq!(at_or_after(&[2, 8], 3), Some(1));
        assert_eq!(at_or_after(&[2, 8], 8), Some(1));
        assert_eq!(at_or_after(&[2, 8], 9), Some(0));
        assert_eq!(at_or_after(&[], 0), None);
    }
}
