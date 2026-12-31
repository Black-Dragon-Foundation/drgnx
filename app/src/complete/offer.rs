//! AI text at the cursor (docs/guide/completion.md, "AI text"): the hub builds the question and asks a model on this
//! machine (`complete/text`); this module shows what comes, and takes it at the user's key. It is off until the setting
//! `completion.ai` is on. A text that came after a key was pressed takes nothing from it.

use mynd::Obj;
use mynd::view::ViewModel;
use runstav::methods::complete::TextAnswer;
use serde_json::json;

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::lsp::Asked;

bod::command! {
    id: "completion.ai.take",
    title: "Take the AI text",
    doc: "Put the offered AI text into the file, as one step of undo.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "ai-take" })),
}

bod::command! {
    id: "completion.ai.word",
    title: "Take one word of the AI text",
    doc: "Put the next word of the offered AI text into the file, as one step of undo.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "ai-word" })),
}

bod::command! {
    id: "completion.ai.read",
    title: "Read the AI text",
    doc: "Say the offered AI text in the status line.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "ai-read" })),
}

/// Where the cursor is: its view, line, and byte in the line.
#[derive(Clone, Copy, PartialEq)]
struct Place {
    os: u64,
    view: Obj<ViewModel>,
    line: usize,
    bytes: usize,
}

/// The question and the text of the newest place.
pub(super) struct Offer {
    at: Place,
    seq: u64,
    /// What shows; empty while the answer is on its way.
    text: String,
    asking: Option<Asked<TextAnswer>>,
}

/// The first word of TEXT with what stands before it.
fn word_of(text: &str) -> &str {
    let start = text.len() - text.trim_start().len();
    let rest = &text[start..];
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let first = rest.chars().next().map_or(0, char::len_utf8);
    let end = match rest.chars().next() {
        Some(c) if word(c) => rest.find(|c| !word(c)),
        _ => Some(first),
    };
    &text[..start + end.unwrap_or(rest.len())]
}

impl App {
    pub(crate) fn ai_on(&self) -> bool {
        let got = self.settings.skipan().get::<bool>("completion.ai");
        got.unwrap_or_default()
    }

    /// Why the last question gave no text, as the hub said it.
    pub(crate) fn ai_off(&self) -> Option<&str> {
        self.completion.off.as_deref()
    }

    fn ai_battery_stop(&self) -> bool {
        let got = self
            .settings
            .skipan()
            .get::<bool>("completion.ai-battery-stop");
        got.unwrap_or_default()
    }

    fn ai_tokens(&self, key: &str, otherwise: u32) -> u32 {
        let got = self.settings.skipan().get::<i64>(key);
        got.ok()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(otherwise)
    }

    fn offer_place(&self, os: u64, view: Obj<ViewModel>) -> Option<Place> {
        let before = self.docs.docs().before_cursor(view)?;
        Some(Place {
            os,
            view,
            line: before.line,
            bytes: before.bytes,
        })
    }

    /// The number of the AI text that window OS shows now; 0 for none.
    pub(crate) fn offer_seen(&self, os: u64) -> u64 {
        let shown = self.completion.offer.as_ref();
        let shown = shown.filter(|o| o.at.os == os && !o.text.is_empty());
        shown.map_or(0, |o| o.seq)
    }

    /// The AI text ends, and a question for one is of no use.
    pub(super) fn offer_close(&mut self) -> Changed {
        let Some(offer) = self.completion.offer.take() else {
            return Changed::Nothing;
        };
        if offer.asking.is_some() {
            // the answer is not waited for; the hub ends the model's work
            drop(
                self.hub_ask("complete/cancel", json!({}), Msg::AiText, |_| {
                    Err::<TextAnswer, _>(villa::Error::unavailable("cancelled"))
                }),
            );
        }
        if offer.text.is_empty() {
            return Changed::Nothing;
        }
        self.docs
            .documents()
            .end_preview(&mut self.engine, offer.at.view);
        self.all_dirty()
    }

