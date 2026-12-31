//! The commands that change the text of a file (docs/develop/text-pane.md): what the keys do beside a typed character. The
//! edits themselves are the view's (`mynd`); a command acts on the view that has the focus of its window, else on the
//! file that shows there. A text that takes no edit says why, once for its tab.

use std::path::Path;

use mynd::view::ViewModel;
use mynd::{Erase, LineOp, Obj, TextEv};
use serde_json::json;
use skra::pieces::How;
use smidja::Origin;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::paste::AskPaste;

pub(crate) fn now_ms() -> u64 {
    let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn clock(ms: u64) -> (i64, String) {
    let at = stund::local(ms / 1000);
    (
        at.day,
        format!("{:02}:{:02}", at.minute / 60, at.minute % 60),
    )
}

/// What the status bar says of an undo (or a REDO) of a change that was MADE before this start.
fn old_words(made: u64, redo: bool, now: u64) -> String {
    let ((day, time), (today, _)) = (clock(made), clock(now));
    let when = match today - day {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        _ => stund::day(made / 1000),
    };
    let did = if redo { "Redone" } else { "Undone" };
    format!("{did}: your change of {when}, {time}")
}

/// Why an undo goes no further back.
fn end_words(end: &skjal::history::End) -> String {
    use skjal::history::End;
    match end {
        End::Branch(branch) => {
            let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            format!("Older changes are from branch {branch}. They are in History.")
        }
        End::Gap { from, to } => {
            let ((_, from), (_, to)) = (clock(*from), clock(*to));
            format!("Nothing was kept from {from} to {to}.")
        }
        End::Secret => "This change has a secret text that is not kept.".to_owned(),
        End::TooLarge => "A change there was too large to keep.".to_owned(),
        End::Aged(days) => format!("Older changes are gone: {days} days."),
        End::Full => "Older changes are gone: the history is at its size limit.".to_owned(),
        End::MoreOnDisk => "Older changes are in History.".to_owned(),
    }
}

impl App {
    /// The view that an edit in window OS is for: the one that has the keys, also before a frame shows it.
    pub(crate) fn edited_view(&mut self, os: u64) -> villa::Result<Obj<ViewModel>> {
        self.docs
            .docs()
            .keys_view(os)
            .or_else(|| self.shown_view(os).map(|(_, v)| v))
            .ok_or_else(|| villa::Error::invalid("No file is open."))
    }

    /// The text of view VIEW in window OS changed: every window that shows it, or a mark of it, draws again. A preview tab
    /// with a text that is not saved is a tab of its own from now on: the next preview does not take its place.
    pub(crate) fn edited(&mut self, os: u64, view: Obj<ViewModel>) -> Changed {
        let doc = self.docs.docs().view_doc(view);
        let docs = self.docs.documents();
        let unsaved = |doc| docs.text_doc(doc, |d| crate::unsaved::is_unsaved(d.state()));
        if doc.and_then(unsaved).unwrap_or(false) {
            self.keep_tab(os, view);
        }
        self.sync_chrome();
        self.all_dirty()
    }

    /// The tab of view VIEW in window OS is no preview from now on.
    pub(crate) fn keep_tab(&mut self, os: u64, view: Obj<ViewModel>) {
        let Some(tab) = self.tab_of_view(view) else {
            return;
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        if snap.parts().tabs.get(&tab).is_some_and(|t| t.preview)
            && let Err(why) = self.intent(os, |d, _| d.pin(tab, Origin::User).map(|_| ()))
        {
            tracing::warn!("the edited tab stays a preview: {why}");
        }
    }

    /// Run the edit command ID in window OS. One that changes the text waits for the pastes before it.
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
        if let Some(done) = self.hold_command(os, view, id)? {
            return Ok(done);
        }
        if id == "edit.undo" && self.give_up_paste(view) {
            self.sync_chrome();
            return Ok(self.all_dirty());
        }
        self.edit_in(b, os, view, id)
    }

    /// [`App::edit_command`] in view VIEW, at once.
    pub(crate) fn edit_in(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        id: &str,
    ) -> villa::Result<Changed> {
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        match id {
            "edit.undo-in-selection" => return self.undo_in_selection(os, view),
            "edit.toggle-comment" => return self.toggle_comment(b, os, view),
            "edit.kill-to-letter" => {
                self.zap = Some(view);
                let words = "Type the letter to delete up to";
                self.said.insert(os, words.to_owned());
                self.sync_chrome();
                return Ok(self.dirty(os));
            }
            "edit.paste-deleted" => return self.paste_deleted(b, os, view),
            "edit.delete-backward" => docs.erase(b, e, view, Erase::Back)?,
            "edit.delete-forward" => docs.erase(b, e, view, Erase::Forward)?,
            "edit.delete-word-backward" => docs.erase(b, e, view, Erase::WordBack)?,
            "edit.delete-word-forward" => docs.erase(b, e, view, Erase::WordForward)?,
            "edit.delete-to-line-end" => docs.erase(b, e, view, Erase::LineEnd)?,
            "edit.kill-word-backward" => self.kill_in(b, os, view, Erase::WordBack)?,
            "edit.kill-word-forward" => self.kill_in(b, os, view, Erase::WordForward)?,
            "edit.kill-to-line-end" => self.kill_in(b, os, view, Erase::LineEnd)?,
            "edit.kill-line" => self.kill_in(b, os, view, Erase::Line)?,
            "edit.newline" => docs.new_line(b, e, view)?,
            "edit.cut" => {
                if let Some(taken) = docs.cut_selection(b, e, view)? {
                    self.copied(os, view, How::Cut, &taken);
                }
            }
            // the turn asks the desktop for the text ([`App::turn`])
            "edit.paste" | "edit.paste-indented" => {
                let fit = id == "edit.paste-indented";
                self.paste = Some(AskPaste { os, view, fit });
            }
            "edit.undo" | "edit.redo" => {
                let redo = id == "edit.redo";
                match docs.undo_text(b, e, view, redo)? {
                    skjal::Undone::Done(_) => {
                        if let Some(made) = docs.undone_old(view)? {
                            self.said.insert(os, old_words(made, redo, now_ms()));
                        }
                    }
                    skjal::Undone::Nothing => self.say_nothing(os, redo),
                    skjal::Undone::Gone => self.say_undo_gone(redo),
                    skjal::Undone::End(end) => {
                        self.said.insert(os, end_words(&end));
                    }
                }
            }
            _ => {
                let op = LineOp::of_command(id)
                    .ok_or_else(|| villa::Error::unavailable("The editor cannot do this yet."))?;
                docs.edit_lines(b, e, view, op)?;
            }
        }
        let changed = self.edited(os, view);
        if id == "edit.delete-backward" {
            self.complete_erased(b, os, view);
        }
        Ok(changed)
    }

    /// `edit.toggle-comment` in view VIEW, with the signs of the file's language; a notice when it has none.
    fn toggle_comment(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
    ) -> villa::Result<Changed> {
        let path = self.file_of_view(view).unwrap_or_default();
        let languages = self.languages().clone();
        let signs = languages
            .language_of(&path)
            .and_then(|id| languages.get(id))
            .and_then(|m| m.comments.as_ref());
        let Some(signs) = signs else {
            self.notices.post(Notice {
                source: "editor".into(),
                level: Level::Info,
                title: "No comment sign".to_owned(),
                text: "drgnx knows no comment sign for this kind of file.".to_owned(),
                key: Some(DedupTag("edit:comment".to_owned())),
                ..Notice::default()
            });
            return Ok(self.all_dirty());
        };
        let block = signs.block.as_ref().map(|[a, z]| (a.as_str(), z.as_str()));
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        docs.toggle_comment(b, e, view, signs.line.as_deref(), block)?;
        Ok(self.edited(os, view))
    }

    /// There is no step for an undo (or a REDO) in window OS: a word of the status bar, until the next key or command.
    pub(crate) fn say_nothing(&mut self, os: u64, redo: bool) {
        let words = if redo {
            "Nothing to redo"
        } else {
            "Nothing to undo"
        };
        self.said.insert(os, words.to_owned());
    }

    /// A key or a command comes in window OS: what the status bar said of the last one goes. Whether it said something.
    pub(crate) fn hush(&mut self, os: u64) -> bool {
        let said = self.said.remove(&os).is_some();
        if said {
            self.sync_chrome();
        }
        said
    }

    /// An undo (or a REDO) changed nothing, as others removed the text of its step.
    fn say_undo_gone(&mut self, redo: bool) {
        let verb = if redo { "redo" } else { "undo" };
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title: format!("The {verb} changed nothing"),
            text: "Others removed the text of your last step.".to_owned(),
            key: Some(DedupTag(format!("edit:{verb}"))),
            ..Notice::default()
        });
    }

    /// `file.save` in window OS: a refusal and a failure are notices of the save itself. It waits for the pastes before it.
    pub(crate) fn save_command(&mut self, os: u64) -> villa::Result<Changed> {
        let view = self.edited_view(os)?;
        // over the text of a file its History shows: the text under it is saved
        let under = self.tab_of_past(view).and_then(|t| self.view_of_tab(t));
        let view = under.unwrap_or(view);
        if self.is_piece(view) || self.is_field(view) {
            return Ok(Changed::Nothing);
        }
        match self.hold_command(os, view, "file.save")? {
            Some(done) => Ok(done),
            None => self.save_in(os, view),
        }
    }

    /// [`App::save_command`] in view VIEW, at once. While the strip asks what to do with the file, nothing is written.
    pub(crate) fn save_in(&mut self, os: u64, view: Obj<ViewModel>) -> villa::Result<Changed> {
        if let Some(tab) = self.tab_of_view(view)
            && self.save_asks(os, tab)
        {
            return Ok(self.all_dirty());
        }
        self.save_view(view)?;
        self.format_after_save(os, view);
        Ok(self.edited(os, view))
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
        let composed = docs.composing(view).is_some();
        docs.drop_composing(view);
        match self.hold_text(os, view, text, composed) {
            None => self.dirty(os),
            Some(text) => self.text_in(b, os, view, text, composed),
        }
    }

    /// [`App::view_input`] in view VIEW, at once; COMPOSED: an input method made the text.
    pub(crate) fn text_in(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        text: TextEv,
        composed: bool,
    ) -> Changed {
        // text that an input method commits while the box of a new name is open is for the box
        if let TextEv::Commit(t) = &text
            && self.name_typed(b, os, t)
        {
            return self.all_dirty();
        }
        if let TextEv::Commit(t) = &text
            && self.zap.take() == Some(view)
            && let Some(to) = t.chars().next()
        {
            if let Err(e) = self.kill_in(b, os, view, Erase::Through(to)) {
                let path = self.file_of_view(view).unwrap_or_default();
                self.say_not_typed(&path, &e);
            }
            return self.edited(os, view);
        }
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        let done = match &text {
            TextEv::Commit(t) => docs.type_text(b, e, view, t, composed),
            TextEv::DeleteSurrounding { before, after } => {
                docs.erase_around(b, e, view, (*before, *after))
            }
            TextEv::Preedit { .. } => Ok(()),
        };
        let typed = done.is_ok();
        if let Err(e) = done {
            let path = self.file_of_view(view).unwrap_or_default();
            self.say_not_typed(&path, &e);
        }
        let changed = self.edited(os, view);
        match &text {
            TextEv::Commit(t) if typed && !composed => self.complete_typed(b, os, view, t),
            _ => {
                self.complete_close(os);
            }
        }
        changed
    }

    /// A text that the user typed in the file PATH did not go in, because of WHY: it is never lost without a word.
    pub(crate) fn say_not_typed(&mut self, path: &Path, why: &villa::Error) {
        // the field of a message is no file
        let name = path
            .file_name()
            .map_or("the field".into(), |n| n.to_string_lossy());
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Error,
            title: "Your text was not typed".to_owned(),
            text: match why.kind() {
                // the text of before is in the journal, and a tab that opens the file reads it from there
                villa::Kind::NotFound => format!(
                    "drgnx could not open {name} for changes. The text you typed before is kept: close the tab and \
                     open it again."
                ),
                _ => format!("drgnx could not change {name}: {why}"),
            },
            key: Some(DedupTag("edit:type".to_owned())),
            ..Notice::default()
        });
    }
}

