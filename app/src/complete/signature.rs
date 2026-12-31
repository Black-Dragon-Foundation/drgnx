//! The signature of the call that the cursor is in (docs/guide/completion.md): asked of the language server after `(`
//! and `,`, shown over the line. While the list of completions is open it is a row of the list: a window has one such box.

use mynd::Obj;
use mynd::kit::MenuRow;
use mynd::view::ViewModel;
use serde_json::json;

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::lsp::Asked;
use crate::menus::At;

/// The label of the signature, and the words of its active parameter.
type Shown = (String, String);

pub(super) struct Signature {
    os: u64,
    view: Obj<ViewModel>,
    /// The line of the cursor when it was asked.
    line: usize,
    shown: Option<Shown>,
    asking: Option<Asked<Option<Shown>>>,
}

fn row_of((label, argument): &Shown) -> MenuRow {
    MenuRow {
        words: label.clone(),
        key: argument.clone(),
        off: true,
        part: true,
        ..MenuRow::default()
    }
}

impl App {
    /// The signature that shows in window OS, and the words of its active parameter: for a test.
    #[doc(hidden)]
    pub fn signature_words(&self, os: u64) -> Option<(String, String)> {
        let s = self.completion.signature.as_ref().filter(|s| s.os == os)?;
        s.shown.clone()
    }

    /// Whether a signature shows, or is asked for, in window OS.
    pub(super) fn signing(&self, os: u64) -> bool {
        self.completion
            .signature
            .as_ref()
            .is_some_and(|s| s.os == os)
    }

    /// The server is asked for the signature at the cursor of VIEW.
    pub(super) fn signature_ask(&mut self, os: u64, view: Obj<ViewModel>) {
        let Some(before) = self.docs.docs().before_cursor(view) else {
            return;
        };
        let Some(path) = self.file_of_view(view) else {
            return;
        };
        let place = json!({"line": before.line, "column": before.bytes});
        let asking = self.lsp_ask(
            "lsp/signature",
            &path,
            place,
            Msg::ServerSignature,
            |answer| {
                let i = usize::try_from(answer.signature.unwrap_or(0)).ok()?;
                let label = answer.signatures.into_iter().nth(i)?;
                Some((label, answer.argument.unwrap_or_default()))
            },
        );
        // what shows stays until the answer comes
        let old = self.completion.signature.take();
        let shown = old.filter(|s| s.view == view).and_then(|s| s.shown);
        if asking.is_some() {
            self.completion.signature = Some(Signature {
                os,
                view,
                line: before.line,
                shown,
                asking,
            });
        }
    }

    /// The user typed TEXT, or erased (an empty one): a call opens its signature, and an open one is asked again.
    pub(super) fn signature_typed(&mut self, os: u64, view: Obj<ViewModel>, text: &str) {
        let docs = self.docs.docs();
        let opens = matches!(text, "(" | ",") && !docs.in_comment(view);
        let open = self
            .completion
            .signature
            .as_ref()
            .is_some_and(|s| s.view == view);
        if (opens && !self.is_prose(view)) || open {
            self.signature_ask(os, view);
        }
    }

    /// The server answered the question NUMBER.
    pub(crate) fn signature_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let asked = |s: &mut Signature| s.asking.as_ref().is_some_and(|a| a.number == number);
        let Some(mut s) = self.completion.signature.take_if(asked) else {
            return Changed::Nothing;
        };
        let got = s.asking.take().and_then(|a| a.take());
        let line = self.docs.docs().before_cursor(s.view).map(|x| x.line);
        let here = line == Some(s.line) && self.docs.docs().keys_view(s.os) == Some(s.view);
        let os = s.os;
        match got {
            Some(Ok(Some(shown))) if here => {
                s.shown = Some(shown);
                self.completion.signature = Some(s);
                if self.completing(os) {
                    self.complete_show(b);
                } else {
                    self.signature_show(b, os);
                }
                self.all_dirty()
            }
            _ => self.signature_hide(os, s.shown.is_some()),
        }
    }

    /// The row of the signature in window OS, when one shows.
    pub(super) fn signature_row(&self, os: u64) -> Option<MenuRow> {
        let s = self.completion.signature.as_ref().filter(|s| s.os == os)?;
        s.shown.as_ref().map(row_of)
    }

    /// The signature of window OS stands alone over the line.
    pub(super) fn signature_show(&mut self, b: &saman::Blocking, os: u64) {
        let Some(s) = self.completion.signature.as_ref().filter(|s| s.os == os) else {
            return;
        };
        let (Some(row), view) = (s.shown.as_ref().map(row_of), s.view) else {
            return;
        };
        if let Some(caret) = self.docs.docs().drawn_caret(view) {
            self.show_list(b, os, &[row], At::Over(caret), None, false);
        }
    }

    fn signature_hide(&mut self, os: u64, shown: bool) -> Changed {
        if shown && !self.completing(os) {
            return self.hide_list(os);
        }
        Changed::Nothing
    }

    /// The signature of window OS ends.
    pub(super) fn signature_close(&mut self, os: u64) -> Changed {
        match self.completion.signature.take_if(|s| s.os == os) {
            Some(s) => self.signature_hide(os, s.shown.is_some()),
            None => Changed::Nothing,
        }
    }
}
