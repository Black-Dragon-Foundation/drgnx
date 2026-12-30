//! What a menu is about in a review: a change or a file, with the commands of its own buttons ([`crate::menus`]). The menu is
//! of what showed when it opened: when the review shows something else, the menu ends.

use std::path::PathBuf;

use mynd::BlockId;
use tafl::AnyObj;

use super::act::Keys;
use super::page::{Btn, LineLook, RowLook};
use super::rows::Pick;
use super::{Of, View};
use crate::frame::{App, Changed};

/// A change or a file of the review in a tab, and the number of what the review showed then.
pub(crate) type Pointed = (u64, u64, AnyObj);

/// What the menu of a change or of a file has.
pub(crate) struct Facts {
    /// The commands of its buttons, their words, and why each does nothing now.
    pub acts: Vec<(&'static str, String, Option<&'static str>)>,
    /// The file; none for a change, and for a file whose name does not show.
    pub path: Option<PathBuf>,
}

impl View {
    /// The heading of the change that the row IT of the text is in.
    fn heading_of(&self, it: AnyObj) -> Option<AnyObj> {
        let at = self.own_lines.iter().position(|(_, o)| o.erase() == it)?;
        let mut over = (0..=at).rev();
        let heading = over.find(|i| self.lines.get(*i).is_some_and(|(_, c)| c.is_some()))?;
        self.own_lines.get(heading).map(|(_, o)| o.erase())
    }

    /// The heading of the change that the keys act on.
    fn heading_with_keys(&self) -> Option<AnyObj> {
        let on = |l: &LineLook| matches!(l, LineLook::Part { on: true, .. });
        let at = self.lines.iter().position(|(look, _)| on(look))?;
        self.own_lines.get(at).map(|(_, o)| o.erase())
    }
}

impl App {
    /// The change or the file of a review of window OS that the object IT is of.
    pub(crate) fn changed_at(&self, os: u64, it: AnyObj) -> Option<Pointed> {
        let mut open = self.reviews.open.iter();
        let (tab, v) = open.find(|(_, v)| v.os == os && v.has(it))?;
        let on = match (&v.of, v.pick_of(it)) {
            (Of::Card(_), _) | (_, Some(Pick::Group(_) | Pick::Note)) => return None,
            (_, Some(Pick::File(_))) => it,
            (_, None) => v.heading_of(it)?,
        };
        Some((*tab, v.changed_at, on))
    }

    /// The change or the file of a review that has the keys of window OS, and the block of its row.
    pub(crate) fn changed_with_keys(&self, os: u64) -> Option<(Pointed, Option<BlockId>)> {
        let docs = self.docs.docs();
        let focused = docs.focused(os)?;
        let own = docs.above(focused).into_iter();
        let mut own = own.filter_map(|b| Some((self.changed_at(os, docs.object(b)?)?, Some(b))));
        if let Some(found) = own.next() {
            return Some(found);
        }
        let tab = self.review_at(os)?;
        let v = self.reviews.open.get(&tab)?;
        let on = match self.review_keys(os) {
            Keys::Change => v.heading_with_keys()?,
            Keys::Review => v.picked()?.erase(),
            Keys::No | Keys::Asks | Keys::Card => return None,
        };
        let rows = v.own.iter().map(|(_, o)| (o.erase(), o.key()));
        let lines = v.own_lines.iter().map(|(_, o)| (o.erase(), o.key()));
        let row = rows.chain(lines).find(|(o, _)| *o == on);
        let row = row.and_then(|(_, key)| docs.item_block(focused, key));
        Some((self.changed_at(os, on)?, row))
    }

    /// What can be done with POINTED; none when the review shows something else now.
    pub(crate) fn changed_facts(&self, (tab, revision, it): Pointed) -> Option<Facts> {
        let v = self.reviews.open.get(&tab)?;
        if v.changed_at != revision || v.drawn.ask.0.is_some() {
            return None;
        }
        let why = if self.agents_away() {
            "The hub is not connected."
        } else {
            "The last change is not done yet."
        };
        let act = |b: &Btn| (b.cmd, b.words.clone(), b.off.then_some(why));
        let line = v.own_lines.iter().position(|(_, o)| o.erase() == it);
        if let Some((LineLook::Part { buttons, .. }, _)) = line.and_then(|at| v.lines.get(at)) {
            return Some(Facts {
                acts: buttons.iter().map(act).collect(),
                path: None,
            });
        }
        let Some(Pick::File(path)) = v.pick_of(it) else {
            return None;
        };
        let row = v.rows.iter().find(|(p, _)| *p == Pick::File(path.clone()));
        let RowLook::File(look) = &row?.1.look.0 else {
            return None;
        };
        let foot = v.drawn.file_foot.0.as_ref();
        let foot = foot.filter(|_| v.file.as_ref() == Some(&path));
        let acts = match foot {
            Some(foot) => foot.buttons.iter().map(act).collect(),
            None => vec![("review.select", "Show the changes".to_owned(), None)],
        };
        Some(Facts {
            acts,
            path: (!look.off).then(|| v.agent.folder.join(&path)),
        })
    }

    /// The command ID on POINTED in window OS.
    pub(crate) fn act_on_changed(
        &mut self,
        os: u64,
        id: &str,
        (_, _, it): Pointed,
    ) -> villa::Result<Changed> {
        self.review_act(os, id, Some(it))
    }
}