    /// The offered text shows in its view, after a change of it or of the list.
    pub(super) fn offer_show(&mut self) {
        let Some(offer) = self.completion.offer.as_ref() else {
            return;
        };
        if offer.text.is_empty() {
            return;
        }
        let (at, text) = (offer.at, offer.text.clone());
        let lines = text.split('\n').count() - 1;
        // with the list open only the first line shows
        let (shown, words) = if self.completing(at.os) && lines > 0 {
            let first = text.split('\n').next().unwrap_or_default().to_owned();
            (first, format!("+{lines} lines  Alt+L"))
        } else {
            (text, "Alt+L".to_owned())
        };
        let docs = self.docs.documents();
        if let Err(e) = docs.show_offer(&mut self.engine, at.view, &shown, &words) {
            tracing::warn!("the AI text does not show: {e}");
            self.completion.offer = None;
        }
    }

    /// The user typed or erased in VIEW of window OS; TYPED is what they typed. Text that they typed out of the
    /// offered one keeps the rest of it; anything else asks anew.
    pub(super) fn offer_typed(&mut self, os: u64, view: Obj<ViewModel>, typed: &str) {
        let now = self.offer_place(os, view);
        if let (Some(now), Some(offer)) = (now, self.completion.offer.as_mut())
            && !typed.is_empty()
            && (offer.at.view, offer.at.line) == (view, now.line)
            && offer.at.bytes + typed.len() == now.bytes
            && offer.text.len() > typed.len()
            && offer.text.starts_with(typed)
        {
            offer.text.drain(..typed.len());
            offer.at = now;
            self.offer_show();
            return;
        }
        self.offer_close();
        if self.ai_on() {
            self.offer_ask(os, view);
        }
    }

    fn offer_ask(&mut self, os: u64, view: Obj<ViewModel>) {
        let docs = self.docs.docs();
        // one text cannot be right for different lines
        if docs.previews(view) || !docs.same_before_cursors(view) {
            return;
        }
        let (Some(at), Some(path)) = (self.offer_place(os, view), self.file_of_view(view)) else {
            return;
        };
        self.ai_model_know();
        self.completion.last += 1;
        let seq = self.completion.last;
        let params = json!({
            "root": self.project_of(&path), "path": path, "line": at.line, "column": at.bytes, "seq": seq,
            "tokens": self.ai_tokens("completion.ai-tokens", 3000),
            "first_tokens": self.ai_tokens("completion.ai-first-tokens", 1200),
            "stop_on_battery": self.ai_battery_stop(),
        });
        let asking = self.hub_ask("complete/text", params, Msg::AiText, |v| {
            serde_json::from_value::<TextAnswer>(v).map_err(crate::lsp::unread)
        });
        if asking.is_some() {
            self.completion.offer = Some(Offer {
                at,
                seq,
                text: String::new(),
                asking,
            });
        }
    }

    /// The answer NUMBER came.
    pub(crate) fn ai_came(&mut self, number: u64) -> Changed {
        let asked = self
            .completion
            .offer
            .as_ref()
            .and_then(|o| o.asking.as_ref());
        if asked.is_none_or(|a| a.number != number) {
            return Changed::Nothing;
        }
        let Some(offer) = self.completion.offer.as_mut() else {
            return Changed::Nothing;
        };
        let Some(got) = offer.asking.as_ref().and_then(Asked::take) else {
            return Changed::Nothing;
        };
        offer.asking = None;
        let (at, seq) = (offer.at, offer.seq);
        let answer = match got {
            Ok(answer) if answer.seq == seq => answer,
            Ok(_) => return self.offer_close(),
            Err(e) => {
                tracing::debug!("no AI text: {e}");
                return self.offer_close();
            }
        };
        if let Some(why) = answer.off {
            // said once, not at each letter
            if why != "cancelled" && self.completion.off.as_deref() != Some(why.as_str()) {
                self.code_say(at.os, format!("AI text off: {why}"));
                self.completion.off = Some(why);
            }
            self.offer_close();
            return self.all_dirty();
        }
        self.completion.off = None;
        let keys = self.docs.docs().keys_view(at.os);
        if answer.text.trim().is_empty()
            || keys != Some(at.view)
            || self.offer_place(at.os, at.view) != Some(at)
        {
            return self.offer_close();
        }
        if let Some(offer) = self.completion.offer.as_mut() {
            offer.text = answer.text;
        }
        self.offer_show();
        self.all_dirty()
    }

