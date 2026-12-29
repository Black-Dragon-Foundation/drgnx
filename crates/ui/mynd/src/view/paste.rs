//! What comes in from the clipboard. The text may come after the key, because another program gives it: the place of a
//! paste ([`PastePlace`]) is taken at the key, it goes with the text, and what the user typed there since stays after it.

use std::collections::BTreeSet;
use std::ops::Range;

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

/// One cursor or selection that goes with the text. What is typed at a cursor comes after its place; what is typed at one of
/// the ends of a selection is not in it.
#[derive(Debug)]
struct Place {
    start: Anchor,
    end: Anchor,
    /// The cursor is at the start.
    back: bool,
}

impl Place {
    fn of(buf: &Buffer, s: &Sel) -> Place {
        let r = s.range();
        let bias = if r.is_empty() {
            Bias::Left
        } else {
            Bias::Right
        };
        Place {
            start: buf.anchor(r.start, bias),
            end: buf.anchor(r.end, Bias::Left),
            back: s.head < s.anchor,
        }
    }

    /// Where it is in BUF now; none when that changed too much. A selection whose text is gone is the place before what
    /// came for it.
    fn now(&self, buf: &Buffer) -> Option<Sel> {
        let end = buf.resolve(&self.end).ok()?;
        let start = buf.resolve(&self.start).ok()?.min(end);
        let (anchor, head) = if self.back {
            (end, start)
        } else {
            (start, end)
        };
        Some(Sel { anchor, head })
    }
}

/// Where a paste goes in, or where a held key has its cursors: the user's cursors and selections in a view, as they were at
/// the key.
#[derive(Debug)]
pub struct PastePlace {
    view: Obj<ViewModel>,
    doc: DocId,
    /// In the order of the cursors.
    at: Vec<Place>,
}

impl PastePlace {
    /// The view of the paste.
    pub fn view(&self) -> Obj<ViewModel> {
        self.view
    }

    /// The document of the paste.
    pub fn doc(&self) -> DocId {
        self.doc
    }

    /// How many cursors it has, one at least.
    pub fn cursors(&self) -> usize {
        self.at.len()
    }

    /// Whether an edit since the place was taken, or since it was last put in the text ([`PastePlace::stand`]), was at one
    /// of its cursors or in one of its selections. More edits than can be looked at count as one that was.
    pub(super) fn touched(&self, buf: &Buffer) -> bool {
        const LOOKS: usize = 1 << 20;
        let Some(version) = self.at.first().map(|p| p.end.version) else {
            return false;
        };
        let edits = match buf.edits_since(version) {
            Ok(edits) if edits.len().saturating_mul(self.at.len()) <= LOOKS => edits,
            _ => return true,
        };
        self.at.iter().any(|p| {
            let (mut start, mut end) = (p.start.at, p.end.at);
            for m in &edits {
                if m.at + m.del < start {
                    start = start + m.ins - m.del;
                    end = end + m.ins - m.del;
                } else if m.at <= end {
                    return true;
                }
            }
            false
        })
    }

    /// The places in BUF as it is now; none when it changed too much since the key.
    pub(super) fn now(&self, buf: &Buffer) -> Option<Vec<Sel>> {
        self.at.iter().map(|p| p.now(buf)).collect()
    }

