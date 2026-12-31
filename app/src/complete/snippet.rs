//! The places of a snippet that was taken from the list: Tab and Shift+Tab go between them, before every other use of
//! Tab. Esc, the last place, or a cursor outside the snippet ends it.

use std::ops::Range;

use lykill::{KeyCode, KeyEvent, Named};
use mynd::Obj;
use mynd::view::{Held, ViewModel};
use runstav::methods::lsp::SnippetPlace;
use skjal::Sel;

use crate::frame::{App, Changed};

pub(super) struct Snippet {
    os: u64,
    view: Obj<ViewModel>,
    whole: Held,
    /// The ranges of each stop, in the order of Tab; the last is where the snippet ends.
    stops: Vec<Vec<Held>>,
    at: usize,
}

/// The ranges of the text of each stop of PLACES, for a snippet that starts at character START.
fn stops_of(places: &[SnippetPlace], start: usize) -> Vec<Vec<Range<usize>>> {
    let mut out: Vec<(u32, Vec<Range<usize>>)> = Vec::new();
    for p in places {
        let from = start + p.at as usize;
        let range = from..from + p.len as usize;
        match out.last_mut() {
            Some((stop, ranges)) if *stop == p.stop => ranges.push(range),
            _ => out.push((p.stop, vec![range])),
        }
    }
    out.into_iter().map(|(_, ranges)| ranges).collect()
}

impl App {
    /// The text INSERT with PLACES went in before the one cursor of VIEW: its first place is marked.
    pub(super) fn snippet_starts(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        insert: &str,
        places: &[SnippetPlace],
    ) {
        self.completion.snippet = None;
        let docs = self.docs.docs();
        let by = docs.user_writer();
        let cursor = docs.cursors_of(view, by).ok();
        let Some(end) = cursor.and_then(|c| c.first().map(|s| s.head)) else {
            return;
        };
        let Some(start) = end.checked_sub(insert.chars().count()) else {
            return;
        };
        let whole = docs
            .hold(view, std::slice::from_ref(&(start..end)))
            .and_then(|w| w.first().copied());
        let ranges = stops_of(places, start);
        let stops: Option<Vec<Vec<Held>>> = ranges.iter().map(|r| docs.hold(view, r)).collect();
        let (Some(whole), Some(stops)) = (whole, stops) else {
            return;
        };
        self.completion.snippet = Some(Snippet {
            os,
            view,
            whole,
            stops,
            at: 0,
        });
        self.snippet_goes(0);
    }

    /// The cursors take the places of stop TO; at the last stop the snippet ends.
    fn snippet_goes(&mut self, to: usize) {
        let Some(mut s) = self.completion.snippet.take() else {
            return;
        };
        let docs = self.docs.documents();
        let ranges = s.stops.get(to).and_then(|held| docs.held(s.view, held));
        let Some(ranges) = ranges else {
            return;
        };
        let sels: Vec<Sel> = ranges
            .iter()
            .map(|r| Sel {
                anchor: r.start,
                head: r.end,
            })
            .collect();
        let by = docs.user_writer();
        docs.end_step(s.view);
        if let Err(e) = docs.set_cursors(&mut self.engine, s.view, by, &sels) {
            tracing::warn!("the place of the snippet was not marked: {e}");
            return;
        }
        if to + 1 < s.stops.len() {
            s.at = to;
            self.completion.snippet = Some(s);
        }
    }

    /// Whether the key EV is one of the snippet's in window OS: the stop to go to, or none to end it.
    fn snippet_step(&self, os: u64, ev: KeyEvent) -> Option<Option<usize>> {
        let s = self.completion.snippet.as_ref()?;
        let docs = self.docs.docs();
        if s.os != os || docs.keys_view(os) != Some(s.view) {
            return None;
        }
        let by = docs.user_writer();
        let cursors = docs.cursors_of(s.view, by).ok()?;
        let whole = docs.held(s.view, &[s.whole])?.pop()?;
        let head = cursors.first()?.head;
        if head < whole.start || head > whole.end {
            return Some(None);
        }
        match ev.key {
            KeyCode::Named(Named::Escape) if !self.completing(os) => Some(None),
            KeyCode::Named(Named::Tab) => {
                // a selection that the user made indents as it always does
                let here = docs.held(s.view, s.stops.get(s.at)?)?;
                let own = |sel: &Sel| {
                    let range = sel.anchor.min(sel.head)..sel.anchor.max(sel.head);
                    range.is_empty() || here.contains(&range)
                };
                if !cursors.iter().all(own) {
                    return None;
                }
                Some(Some(if ev.shift {
                    s.at.saturating_sub(1)
                } else {
                    s.at + 1
                }))
            }
            _ => None,
        }
    }

    /// The key EV of window OS, before the list of completions has it: Tab and Esc in a snippet; a signature goes at Esc
    /// and at keys that leave its line.
    pub(crate) fn snippet_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let leaves = matches!(
            ev.key,
            KeyCode::Named(
                Named::Up
                    | Named::Down
                    | Named::PageUp
                    | Named::PageDown
                    | Named::Home
                    | Named::End
                    | Named::Enter
            )
        );
        if !plain || (leaves && !self.completing(os)) {
            self.signature_close(os);
        }
        if !plain {
            return None;
        }
        match self.snippet_step(os, ev) {
            Some(Some(to)) => {
                self.complete_close(os);
                self.snippet_goes(to);
                let view = self.docs.docs().keys_view(os)?;
                Some(self.edited(os, view))
            }
            Some(None) => {
                self.completion.snippet = None;
                // only Esc is taken by the end of a snippet
                let esc = ev.key == KeyCode::Named(Named::Escape);
                esc.then(|| self.all_dirty())
            }
            None => {
                let esc = ev.key == KeyCode::Named(Named::Escape);
                if esc && !self.completing(os) && self.signing(os) {
                    return Some(self.signature_close(os));
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    /// Proves: the places of one stop are one step of Tab, at their characters of the text.
    #[test]
    fn the_places_of_a_stop_go_together() {
        let p = |stop, at, len| SnippetPlace { stop, at, len };
        let places = [p(1, 0, 1), p(1, 6, 1), p(2, 2, 3), p(0, 8, 0)];
        let want = vec![vec![10..11, 16..17], vec![12..15], vec![18..18]];
        assert_eq!(stops_of(&places, 10), want);
    }
}
