//! The commands that change the text of a file (docs/develop/text-pane.md): what the keys do beside a typed character. The
//! edits themselves are the view's (`mynd`); a command acts on the view that has the focus of its window, else on the
//! file that shows there. A text that takes no edit says why, once for its tab.

use mynd::view::ViewModel;
use mynd::{Obj, TextEv};
use serde_json::json;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed, WindowAct};

impl App {
    /// The view that an edit in window OS is for.
    fn edited_view(&mut self, os: u64) -> villa::Result<Obj<ViewModel>> {
        self.docs
            .docs()
            .focused_view(os)
            .or_else(|| self.shown_view(os).map(|(_, v)| v))
            .ok_or_else(|| villa::Error::invalid("No file is open."))
    }

    /// The text of a file changed: every window that shows it, or a mark of it, draws again.
    fn edited(&mut self) -> Changed {
        self.sync_chrome();
        self.all_dirty()
    }

    /// Run the edit command ID in window OS.
    pub(crate) fn edit_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        let view = self.edited_view(os)?;
        if let Some(said) = self.refuse_edit(view) {
            return Ok(said);
        }
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        match id {
            "edit.delete-backward" => docs.erase(b, e, view, true)?,
            "edit.delete-forward" => docs.erase(b, e, view, false)?,
            "edit.newline" => docs.new_line(b, e, view)?,
            "edit.cut" => {
                if let Some(text) = docs.cut_selection(b, e, view)? {
                    self.shell_acts.push((os, WindowAct::CopyText(text)));
                }
            }
            // the turn asks the desktop for the text ([`App::turn`])
            "edit.paste" => self.paste = Some(os),
            "edit.undo" | "edit.redo" => {
                let redo = id == "edit.redo";
                match docs.undo_text(b, e, view, redo)? {
                    skjal::Undone::Done(_) => {}
                    skjal::Undone::Nothing => self.say_undo(redo, false),
                    skjal::Undone::Gone => self.say_undo(redo, true),
                }
            }
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(self.edited())
    }

    /// Why an undo (or a REDO) changed nothing: there is no step, or its text is GONE.
    fn say_undo(&mut self, redo: bool, gone: bool) {
        let verb = if redo { "redo" } else { "undo" };
        let (title, text) = if gone {
            (
                format!("The {verb} changed nothing"),
                "Others removed the text of your last step.",
            )
        } else {
            (
                format!("There is nothing to {verb}"),
                if redo {
                    "You took no step back in this file."
                } else {
                    "You made no change in this file."
                },
            )
        };
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title,
            text: text.to_owned(),
            key: Some(DedupTag(format!("edit:{verb}"))),
            ..Notice::default()
        });
    }

    /// `file.save` in window OS: a refusal and a failure are notices of the save itself.
    pub(crate) fn save_command(&mut self, os: u64) -> villa::Result<Changed> {
        let view = self.edited_view(os)?;
        self.save_view(view)?;
        Ok(self.edited())
    }

    /// GOT from the clipboard goes in at the cursor of window OS, as one step; a clipboard with no text changes nothing.
    pub(crate) fn paste_from(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        got: villa::Result<Option<String>>,
    ) -> Changed {
        let done = got.and_then(|text| {
            let Some(text) = text.filter(|t| !t.is_empty()) else {
                return Ok(());
            };
            let view = self.edited_view(os)?;
            self.docs
                .documents()
                .paste_text(b, &mut self.engine, view, &text)
        });
        match done {
            Ok(()) => self.edited(),
            Err(e) => self.command_failed("edit.paste", &e),
        }
    }

    /// TEXT (a typed character, or what an input method sends) for view VIEW, which has the focus of window OS.
    pub(crate) fn view_input(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        text: TextEv,
    ) -> Changed {
        let docs = self.docs.documents();
        // a composition is no edit: it shows in this view only, and a text that takes no edit shows none
        if matches!(text, TextEv::Preedit { .. }) {
            docs.text_input(b, &mut self.engine, os, text);
            return self.dirty(os);
        }
        if let Some(said) = self.refuse_edit(view) {
            return said;
        }
        let docs = self.docs.documents();
        let TextEv::Commit(t) = &text else {
            docs.text_input(b, &mut self.engine, os, text);
            return self.edited();
        };
        let composed = docs.composing(view).is_some();
        docs.drop_composing(view);
        // a text that did not go in is never lost without a word
        if let Err(e) = docs.type_text(b, &mut self.engine, view, t, composed) {
            self.notices.post(Notice {
                source: "editor".into(),
                level: Level::Error,
                title: "The text did not go in".to_owned(),
                text: e.to_string(),
                key: Some(DedupTag("edit:type".to_owned())),
                ..Notice::default()
            });
        }
        self.edited()
    }
}

macro_rules! edit_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            handler: |_cx, _args| Ok(json!({ "edit": $id })),
        }
    };
}

edit_command!(
    "edit.delete-backward",
    "Delete the character before the cursor",
    "Delete the selection; with nothing selected, the character before the cursor, or the end of the line before."
);
edit_command!(
    "edit.delete-forward",
    "Delete the character after the cursor",
    "Delete the selection; with nothing selected, the character after the cursor, or the end of its line."
);
edit_command!(
    "edit.newline",
    "New line",
    "Start a new line at the cursor, with the line ending of the file."
);
edit_command!(
    "edit.undo",
    "Undo",
    "Take back your last step in the file. What others changed since stays."
);
edit_command!(
    "edit.redo",
    "Redo",
    "Bring back the step that the last undo took back. A new edit ends it."
);
edit_command!(
    "edit.cut",
    "Cut",
    "Put the selected text on the clipboard and delete it. With nothing selected it does nothing."
);
edit_command!(
    "edit.paste",
    "Paste",
    "Put the text of the clipboard in the place of the selection, or at the cursor, as one step."
);
