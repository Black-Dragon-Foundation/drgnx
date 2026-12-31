//! The places of the text that the find card looks for (docs/develop/text-pane.md, "Find in file"). A view keeps what
//! is looked for, and its rows mark the places that show, so a long list of places costs no object. The whole list is
//! made by a [`FindScan`], which runs on a thread of its own and can be stopped.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use skjal::{CURSORS_MOST, Sel};
use tafl::{Engine, Obj};
use vefr::Buffer;

use super::motion::COPY_MAX;
use super::{Start, TooMany, ViewModel};
use crate::host::Documents;

/// The most places that a look keeps.
pub const PLACES_MOST: usize = 1_000_000;

/// How many chars a look reads before it asks whether it is to stop.
const CHUNK: usize = 256 << 10;

/// What a view marks.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    pub needle: String,
    /// Where the place that is gone to starts (chars).
    pub current: Option<usize>,
}

/// Where a view is when a look starts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FindAt {
    /// The version of the text.
    pub version: u64,
    /// The start of the main selection (chars).
    pub from: usize,
    pub chars: usize,
    /// The selected text, when it is one line that can be looked for.
    pub selection: Option<String>,
}

/// A look through a whole text for NEEDLE. It holds the text as it was when it was made.
pub struct FindScan {
    buf: Buffer,
    needle: String,
}

impl FindScan {
    /// Where each place starts (chars), in the order of the text; two never share a char. Nothing when STOP was set.
    pub fn run(self, stop: &AtomicBool) -> Option<Vec<usize>> {
        let n = self.needle.chars().count();
        let len = self.buf.len_chars();
        let mut places: Vec<usize> = Vec::new();
        let mut free = 0;
        for start in (0..len).step_by(CHUNK) {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            // a place may start in this part and end in the next one
            let to = (start + CHUNK + n.saturating_sub(1)).min(len);
            for r in self.buf.find(&self.needle, start.max(free)..to) {
                if r.start >= start + CHUNK {
                    break;
                }
                free = r.end;
                places.push(r.start);
                if places.len() == PLACES_MOST {
                    return Some(places);
                }
            }
        }
        Some(places)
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
            p.found = found.filter(|f| !f.needle.is_empty());
        }
    }

    /// Where view V is: none before its first frame.
    pub fn find_at(&mut self, v: Obj<ViewModel>) -> Option<FindAt> {
        let version = self.text_version(v);
        self.on_text(v, |t| {
            let main = t.main();
            let one_line = |r: Range<usize>| {
                let text = (!r.is_empty() && r.len() <= COPY_MAX).then(|| t.buf.slice(r));
                text.filter(|s| !s.contains(['\n', '\r']))
            };
            FindAt {
                version,
                from: main.range().start,
                chars: t.buf.len_chars(),
                selection: one_line(main.range()),
            }
        })
    }

    /// A look through view V's text for NEEDLE.
    pub fn find_scan(&mut self, v: Obj<ViewModel>, needle: String) -> Option<FindScan> {
        self.on_text(v, |t| FindScan {
            buf: t.buf.view(),
            needle,
        })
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