macro_rules! edit_command {
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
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
    "edit.undo-in-selection",
    "Undo in the selection",
    "Take your newest change in the selected text back, and leave all other text as it is. The same command again goes further back."
);
edit_command!(
    "edit.paste-deleted",
    "Paste the last deleted text",
    "Put the text that you deleted last in at the cursor. It does not change the clipboard."
);
edit_command!(
    "edit.delete-forward",
    "Delete the character after the cursor",
    "Delete the selection; with nothing selected, the character after the cursor, or the end of its line."
);
edit_command!(
    "edit.newline",
    "New line",
    "Start a new line at the cursor, with the line ending of the file and the indent of the line. After an opening bracket the new line has one level more."
);
edit_command!(
    "edit.delete-word-backward",
    "Delete the word before the cursor",
    "Delete the selection; with nothing selected, up to the start of the word before the cursor, or the end of the line before."
);
edit_command!(
    "edit.delete-word-forward",
    "Delete the word after the cursor",
    "Delete the selection; with nothing selected, up to the end of the word after the cursor, or the end of its line."
);
edit_command!(
    "edit.delete-to-line-end",
    "Delete to the end of the line",
    "Delete the selection; with nothing selected, the rest of the line, or at its end the end of the line."
);
edit_command!(
    "edit.kill-word-backward",
    "Kill the word before the cursor",
    "Delete as `edit.delete-word-backward` does, and let the next paste put the text in again. The clipboard of the desktop does not change. Kills one after the other are one text."
);
edit_command!(
    "edit.kill-word-forward",
    "Kill the word after the cursor",
    "Delete as `edit.delete-word-forward` does, and let the next paste put the text in again. The clipboard of the desktop does not change. Kills one after the other are one text."
);
edit_command!(
    "edit.kill-to-line-end",
    "Kill to the end of the line",
    "Delete as `edit.delete-to-line-end` does, and let the next paste put the text in again. The clipboard of the desktop does not change. Kills one after the other are one text."
);
edit_command!(
    "edit.kill-line",
    "Kill the line",
    "Delete the whole line of the cursor, and let the next paste put it in again. The clipboard of the desktop does not change. Kills one after the other are one text."
);
edit_command!(
    "edit.tab",
    "Tab",
    "Go to the next level of the indent at the cursor. With a selection over lines, indent those lines."
);
edit_command!(
    "edit.indent",
    "Indent the line",
    "Move the lines of the cursors one level to the right.",
    bod::Group::at(bod::Menu::Edit, 3, 1).short("Indent")
);
edit_command!(
    "edit.outdent",
    "Outdent the line",
    "Move the lines of the cursors one level to the left.",
    bod::Group::at(bod::Menu::Edit, 3, 2).short("Outdent")
);
edit_command!(
    "edit.delete-line",
    "Delete the line",
    "Delete the lines of the cursors.",
    bod::Group::at(bod::Menu::Edit, 3, 8)
);
edit_command!(
    "edit.move-line-up",
    "Move the line up",
    "The lines of the cursors change places with the line before them.",
    bod::Group::at(bod::Menu::Edit, 3, 3)
);
edit_command!(
    "edit.move-line-down",
    "Move the line down",
    "The lines of the cursors change places with the line after them.",
    bod::Group::at(bod::Menu::Edit, 3, 4)
);
edit_command!(
    "edit.copy-line-up",
    "Copy the line up",
    "Put the lines of the cursors in a second time; the cursors are in the upper ones.",
    bod::Group::at(bod::Menu::Edit, 3, 5)
);
edit_command!(
    "edit.copy-line-down",
    "Copy the line down",
    "Put the lines of the cursors in a second time; the cursors are in the lower ones.",
    bod::Group::at(bod::Menu::Edit, 3, 6)
);
edit_command!(
    "edit.join-lines",
    "Join the lines",
    "Put the next line at the end of the line, or make the selected lines one line, with one blank between two texts.",
    bod::Group::at(bod::Menu::Edit, 3, 7)
);
edit_command!(
    "edit.join-line-above",
    "Join the line with the one above",
    "Put the line at the end of the line before it, with one blank between the two texts."
);
edit_command!(
    "edit.insert-line-below",
    "Insert a line below",
    "Start a new line below the line of the cursor, with its indent."
);
edit_command!(
    "edit.insert-line-above",
    "Insert a line above",
    "Start a new line above the line of the cursor, with its indent."
);
edit_command!(
    "edit.toggle-comment",
    "Comment or uncomment the lines",
    "Make the lines of the cursor or the selection a comment, or take the comment signs away.",
    bod::Group::at(bod::Menu::Edit, 3, 9).short("Comment or uncomment")
);
edit_command!(
    "edit.swap-letters",
    "Exchange the letters",
    "Exchange the letter before the cursor with the one after it."
);
edit_command!(
    "edit.swap-words",
    "Exchange the words",
    "Exchange the word before the cursor with the word after it."
);
edit_command!(
    "edit.swap-lines",
    "Exchange the lines",
    "Exchange the line of the cursor with the line above it."
);
edit_command!(
    "edit.upper",
    "Upper case",
    "Turn the selection, or the rest of the word, into capital letters."
);
edit_command!(
    "edit.lower",
    "Lower case",
    "Turn the selection, or the rest of the word, into small letters."
);
edit_command!(
    "edit.capital",
    "Capital case",
    "Give each word of the selection, or the rest of the word, a capital first letter."
);
edit_command!(
    "edit.kill-to-letter",
    "Delete up to a letter",
    "Delete from the cursor up to and with the next letter that you type. The text goes to the older pieces."
);
edit_command!(
    "edit.undo",
    "Undo",
    "Take back your last step in the file. What others changed since stays.",
    bod::Group::at(bod::Menu::Edit, 1, 1).typed_first()
);
edit_command!(
    "edit.redo",
    "Redo",
    "Bring back the step that the last undo took back. A new edit ends it.",
    bod::Group::at(bod::Menu::Edit, 1, 2).typed_first()
);
edit_command!(
    "edit.cut",
    "Cut",
    "Put the selected text on the clipboard and delete it. With nothing selected it does nothing.",
    bod::Group::at(bod::Menu::Edit, 2, 1)
);
edit_command!(
    "edit.paste",
    "Paste",
    "Put the text of the clipboard in the place of the selection, or at the cursor, as one step.",
    bod::Group::at(bod::Menu::Edit, 2, 3)
);
edit_command!(
    "edit.paste-indented",
    "Paste with the indent of this place",
    "Paste as `edit.paste` does, and move the lines to the indent of the line at the cursor. The lines keep their steps to each other."
);
edit_command!(
    "edit.paste-older",
    "Paste an older piece",
    "Open the list of what you copied, cut and deleted, over the text. The selected piece shows at the cursors, and Enter puts it in. In the open list it goes to the next older piece.",
    bod::Group::at(bod::Menu::Edit, 2, 4).short("Paste an older piece\u{2026}")
);
edit_command!(
    "edit.yank-older",
    "Paste an older piece in place of the last one",
    "Directly after a paste, put the next older piece in its place. The next pastes put in that piece until you copy or kill. After anything else, open the list of the pieces."
);
edit_command!(
    "edit.copy-append",
    "Copy to the end of the newest piece",
    "Put the selected text at the end of what you copied last. The clipboard and the list of the pieces have the two as one text."
);
