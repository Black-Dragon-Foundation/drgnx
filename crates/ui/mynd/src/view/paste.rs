//! What comes in from the clipboard. The text may come after the key, because another program gives it: the place of a
//! paste ([`PastePlace`]) is taken at the key, it goes with the text, and what the user typed there since stays after it.

use std::collections::BTreeSet;

use skjal::{How, Sel};
use skra::DocId;
use tafl::{Engine, Obj};
use vefr::{Anchor, Bias, Buffer};

use super::ViewModel;
use super::edit::{at_each, with_endings};
use super::lines::Moved;
use crate::host::Documents;
use crate::store::Typed;

/// The most bytes that one paste puts in the text, at all the cursors together.
pub const PASTE_MAX: usize = 64 << 20;

/// Where a paste goes in: the user's cursors and selections in a view, as they were at the key.
#[derive(Debug)]
pub struct PastePlace {
    view: Obj<ViewModel>,
    doc: DocId,
    /// The start and the end of each, in the order of the cursors.
    at: Vec<[Anchor; 2]>,
}

impl PastePlace {
    /// The view of the paste.
    pub fn view(&self) -> Obj<ViewModel> {
        self.view
    }

    /// The places in BUF as it is now; none when it changed too much since the key.
    fn now(&self, buf: &Buffer) -> Option<Vec<Sel>> {
        let at = |a: &Anchor| buf.resolve(a).ok();
        self.at
            .iter()
            .map(|[start, end]| {
                Some(Sel {
                    anchor: at(start)?,
                    head: at(end)?,
                })
            })
            .collect()
    }

    /// The places stand in BUF as it is now: before a text that comes in at one of them, or after it where AFTER says so.
    fn stand(&mut self, buf: &Buffer, after: impl Fn(usize) -> bool) {
        for a in self.at.iter_mut().flatten() {
            // one that BUF does not know any more stays so: the paste says it
            if let Ok(p) = buf.resolve(a) {
                *a = buf.anchor(p, if after(p) { Bias::Right } else { Bias::Left });
            }
        }
    }
}

/// The lines of TEXT, when they are as many as N cursors: one for each. The end of the last line is no line of its own.
fn one_line_each(text: &str, n: usize) -> Option<Vec<String>> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    (n > 1 && lines.clone().count() == n).then(|| lines.map(str::to_owned).collect())
}

/// Where the cursors SELS are after TYPED went in at PLACES, which they may have left since: a cursor at a place, and a
/// selection that gave way, are after what came in.
fn after(typed: &Typed, places: &[Sel], sels: &[Sel]) -> Vec<Sel> {
    let range = |s: &Sel| (s.range().start, s.range().end);
    if places.iter().map(range).eq(sels.iter().map(range)) {
        return typed.after.clone();
    }
    let gone: BTreeSet<(usize, usize)> = places.iter().map(range).collect();
    let moved = Moved::by(&typed.edits);
    sels.iter()
        .map(|s| {
            if gone.contains(&range(s)) {
                Sel::caret(moved.at(s.range().end, true))
            } else {
                moved.sel(s)
            }
        })
        .collect()
}

impl Documents {
    /// Where a paste goes in that starts now in view V.
    pub fn paste_place(&self, v: Obj<ViewModel>) -> villa::Result<PastePlace> {
        let doc = self.view_doc(v)?;
        let mut sels = self.cursors_of(v, self.user_writer())?;
        if sels.is_empty() {
            sels.push(Sel::caret(0));
        }
        let st = self.text.store.state();
        let buf = st.docs.get(doc)?.buffer();
        let at = |p| buf.anchor(p, Bias::Left);
        let at = sels
            .iter()
            .map(|s| [at(s.range().start), at(s.range().end)]);
        Ok(PastePlace {
            view: v,
            doc,
            at: at.collect(),
        })
    }

    /// Whether the view of PLACE still shows its text.
    pub fn paste_open(&self, place: &PastePlace) -> bool {
        self.view_doc(place.view).is_ok_and(|doc| doc == place.doc)
    }