    /// After each turn: an AI text ends when the cursor left its place.
    pub(crate) fn offer_sync(&mut self) -> bool {
        let Some(offer) = self.completion.offer.as_ref() else {
            return false;
        };
        let at = offer.at;
        let stays = self.docs.docs().keys_view(at.os) == Some(at.view)
            && self.offer_place(at.os, at.view) == Some(at);
        !stays && self.offer_close() != Changed::Nothing
    }

    /// The offered text, or its first word with WORD, goes into the file.
    pub(super) fn offer_take(&mut self, b: &saman::Blocking, word: bool) -> Changed {
        let Some(offer) = self
            .completion
            .offer
            .as_ref()
            .filter(|o| !o.text.is_empty())
        else {
            return Changed::Nothing;
        };
        let (at, text) = (offer.at, offer.text.clone());
        let taken = if word { word_of(&text) } else { &text }.to_owned();
        self.offer_close();
        self.complete_close(at.os);
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        docs.end_step(at.view);
        if let Err(e) = docs.accept_word(b, e, at.view, "", &taken, &[]) {
            let path = self.file_of_view(at.view).unwrap_or_default();
            self.say_not_typed(&path, &e);
            return self.all_dirty();
        }
        let changed = self.edited(at.os, at.view);
        let rest = &text[taken.len()..];
        if let Some(now) = self
            .offer_place(at.os, at.view)
            .filter(|_| !rest.is_empty())
        {
            self.completion.last += 1;
            self.completion.offer = Some(Offer {
                at: now,
                seq: self.completion.last,
                text: rest.to_owned(),
                asking: None,
            });
            self.offer_show();
        }
        changed
    }

    /// `completion.ai.*`, in window OS: the text that the screen showed when the key was pressed.
    pub(super) fn offer_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        let seen = self.pressed_text().unwrap_or_else(|| self.offer_seen(os));
        if seen == 0 || seen != self.offer_seen(os) {
            return Err(villa::Error::invalid("No AI text shows."));
        }
        Ok(match id {
            "completion.ai.word" => self.offer_take(b, true),
            "completion.ai.read" => {
                let text = self.offer_words(os).unwrap_or_default();
                self.code_say(os, format!("AI text: {text}"));
                self.all_dirty()
            }
            _ => self.offer_take(b, false),
        })
    }

    /// Esc and Tab, while no list is open: none when the key is not the text's.
    pub(super) fn offer_tab(&mut self, b: &saman::Blocking, os: u64) -> Option<Changed> {
        let seen = self.pressed_text().unwrap_or_else(|| self.offer_seen(os));
        if seen == 0 || seen != self.offer_seen(os) {
            return None;
        }
        let view = self.completion.offer.as_ref()?.at.view;
        let before = self.docs.docs().before_cursor(view)?;
        if before.head.trim().is_empty() {
            // on a line of blanks Tab always indents
            self.offer_close();
            return None;
        }
        Some(self.offer_take(b, false))
    }

    /// Esc ends the AI text of window OS; none when it shows none.
    pub(crate) fn offer_escape(&mut self, os: u64) -> Option<Changed> {
        (self.offer_seen(os) != 0 && !self.completing(os)).then(|| self.offer_close())
    }

    /// The AI text that window OS offers: for a test and a screen reader.
    #[doc(hidden)]
    pub fn offer_words(&self, os: u64) -> Option<String> {
        let shown = self.completion.offer.as_ref().filter(|o| o.at.os == os);
        shown.map(|o| o.text.clone()).filter(|t| !t.is_empty())
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::word_of;

    #[test]
    fn one_word_takes_its_blanks_or_one_sign() {
        assert_eq!(word_of("  alpha.beta"), "  alpha");
        assert_eq!(word_of(".beta"), ".");
        assert_eq!(word_of("x"), "x");
        assert_eq!(word_of("   "), "   ");
    }
}
