//! The text of a conversation that the user selects, with the pointer or with the keys, over as many of its paragraphs as
//! they like, and copies (docs/guide/agents-panel.md, "Copy from a conversation"). The selection is the kit's
//! ([`mynd::Spot`]); what its lines say is known here. What an agent did in a step is no part of it.

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::Spot;
use smidja::TabId;

use super::chat::Place;
use super::talk;
use crate::frame::{App, Changed};

/// A text of a conversation that can be selected.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Said {
    /// Its start.
    pub at: Spot,
    /// What is copied before its start: the mark of a row of a list.
    pub lead: String,
    pub text: String,
}

/// The place of SPOT in the texts ALL.
fn index(all: &[Said], spot: Spot) -> Option<usize> {
    all.iter()
        .position(|s| (s.at.row, s.at.part) == (spot.row, spot.part))
}

/// What a copy of the part from FROM to TO of the texts ALL is: each text is a line.
fn between(all: &[Said], (from, to): (Spot, Spot)) -> String {
    let (Some(a), Some(z)) = (index(all, from), index(all, to)) else {
        return String::new();
    };
    let mut out = Vec::new();
    for (i, said) in all.iter().enumerate().take(z + 1).skip(a) {
        let start = if i == a { from.at } else { 0 };
        let end = if i == z { to.at } else { said.text.len() };
        let words = said.text.get(start..end).unwrap_or_default();
        out.push(if start == 0 && end > 0 {
            format!("{}{words}", said.lead)
        } else {
            words.to_owned()
        });
    }
    out.join("\n")
}

/// Where the end HEAD of a selection in the texts ALL goes with KEY; WORD: a word or the whole conversation at a time.
/// None: the key does not move it in the words themselves.
fn moved(all: &[Said], head: Spot, key: Named, word: bool) -> Option<Spot> {
    let i = index(all, head)?;
    let end = |s: &Said| Spot {
        at: s.text.len(),
        ..s.at
    };
    Some(match key {
        Named::Home if word => all.first()?.at,
        Named::End if word => end(all.last()?),
        Named::Home => all[i].at,
        Named::End => end(&all[i]),
        Named::Left | Named::Right => {
            let back = key == Named::Left;
            match mynd::step_in(&all[i].text, head.at, back, word) {
                Some(at) => Spot { at, ..head },
                None if back => i.checked_sub(1).map_or(head, |i| end(&all[i])),
                None => all.get(i + 1).map_or(head, |s| s.at),
            }
        }
        _ => return None,
    })
}

impl App {
    /// The primary button went down at AT in window OS for the COUNT-th time: on the text of a conversation it starts a
    /// selection, or with EXTEND takes the one that is there on. The group that is held then; none: no text is there.
    pub(crate) fn words_press(
        &mut self,
        os: u64,
        at: (Lp, Lp),
        count: u32,
        extend: bool,
    ) -> Option<String> {
        // a question lies over the panel: the click is about that
        if self.agents_ask_over(os) {
            return None;
        }
        let docs = self.docs.documents();
        let group = docs.press_words(os, at, count, extend)?;
        if let Some(Place::Tab(tab)) = self.team.chats.place_of(&group) {
            self.work_in_tab(os, TabId(tab));
        }
        self.page_pressed(os, &group);
        Some(group)
    }

    /// The key EV of window OS while the lines of the conversation in PLACE have the keys: it changes what is selected
    /// there, or copies it. None: it is no such key.
    pub(super) fn words_key(&mut self, os: u64, place: Place, ev: KeyEvent) -> Option<Changed> {
        let group = talk::talk(&place.name());
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        if tag != Some(group.as_str()) || ev.alt || ev.sup {
            return None;
        }
        if self.copies(ev) {
            let docs = self.docs.docs();
            let picked = docs.picked_words(&mut self.engine, os, &group)?;
            let words = between(&self.team.chats.get(place)?.words(), picked);
            return Some(self.copied_words(os, &words));
        }
        let whole = ev.ctrl && !ev.shift && matches!(ev.key, KeyCode::Char('a'));
        let KeyCode::Named(key) = ev.key else {
            if !whole {
                return None;
            }
            let all = self.team.chats.get(place)?.words();
            let (first, last) = (all.first()?.at, all.last()?);
            let last = Spot {
                at: last.text.len(),
                ..last.at
            };
            self.docs.documents().pick_words(os, &group, first, last);
            return Some(self.dirty(os));
        };
        if key == Named::Escape && !ev.ctrl && !ev.shift {
            let had = self.docs.documents().drop_words(os, &group);
            return had.then(|| self.dirty(os));
        }
        if !ev.shift {
            return None;
        }
        let held = docs.held_words(os, &group);
        let (anchor, head) =
            held.or_else(|| docs.first_words(os, &group).map(|first| (first, first)))?;
        let next = match key {
            Named::Up | Named::Down if !ev.ctrl => {
                let docs = self.docs.documents();
                docs.beside_words(&mut self.engine, os, &group, (head, key == Named::Up))?
            }
            _ => moved(&self.team.chats.get(place)?.words(), head, key, ev.ctrl)?,
        };
        self.docs.documents().pick_words(os, &group, anchor, next);
        Some(self.dirty(os))
    }

    /// What is selected in the conversation in the panel of window OS (a test reads it).
    pub fn agents_picked(&mut self, os: u64) -> String {
        let place = Place::Dock(os);
        let group = talk::talk(&place.name());
        let docs = self.docs.docs();
        let picked = docs.picked_words(&mut self.engine, os, &group);
        let words = self.team.chats.get(place).map(super::chat::Chat::words);
        picked.map_or_else(String::new, |p| between(&words.unwrap_or_default(), p))
    }
}