    /// The places stand in BUF as it is now. One that is in the text that a paste takes the place of (COVERED) stands after
    /// what comes in there.
    pub(super) fn stand(&mut self, buf: &Buffer, covered: impl Fn(Range<usize>) -> bool) {
        for p in &mut self.at {
            // one that BUF does not know any more stays so: the paste says it
            let Some(s) = p.now(buf) else {
                continue;
            };
            let r = s.range();
            *p = if covered(r.clone()) {
                let after = buf.anchor(r.end, Bias::Right);
                Place {
                    start: after,
                    end: after,
                    back: false,
                }
            } else {
                Place::of(buf, &s)
            };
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
        Ok(PastePlace {
            view: v,
            doc,
            at: sels.iter().map(|s| Place::of(buf, s)).collect(),
        })
    }

    /// The user's cursors go back to PLACE, where a key that was held had them. Not in a text that changed too much since.
    pub fn put_at(&mut self, e: &mut Engine, place: &PastePlace) {
        if !self.paste_open(place) {
            return;
        }
        let sels = {
            let st = self.text.store.state();
            st.docs
                .get(place.doc)
                .ok()
                .and_then(|d| place.now(d.buffer()))
        };
        if let Some(sels) = sels {
            self.put(e, place.view, &sels, false);
        }
    }

    /// Whether the view of PLACE still shows its text.
    pub fn paste_open(&self, place: &PastePlace) -> bool {
        self.view_doc(place.view).is_ok_and(|doc| doc == place.doc)
    }

    /// Whether the text of PLACE is as it was at the key.
    pub fn paste_unchanged(&self, place: &PastePlace) -> bool {
        let st = self.text.store.state();
        let now = st.docs.get(place.doc).map(|d| d.buffer().local_version());
        now.is_ok_and(|now| place.at.iter().all(|p| p.end.version == now))
    }

    /// What each of N cursors gets of TEXT: its part, when the text was copied from as many cursors (PARTS, or those of the
    /// last copy), or its line, when the text has as many lines. None when each gets all of it.
    pub(super) fn split(
        &self,
        text: &str,
        parts: Option<&[String]>,
        n: usize,
    ) -> Option<Vec<String>> {
        let copied = self.text.copied.as_ref().filter(|c| c.text == text);
        parts
            .or(copied.and_then(|c| c.parts()))
            .filter(|p| p.len() == n)
            .map(<[String]>::to_vec)
            .or_else(|| one_line_each(text, n))
    }

    /// TEXT comes in from the clipboard at PLACE, as one undo step. Each cursor of the place gets its part of it when the
    /// text was copied from as many cursors, or when it has as many lines; else each gets all of it. The places of the
    /// pastes and the held keys after it (LATER) stay behind it; one from before it needs nothing, as its text goes before.
    /// Whether it went in: not when the view shows another text now.
    pub fn paste_at(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        place: &PastePlace,
        text: &str,
        later: &mut [&mut PastePlace],
    ) -> villa::Result<bool> {
        self.paste_parts(b, e, place, (text, None), later)
    }

    /// [`Documents::paste_at`] for a text that says what went into it at each cursor (PARTS), when it was copied from
    /// several.
    pub fn paste_parts(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        place: &PastePlace,
        (text, parts): (&str, Option<&[String]>),
        later: &mut [&mut PastePlace],
    ) -> villa::Result<bool> {
        if !self.paste_open(place) {
            return Ok(false);
        }
        let n = place.at.len();
        let parts = self.split(text, parts, n);
        let all = match &parts {
            Some(parts) => parts.iter().map(String::len).sum(),
            None => text.len().saturating_mul(n),
        };
        if all > PASTE_MAX {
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
            let here = |r: Range<usize>| {
                let has = |s: &Sel| s.range().start <= r.start && r.end <= s.range().end;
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
            Some(Typed { after, ..typed }.made_as(skra::Made::Pasted))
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

    #[test]
    fn what_is_typed_at_an_end_of_a_selection_is_not_in_its_place() {
        let mut buf = Buffer::from_bytes(b"one two");
        let mut seq = 0;
        let mut put = |buf: &mut Buffer, at, del, ins: &str| {
            seq += 1;
            let stamp = vefr::Stamp {
                seq,
                ..vefr::Stamp::default()
            };
            let ins = ins.to_owned();
            buf.apply(vefr::Edit { at, del, ins }, stamp).unwrap();
        };
        let sel = |anchor, head| Sel { anchor, head };
        let (on, back) = (Place::of(&buf, &sel(0, 3)), Place::of(&buf, &sel(3, 0)));
        put(&mut buf, 0, 0, "a");
        put(&mut buf, 4, 0, "b");
        assert_eq!(buf.slice(0..9), "aoneb two");
        assert_eq!(on.now(&buf), Some(sel(1, 4)));
        assert_eq!(back.now(&buf), Some(sel(4, 1)));
        // typed over: the paste comes before it
        put(&mut buf, 1, 3, "x");
        assert_eq!(on.now(&buf), Some(Sel::caret(1)));
    }
}
