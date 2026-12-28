//! A view's text input: the IME's preedit is display-only (an inlay at the caret, never in the document); a commit is
//! one transaction through the one writer, at every one of the user's cursors, which then stand after the text; a
//! surrounding delete is one edit around the caret. A read-only view takes none of it.

use skjal::Sel;
use tafl::Engine;
use vefr::Edit;

use super::Source;
use crate::block::BlockId;
use crate::host::Documents;
use crate::input::{Handled, TextEv};

impl Documents {
    /// Text input EV for view block B (the window's focused block).
    pub(crate) fn view_text_input(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
        ev: TextEv,
    ) -> Handled {
        let Some(vk) = self.view_kind(b) else {
            return Handled::No;
        };
        let (Source::View(v), false) = (vk.src, vk.read_only) else {
            return Handled::No;
        };
        let key = v.key();
        let me = self.text.store.me();
        let (Ok(sels), Ok(doc)) = (self.cursors_of(v, me), self.view_doc(v)) else {
            return Handled::No;
        };
        let (eds, after) = match ev {
            TextEv::Preedit { text: t, .. } => {
                if let Some(p) = self.text.panes.get_mut(&key) {
                    p.preedit = (!t.is_empty()).then_some(t);
                }
                return Handled::Yes;
            }
            TextEv::Commit(t) => {
                if let Some(p) = self.text.panes.get_mut(&key) {
                    p.preedit = None;
                }
                typed(&sels, &t)
            }
            TextEv::DeleteSurrounding { before, after } => {
                let Some(c) = sels.first().map(|s| s.head) else {
                    return Handled::No;
                };
                let at = c.saturating_sub(before);
                let ed = Edit {
                    at,
                    del: (c - at) + after,
                    ins: String::new(),
                };
                (
                    vec![ed],
                    vec![Sel {
                        anchor: at,
                        head: at,
                    }],
                )
            }
        };
        if eds.is_empty() {
            return Handled::Yes;
        }
        match self.write_text(b2, e, doc, me, eds, Some((v, after))) {
            Ok(_) => Handled::Yes,
            Err(err) => {
                tracing::warn!("a view refused the text input: {err}");
                Handled::No
            }
        }
    }

    /// Backspace in view block B: the char before each of the user's cursors goes (a selection goes whole).
    pub(crate) fn view_backspace(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
    ) -> bool {
        let Some(vk) = self.view_kind(b) else {
            return false;
        };
        let (Source::View(v), false) = (vk.src, vk.read_only) else {
            return false;
        };
        let me = self.text.store.me();
        let (Ok(mut sels), Ok(doc)) = (self.cursors_of(v, me), self.view_doc(v)) else {
            return false;
        };
        sels.sort_by_key(|s| s.anchor.min(s.head));
        let mut eds = Vec::new();
        let mut after = Vec::new();
        let mut gone = 0usize;
        for s in &sels {
            let (a, z) = (s.anchor.min(s.head), s.anchor.max(s.head));
            let from = if a == z { a.saturating_sub(1) } else { a };
            let at = from - gone;
            after.push(Sel {
                anchor: at,
                head: at,
            });
            if from < z {
                eds.push(Edit {
                    at,
                    del: z - from,
                    ins: String::new(),
                });
                gone += z - from;
            }
        }
        if eds.is_empty() {
            return true;
        }
        self.write_text(b2, e, doc, me, eds, Some((v, after)))
            .is_ok()
    }
}

/// Text T typed at every selection of SELS (a selection is replaced): the edits in order, each at the text the ones
/// before it left, and the cursors after them.
fn typed(sels: &[Sel], t: &str) -> (Vec<Edit>, Vec<Sel>) {
    let mut sels = sels.to_vec();
    sels.sort_by_key(|s| s.anchor.min(s.head));
    let n = t.chars().count();
    let mut shift: isize = 0;
    let mut eds = Vec::with_capacity(sels.len());
    let mut after = Vec::with_capacity(sels.len());
    for s in &sels {
        let (a, z) = (s.anchor.min(s.head), s.anchor.max(s.head));
        let at = (a as isize + shift) as usize;
        eds.push(Edit {
            at,
            del: z - a,
            ins: t.to_string(),
        });
        shift += n as isize - (z - a) as isize;
        let c = at + n;
        after.push(Sel { anchor: c, head: c });
    }
    (eds, after)
}
