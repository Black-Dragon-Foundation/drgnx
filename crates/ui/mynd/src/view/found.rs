//! The places of the text that the find card looks for (docs/develop/text-pane.md, "Find in file"). A view keeps what
//! is looked for, and its rows mark the places that show, so a long list of places costs no object. The whole list is
//! made by a [`FindScan`], which runs on a thread of its own and can be stopped.

use std::ops::Range;
use std::sync::atomic::AtomicBool;

use skjal::{CURSORS_MOST, Sel};
use skra::Made;
use tafl::{Engine, Obj};
use vefr::{Buffer, Edit, Ended, Matcher};

use super::lines::{Moved, step};
use super::{Start, TooMany, ViewModel};
use crate::host::Documents;

/// The most places that a look keeps.
pub const PLACES_MOST: usize = 1_000_000;

/// What a view marks.
#[derive(Clone, Debug)]
pub struct Found {
    pub matcher: Matcher,
    /// Where the place that is gone to starts (chars).
    pub current: Option<usize>,
    /// Only the places inside this part of the text count.
    pub within: Option<Range<usize>>,
}

/// Where a view is when a look starts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FindAt {
    /// The version of the text.
    pub version: u64,
    /// The start of the main selection (chars).
    pub from: usize,
    pub chars: usize,
    /// The main selection (chars).
    pub range: Range<usize>,
    /// The selected text, when it is one line that can be looked for.
    pub selection: Option<String>,
}

/// A look through a whole text. It holds the text as it was when it was made.
pub struct FindScan {
    buf: Buffer,
    matcher: Matcher,
}

impl FindScan {
    /// Each place (chars), in the order of the text.
    pub fn run(self, stop: &AtomicBool) -> Result<Vec<Range<usize>>, Ended> {
        self.matcher.all(&self.buf, PLACES_MOST, stop)
    }

    /// The bytes of the text.
    pub fn bytes(&self) -> usize {
        self.buf.len_bytes()
    }
}

impl Documents {
    /// View V marks what FOUND says from the next frame on; none ends the marks.
    pub fn set_found(&mut self, v: Obj<ViewModel>, found: Option<Found>) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.found = found;
        }
    }

    /// Where view V is: none before its first frame.
    pub fn find_at(&mut self, v: Obj<ViewModel>) -> Option<FindAt> {
        let version = self.text_version(v);
        let most = self.shared.rules.copy_most;
        self.on_text(v, |t| {
            let main = t.main();
            let one_line = |r: Range<usize>| {
                let text = (!r.is_empty() && r.len() <= most).then(|| t.buf.slice(r));
                text.filter(|s| !s.contains(['\n', '\r']))
            };
            FindAt {
                version,
                from: main.range().start,
                chars: t.buf.len_chars(),
                range: main.range(),
                selection: one_line(main.range()),
            }
        })
    }

    /// A look through view V's text with MATCHER.
    pub fn find_scan(&mut self, v: Obj<ViewModel>, matcher: Matcher) -> Option<FindScan> {
        self.on_text(v, |t| FindScan {
            buf: t.buf.view(),
            matcher,
        })
    }

    /// WITH, as MATCHER reads it, in each of PLACES of view V, which are from the top: one step.
    pub fn replace_places(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        matcher: &Matcher,
        places: &[Range<usize>],
        with: &str,
    ) -> villa::Result<usize> {
        self.editable(v)?;
        // where the first of the new texts ends
        let mut end = 0;
        self.step_view(b, e, v, |d, sels| {
            let buf = d.buffer();
            let edits: Vec<Edit> = places
                .iter()
                .map(|r| Edit {
                    at: r.start,
                    del: r.len(),
                    ins: matcher.replacement(buf, r, with),
                })
                .collect();
            end = edits.first().map_or(0, |x| x.at + x.ins.chars().count());
            let moved = Moved::by(&edits);
            let after = sels.iter().map(|s| moved.sel(s)).collect();
            let typed = step(edits, after)?;
            Some(typed.made_as(Made::Command("find.replace".to_owned())))
        })?;
        Ok(end)
    }

    /// The next frame of view V shows the line of the char AT, in the middle when it did not show; the cursors stay.
    pub fn show_place(&mut self, v: Obj<ViewModel>, at: usize) {
        let line = self.on_text(v, |t| t.buf.line_of_char(at.min(t.buf.len_chars())));
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.start = line.map(|line| Start::Jump {
                to: None,
                line: Some(line),
            });
        }
    }

    /// A cursor at each of PLACES (chars) in view V, the main one first; nothing when they are too many.
    pub fn select_places(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        places: &[Range<usize>],
    ) -> Result<(), TooMany> {
        if places.len() > CURSORS_MOST {
            return Err(TooMany::places(places.len()));
        }
        let sels: Vec<Sel> = places
            .iter()
            .map(|r| Sel {
                anchor: r.start,
                head: r.end,
            })
            .collect();
        self.put_many(e, v, &sels, None);
        Ok(())
    }

    /// The one selection of view V is PLACE (chars), and it shows. The cursors of before can be taken back.
    pub fn select_place(&mut self, e: &mut Engine, v: Obj<ViewModel>, place: Range<usize>) {
        let sel = Sel {
            anchor: place.start,
            head: place.end,
        };
        self.put_many(e, v, &[sel], None);
    }
}