    /// Whether the text of PLACE is as it was at the key.
    pub fn paste_unchanged(&self, place: &PastePlace) -> bool {
        let st = self.text.store.state();
        let now = st.docs.get(place.doc).map(|d| d.buffer().local_version());
        now.is_ok_and(|now| place.at.iter().flatten().all(|a| a.version == now))
    }

    /// TEXT comes in from the clipboard at PLACE, as one undo step. Each cursor of the place gets its part of it when the
    /// text was copied from as many cursors, or when it has as many lines; else each gets all of it. The places of the
    /// pastes after it (LATER) stay behind it. Whether it went in: not when the view shows another text now.
    pub fn paste_at(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        place: &PastePlace,
        text: &str,
        later: &mut [&mut PastePlace],
    ) -> villa::Result<bool> {
        if !self.paste_open(place) {
            return Ok(false);
        }
        let n = place.at.len();
        let copied = self.text.copied.as_ref().filter(|c| c.text == text);
        let parts = copied
            .map(|c| c.parts.clone())
            .filter(|p| p.len() == n)
            .or_else(|| one_line_each(text, n));
        let all = text.len().saturating_mul(n);
        if parts.is_none() && all > PASTE_MAX {
            return Err(villa::Error::refused(format!(
                "The text at {n} cursors is {} MiB. A paste puts in at most {} MiB.",
                all.div_ceil(1 << 20),
                PASTE_MAX >> 20
            )));
        }
        let mut lost = false;
        let done = self.step_view(b, e, place.view, |d, sels| {
            let buf = d.buffer();
            let Some(places) = place.now(buf) else {
                lost = true;
                return None;
            };
            let here = |p| {
                let has = |s: &Sel| s.range().start <= p && p <= s.range().end;
                places.iter().any(has)
            };
            for l in later.iter_mut().filter(|l| l.doc == place.doc) {
                l.stand(buf, here);
            }
            let parts: Option<Vec<String>> =
                parts.map(|p| p.iter().map(|t| with_endings(buf, t)).collect());
            let all = with_endings(buf, text);
            let typed = at_each(&places, How::Make, |i, s| {
                let part = parts.as_ref().and_then(|p| p.get(i));
                (s.range(), part.unwrap_or(&all).clone())
            })?;
            let after = after(&typed, &places, sels);
            Some(Typed { after, ..typed })
        });
        // what is typed at the place of a later paste from now on comes after that paste
        if let Ok(d) = self.text.store.state().docs.get(place.doc) {
            for l in later.iter_mut().filter(|l| l.doc == place.doc) {
                l.stand(d.buffer(), |_| false);
            }
        }
        done?;
        if lost {
            return Err(villa::Error::conflict(
                "The file changed too much before the text came. Paste it again.",
            ));
        }
        Ok(true)
    }

    /// TEXT comes in at the cursors of view V of now ([`Documents::paste_at`]).
    pub fn paste_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        text: &str,
    ) -> villa::Result<()> {
        let place = self.paste_place(v)?;
        self.paste_at(b, e, &place, text, &mut []).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::*;

    #[test]
    fn lines_go_one_to_each_cursor_only_when_they_are_as_many() {
        let each = |text: &str, n: usize| one_line_each(text, n).map(|l| l.join("|"));
        assert_eq!(each("a\nb", 2).as_deref(), Some("a|b"));
        assert_eq!(each("a\r\nb\r\n", 2).as_deref(), Some("a|b"));
        assert_eq!(each("a\nb", 3), None);
        assert_eq!(each("a", 1), None, "one cursor gets the text as it is");
    }

    #[test]
    fn cursors_that_left_the_place_of_a_paste_stay_with_their_text() {
        // a caret and a selection at the key; the text in is "XY" at each
        let places = [Sel::caret(2), Sel { anchor: 4, head: 6 }];
        let typed = at_each(&places, How::Make, |_, s| (s.range(), "XY".to_owned())).unwrap();
        assert_eq!(after(&typed, &places, &places), typed.after);
        // one cursor stayed at the place, one went before it, one after it; the selection is still there
        let sels = [
            Sel::caret(2),
            Sel::caret(1),
            Sel::caret(9),
            Sel { anchor: 6, head: 4 },
        ];
        let now = [4, 1, 11, 8].map(Sel::caret);
        assert_eq!(after(&typed, &places, &sels), now);
    }
}
