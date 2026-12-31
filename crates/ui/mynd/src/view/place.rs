//! The place of the user in a view, for a later run or a later look at the same text (docs/develop/restore.md): the
//! line at the top, the cursors with their selections, the folds and the wrap.
//!
//! A place counts the lines of the file. It is put on a view before the view's first frame, so no frame shows the text at
//! another place. While only a part of a large file is there, the view keeps the place and goes there again with the whole
//! ([`Start::Place`]).

use skjal::{Scroll, Sel, Wrap};
use skra::places::{Basis, Place, RANGES_MOST, Spot};
use tafl::{Engine, Obj};

use super::{Start, ViewModel, drawn_lines};
use crate::host::Documents;

fn number(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The first [`RANGES_MOST`] of ALL, which are the WHAT of a view.
fn most<T>(all: Vec<T>, what: &str) -> Vec<T> {
    if all.len() > RANGES_MOST {
        tracing::warn!(
            "of {} {what} of a view the first {RANGES_MOST} are remembered",
            all.len()
        );
    }
    all.into_iter().take(RANGES_MOST).collect()
}

impl Documents {
    /// Where the user is in view V, whose text is BASIS. None: there is no such view.
    pub fn place_of(&self, v: Obj<ViewModel>, basis: Basis) -> Option<Place> {
        let p = self.text.panes.get(&v.key())?;
        // the view is still on its way there
        if let Some(Start::Place(place)) = &p.start {
            return Some((**place).clone());
        }
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let (buf, begins) = (doc.buffer(), doc.begins());
        let start_of = |line: usize| buf.line_chars(line).map_or(0, |r| r.start);
        let line_at = |line: usize, col: usize| Spot {
            line: number(line + begins.line),
            col: number(col),
            byte: begins.byte + buf.char_to_byte(start_of(line)) as u64,
        };
        let spot = |at: usize| {
            let line = buf.line_of_char(at);
            line_at(line, at.saturating_sub(start_of(line)))
        };
        let sels = view.cursors.get(st.me, buf).unwrap_or_default();
        let folds = view.folds.ranges(buf).unwrap_or_default();
        let lines = |(from, to): (usize, usize)| {
            let (first, last) = (buf.line_of_char(from), buf.line_of_char(to));
            // a fold that ends with the end of a line does not hide the next one
            let last = if last > first && start_of(last) == to {
                last - 1
            } else {
                last
            };
            (number(first + begins.line), number(last + begins.line))
        };
        Some(Place {
            basis,
            top: line_at(view.scroll.top_line, 0),
            left: number(view.scroll.left_col),
            selections: most(sels, "selections")
                .iter()
                .map(|s| (spot(s.anchor), spot(s.head)))
                .collect(),
            folds: most(folds, "folds").into_iter().map(lines).collect(),
            // no command changes the wrap of one view away from the setting yet, so only a wrap says something
            wrap: view.chosen_wrap.map(|w| w == Wrap::Soft),
            zoom: None,
        })
    }

    /// View V goes to PLACE, cut to the text that is there. A part of a file goes on to it when the whole comes, unless the
    /// user moved before.
    pub fn start_at(&mut self, e: &mut Engine, v: Obj<ViewModel>, place: &Place) {
        self.end_target(v);
        let Some(sels) = self.put_place(v, place) else {
            return;
        };
        self.let_go(v);
        self.put(e, v, &sels, false);
        if self.is_partial(v)
            && let Some(p) = self.text.panes.get_mut(&v.key())
        {
            p.start = Some(Start::Place(Box::new(place.clone())));
        }
    }

    /// The scroll, the folds and the wrap of PLACE are those of view V; its selections in the text of now.
    fn put_place(&mut self, v: Obj<ViewModel>, place: &Place) -> Option<Vec<Sel>> {
        let p = self.text.panes.get_mut(&v.key())?;
        // the map holds the folds of its view
        p.map = None;
        let n = p.n;
        self.text.store.update(|s| {
            let crate::store::State { docs, views, .. } = s;
            let view = views.get_mut(&n)?;
            let doc = docs.get(view.doc).ok()?;
            let (buf, from, lines) = (doc.buffer(), doc.begins().line, drawn_lines(doc));
            let line = |line: u32| (line as usize).saturating_sub(from).min(lines - 1);
            let at = |s: &Spot| {
                let r = buf.line_chars(line(s.line))?;
                Some(r.start + (s.col as usize).min(r.len()))
            };
            let end_of = |of: u32| Some(buf.line_chars((of as usize).checked_sub(from)?)?.end);
            view.scroll = Scroll {
                top_line: line(place.top.line),
                left_col: place.left as usize,
                top_sub: 0,
            };
            view.chosen_wrap = place
                .wrap
                .map(|soft| if soft { Wrap::Soft } else { Wrap::Off });
            view.wrap = view.chosen_wrap.unwrap_or(view.wrap);
            view.folds.clear();
            for (first, last) in &place.folds {
                if let Some((a, b)) = end_of(*first).zip(end_of(*last)).filter(|(a, b)| a < b) {
                    view.folds.fold(buf, a, b);
                }
            }
            let sels: Vec<Sel> = place
                .selections
                .iter()
                .filter_map(|(anchor, head)| {
                    Some(Sel {
                        anchor: at(anchor)?,
                        head: at(head)?,
                    })
                })
                .collect();
            Some(match sels.is_empty() {
                true => vec![Sel::caret(0)],
                false => sels,
            })
        })
    }
}
