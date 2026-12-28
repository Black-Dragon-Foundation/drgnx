//! A view's text input: the IME's preedit is display-only (an inlay at the caret, never in the document); a commit is
//! one step through the one writer, at every one of the user's cursors, which then stand after the text; a surrounding
//! delete is one step around the caret. A read-only view takes none of it.

use tafl::{Engine, Obj};

use super::{Erase, Source, ViewModel};
use crate::block::BlockId;
use crate::host::Documents;
use crate::input::{Handled, TextEv};

impl Documents {
    /// The view of view block B, when it takes text.
    fn typing_view(&self, b: BlockId) -> Option<Obj<ViewModel>> {
        match self.view_kind(b) {
            Some(vk) if !vk.read_only => match vk.src {
                Source::View(v) => Some(v),
                Source::Excerpts(_) => None,
            },
            _ => None,
        }
    }

    /// Text input EV for view block B (the window's focused block).
    pub(crate) fn view_text_input(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
        ev: TextEv,
    ) -> Handled {
        let Some(v) = self.typing_view(b) else {
            return Handled::No;
        };
        let done = match ev {
            TextEv::Preedit { text, .. } => {
                // a text that takes no edit takes no composition: it would show what can never go in
                let refused = self.editable(v);
                if let Some(p) = self.text.panes.get_mut(&v.key()) {
                    p.preedit = (!text.is_empty() && refused.is_ok()).then_some(text);
                }
                refused
            }
            TextEv::Commit(t) => {
                let composed = self
                    .text
                    .panes
                    .get_mut(&v.key())
                    .and_then(|p| p.preedit.take());
                self.type_text(b2, e, v, &t, composed.is_some())
            }
            TextEv::DeleteSurrounding { before, after } => {
                self.erase_around(b2, e, v, (before, after))
            }
        };
        match done {
            Ok(()) => Handled::Yes,
            Err(err) => {
                tracing::warn!("a view refused the text input: {err}");
                Handled::No
            }
        }
    }

    /// Backspace in view block B.
    pub(crate) fn view_backspace(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
    ) -> bool {
        self.typing_view(b)
            .is_some_and(|v| self.erase(b2, e, v, Erase::Back).is_ok())
    }

    /// The composition of view V, when it has one.
    pub fn composing(&self, v: Obj<ViewModel>) -> Option<&str> {
        self.text.panes.get(&v.key())?.preedit.as_deref()
    }

    /// The composition of view V is over: nothing of it stays.
    pub fn drop_composing(&mut self, v: Obj<ViewModel>) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.preedit = None;
        }
    }

    /// What an input method needs to know of the text at the cursor of view V: the part of its line before the cursor, at
    /// most MOST bytes of it.
    pub fn text_before(&self, v: Obj<ViewModel>, most: usize) -> Option<String> {
        let n = self.pane(v).ok()?.n;
        let st = self.text.store.state();
        let view = st.view(n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let head = view
            .cursors
            .get(st.me, buf)
            .ok()?
            .first()
            .map_or(0, |s| s.head);
        let start = buf.line_chars(buf.line_of_char(head))?.start;
        let mut text = buf.slice(start.max(head.saturating_sub(most))..head);
        let cut = (text.len().saturating_sub(most)..=text.len())
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(0);
        Some(text.split_off(cut))
    }
}
