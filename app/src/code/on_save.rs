//! Format on save (the settings `format.on-save` and `format.on-save-languages`): the file is saved first, then its
//! language server formats the saved text, the edits are one undo step and the file is saved again. So a server that is
//! slow or away never holds a save back: the file stays as it was typed, and the status bar says so.

use std::path::{Path, PathBuf};

use mynd::Obj;
use mynd::view::{Mark, ViewModel};
use runstav::methods::lsp::LspAnswer;
use serde_json::json;

use super::{Want, mark_of};
use crate::frame::App;
use crate::lsp::Asked;

const ON_SAVE: &str = "format.on-save";
const ON_SAVE_LANGUAGES: &str = "format.on-save-languages";
/// What the hub says of a file that no pack has a server for: a save of one says nothing.
const NO_SERVER: &str = "no pack names a language server";

/// A saved file that waits for its format.
pub(super) struct Formatting {
    os: u64,
    view: Obj<ViewModel>,
    path: PathBuf,
    /// The version of the text that was saved.
    version: u64,
    /// None while the save is written.
    asked: Option<Asked<villa::Result<LspAnswer>>>,
}

impl App {
    fn formats_on_save(&mut self, view: Obj<ViewModel>) -> bool {
        let language = self.docs.docs().language_of(view).unwrap_or_default();
        let skipan = self.settings.skipan();
        skipan.get::<bool>(ON_SAVE).unwrap_or(false)
            || skipan
                .get::<Vec<String>>(ON_SAVE_LANGUAGES)
                .is_ok_and(|all| all.contains(&language))
    }

    /// The user saved view VIEW of window OS.
    pub(crate) fn format_after_save(&mut self, os: u64, view: Obj<ViewModel>) {
        if !self.formats_on_save(view) {
            return;
        }
        let Some(path) = self.file_of_view(view) else {
            return;
        };
        let Some(spot) = self.docs.docs().spot(view) else {
            return;
        };
        self.code.formatting.retain(|f| f.view != view);
        self.code.formatting.push(Formatting {
            os,
            view,
            path,
            version: spot.version,
            asked: None,
        });
    }

    fn saved_without(&mut self, os: u64, why: &str) {
        self.code_say(os, format!("Saved without format: {why}"));
    }

    /// Asks for the format of each file whose save is on disk. Whether something changed on the screen.
    pub(super) fn format_step(&mut self) -> bool {
        if self.code.formatting.iter().all(|f| f.asked.is_some()) || self.saves_pending() > 0 {
            return false;
        }
        let mut changed = false;
        for mut f in std::mem::take(&mut self.code.formatting) {
            if f.asked.is_some() {
                self.code.formatting.push(f);
                continue;
            }
            let Some(tab) = self.tab_of_view(f.view) else {
                continue;
            };
            let snap = self.workbench.snapshot(&mut self.engine);
            let dirty = snap.parts().tabs.get(&tab).is_some_and(|t| t.dirty);
            if self.docs.docs().spot(f.view).map(|s| s.version) != Some(f.version) {
                self.saved_without(f.os, "the text changed.");
                changed = true;
                continue;
            }
            // a save that failed has its own notice
            if dirty {
                continue;
            }
            let more = json!({"tab_size": 4, "spaces": true});
            f.asked = self.ask_server(Want::Format, &f.path, more);
            if f.asked.is_some() {
                self.code.formatting.push(f);
            } else {
                self.saved_without(f.os, "the hub does not answer.");
                changed = true;
            }
        }
        changed
    }

    /// The answer NUMBER, when it is of a format after a save.
    pub(super) fn format_came(&mut self, b: &saman::Blocking, number: u64) -> bool {
        let of = |f: &Formatting| f.asked.as_ref().is_some_and(|a| a.number == number);
        let Some(at) = self.code.formatting.iter().position(of) else {
            return false;
        };
        let f = self.code.formatting.remove(at);
        let Some(answer) = f.asked.as_ref().and_then(Asked::take) else {
            return true;
        };
        match answer.and_then(|a| a) {
            Ok(answer) => self.format_apply(b, &f, &answer),
            Err(e) if e.to_string().contains(NO_SERVER) => {}
            Err(e) => self.saved_without(f.os, &e.to_string()),
        }
        true
    }

    fn format_apply(&mut self, b: &saman::Blocking, f: &Formatting, answer: &LspAnswer) {
        if answer.edits.is_empty() || self.tab_of_view(f.view).is_none() {
            return;
        }
        let own = |p: &str| Path::new(p) == f.path;
        let edits: Vec<(Mark, String)> = answer
            .edits
            .iter()
            .filter(|e| own(&e.place.path))
            .map(|e| (mark_of(&e.place), e.text.clone()))
            .collect();
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        match docs.apply_edits(b, e, f.view, f.version, &edits) {
            Ok(true) => {
                self.edited(f.os, f.view);
                match self.save_view(f.view) {
                    Ok(()) => {
                        self.edited(f.os, f.view);
                    }
                    Err(e) => self.code_say(f.os, format!("Formatted, not saved: {e}")),
                }
            }
            Ok(false) => self.saved_without(f.os, "the text changed."),
            Err(e) => self.saved_without(f.os, &e.to_string()),
        }
    }
}
