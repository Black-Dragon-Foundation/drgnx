//! The app's key dispatch (docs/guide/keys.md): the shell's key events reach the documents first, then the keymap, then Enter.
//!
//! One key goes this way ([`App::key`]):
//! 1. Esc closes the palette when it is open.
//! 2. The documents take it ([`mynd::Documents::key`]): Tab walks the focus, a list's keys move its selection, a field's
//!    Backspace and Up and Down of a field in a group of a list, Enter on a field in such a group.
//! 3. The keymap ([`lykill::Keymap`], the profile `vscode`) says a command: it runs ([`App::run_id`]).
//! 4. Enter runs what has the focus (a row with a `press`, a button).
//! 5. `1` to `9` open the start page's recent projects while the page shows and no field has the focus.
//! 6. A character with no control key is text for the field that has the focus.
//!
//! The step only queues a key ([`App::queue_key`]), as it does no I/O; the run loop does the work ([`App::run_keys`]) with the
//! blocking token, as it does the start page's opens. An input method's preedit and commit wait in the same queue, so
//! they keep their order with the keys; the turn reads their text from the shell ([`App::read_composed`]) and they go to
//! the field that has the focus, as a typed character does. What an input method sends for a field that no longer has
//! the focus is dropped, so a composition never ends in another field.

use lykill::{KeyCode, KeyContext, KeyEvent, Keymap, Named, Profile, Resolution};
use mynd::{BlockId, Handled, TextEv};
use serde_json::Value;
use skel::ime::Cause;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::palette::Mode;
use crate::turn::Desktop;

/// The keymap the app starts with: the rows of the profile `vscode`.
pub fn default_keymap() -> Keymap {
    Profile::builtin("vscode").map_or_else(Keymap::new, |p| Keymap::from_profile(&p))
}

/// One thing the user typed, waiting for the turn.
pub(crate) enum Input {
    Key(KeyEvent),
    /// An input method's text, still named by the shell's id.
    Composed {
        id: u32,
        commit: bool,
        /// A preedit's caret, as the input method says it (byte offsets in the text).
        cursor: (i32, i32),
        /// The number of the field that the shell posted it under ([`Desktop::text_input`]).
        enable: u32,
    },
    /// The same, read.
    Text {
        text: TextEv,
        enable: u32,
    },
    /// An input method deletes BEFORE bytes of UTF-8 before the cursor (a field has nothing after it).
    Delete {
        before: u32,
        enable: u32,
    },
}

/// The field of a window that an input method composes in, and what the desktop was told about it.
pub(crate) struct Composing {
    field: BlockId,
    /// The number the shell gave the field when it was turned on: what it posts for the field carries it.
    enable: u32,
    text: String,
    /// Who changed the text since the desktop was last told; none when neither a key nor the input method did.
    cause: Option<Cause>,
    caret: Option<[i32; 4]>,
}

impl App {
    /// The chord that runs command ID, as the user reads it ([`lykill::shown_chord`]); empty when it has none.
    pub(crate) fn chord_of(&self, id: &str) -> String {
        self.keymap
            .bindings_of(id)
            .first()
            .map(|b| lykill::shown_chord(&b.chord))
            .unwrap_or_default()
    }

    /// The keys resolve through the rows of the shipped profile NAME from now on: for a test.
    #[doc(hidden)]
    pub fn use_profile(&mut self, name: &str) -> villa::Result<()> {
        let profile = Profile::builtin(name)
            .ok_or_else(|| villa::Error::not_found(format!("There is no key profile {name}.")))?;
        self.keymap = Keymap::from_profile(&profile);
        Ok(())
    }

    /// A key of window OS waits for the run loop ([`App::run_keys`]).
    pub fn queue_key(&mut self, os: u64, ev: KeyEvent) {
        self.keys_in.push((os, Input::Key(ev)));
    }

    /// The texts of the input method that wait are read from DESK. A text the shell no longer has is empty.
    pub(crate) fn read_composed(&mut self, desk: &mut dyn Desktop) {
        for (_, input) in &mut self.keys_in {
            if let Input::Composed {
                id,
                commit,
                enable,
                cursor,
            } = *input
            {
                let text = desk.text(id).unwrap_or_default();
                let text = if commit {
                    TextEv::Commit(text)
                } else {
                    TextEv::Preedit { text, cursor }
                };
                *input = Input::Text { text, enable };
            }
        }
    }

    /// An input method may compose in a window exactly while a text field of it has the focus. DESK is told: the end of
    /// the old field's composition when the focus leaves it; for a new field its text and caret, then that it may
    /// compose; after that each change of the text and the caret, and only a change. The caret is where the last frame
    /// drew it.
    pub(crate) fn sync_text_input(&mut self, desk: &mut dyn Desktop) {
        let windows: Vec<u64> = self.windows.keys().copied().collect();
        for os in windows {
            let field = self.docs.documents().focused_field(&self.engine, os);
            let held = self.text_inputs.get(&os).map(|c| c.field);
            if held != field.as_ref().map(|f| f.0) && self.end_composition(os) {
                desk.text_input(os, false);
            }
            let Some((field, text)) = field else {
                continue;
            };
            // the surface's pixels are the device's over the compositor's scale
            let scale = self.displays.scale(os).map_or(1.0, |s| s.output);
            let px = |v: i32| (v as f32 / scale).round() as i32;
            let caret = self
                .docs
                .documents()
                .field_caret(os, field)
                .map(|r| [px(r.x), px(r.y), px(r.w).max(1), px(r.h)]);
            let new = !self.text_inputs.contains_key(&os);
            let told = self.text_inputs.entry(os).or_insert_with(|| Composing {
                field,
                enable: 0,
                text: String::new(),
                cause: None,
                caret: None,
            });
            let cause = told.cause.take().unwrap_or_default();
            if new || told.text != text {
                desk.text_surrounding(os, &text, cause);
                told.text = text;
            }
            if let Some(caret) = caret
                && told.caret != Some(caret)
            {
                desk.text_cursor(os, caret);
                told.caret = Some(caret);
            }
            if new {
                told.enable = desk.text_input(os, true);
            }
        }
    }

    /// Window OS's input method has no field any more: the field's preedit goes. Whether it had one.
    pub(crate) fn end_composition(&mut self, os: u64) -> bool {
        let Some(old) = self.text_inputs.remove(&os) else {
            return false;
        };
        self.docs.documents().drop_preedit(old.field);
        true
    }

    /// CAUSE may have changed the text of window OS's field. The input method is the cause only when nothing else was.
    fn changed_by(&mut self, os: u64, cause: Cause) {
        if let Some(c) = self.text_inputs.get_mut(&os)
            && c.cause != Some(Cause::Other)
        {
            c.cause = Some(cause);
        }
    }

    /// Whether what window OS's input method posted under field number ENABLE is for the field that has the focus.
    fn composes_in_focus(&mut self, os: u64, enable: u32) -> bool {
        let focused = self.docs.docs().focused(os);
        self.text_inputs
            .get(&os)
            .is_some_and(|c| Some(c.field) == focused && c.enable == enable)
    }

    /// The input method of window OS deletes BEFORE bytes before the cursor. It may name bytes after the cursor too; a
    /// field's cursor is at its end, so there are none. A character that the bytes cut stays.
    fn delete_around(&mut self, b: &saman::Blocking, os: u64, before: u32) -> Changed {
        let Some((_, text)) = self.docs.documents().focused_field(&self.engine, os) else {
            return Changed::Nothing;
        };
        let bytes = before as usize;
        let before = text
            .char_indices()
            .rev()
            .take_while(|(i, _)| text.len() - i <= bytes)
            .count();
        self.field_input(b, os, TextEv::DeleteSurrounding { before, after: 0 })
    }

    /// How many fields hold an input method's composition (a test reads it).
    pub fn held_preedits(&mut self) -> usize {
        self.docs.documents().preedits()
    }

    /// The keys and the texts that came since the last call are done, in order.
    pub fn run_keys(&mut self, b: &saman::Blocking) -> villa::Result<Changed> {
        let mut out = Changed::Nothing;
        for (os, input) in std::mem::take(&mut self.keys_in) {
            match &input {
                Input::Key(_) => self.changed_by(os, Cause::Other),
                Input::Text {
                    text: TextEv::Commit(_),
                    enable,
                }
                | Input::Delete { enable, .. }
                    if self.composes_in_focus(os, *enable) =>
                {
                    self.changed_by(os, Cause::InputMethod);
                }
                _ => {}
            }
            let did = match input {
                Input::Key(ev) => self.key(b, os, ev),
                Input::Text { enable, .. } | Input::Delete { enable, .. }
                    if !self.composes_in_focus(os, enable) =>
                {
                    Changed::Nothing
                }
                Input::Text { text, .. } => self.field_input(b, os, text),
                Input::Delete { before, .. } => self.delete_around(b, os, before),
                // the turn reads them before this ([`App::read_composed`])
                Input::Composed { .. } => Changed::Nothing,
            };
            if did.redraws() {
                out = did;
            }
        }
        Ok(out)
    }

    /// One key press in window OS.
    pub fn key(&mut self, b: &saman::Blocking, os: u64, ev: KeyEvent) -> Changed {
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        // 1. Esc ends a pick, else closes the palette
        if plain && ev.key == KeyCode::Named(Named::Escape) {
            if self.end_pick() {
                return self.all_dirty();
            }
            if self.palette_mode(os).is_some() {
                return self.palette_close(os);
            }
            if self.explorer_end_filter(os) {
                return self.all_dirty();
            }
        }
        // Enter acts only on what was on the screen: not on a given focus that no shown frame has where it is now
        if plain && ev.key == KeyCode::Named(Named::Enter) && self.docs.docs().focus_unseen(os) {
            return Changed::Nothing;
        }
        // a key that would change the text of a view only says why it does not
        if (typed(&ev).is_some()
            || plain
                && matches!(
                    ev.key,
                    KeyCode::Named(Named::Backspace | Named::Delete | Named::Enter)
                ))
            && let Some(changed) = self.refuse_edit(os)
        {
            return changed;
        }
        // quick open: Enter on a text with no answer yet waits for it, and any other key ends that wait
        self.quick.enter = false;
        if plain && ev.key == KeyCode::Named(Named::Enter) && self.quick_waits(os) {
            return Changed::Nothing;
        }
        // Tab from a window whose focus is nowhere starts at the active group's text
        if ev.key == KeyCode::Named(Named::Tab)
            && plain
            && self.palette.at.is_none()
            && self.docs.docs().focused(os).is_none()
            && let Some(tab) = self.current_tab(os)
            && self.view_cell(tab).is_some_and(|v| v.get().is_some())
        {
            self.keys_to(os, Some(tab));
            return self.all_dirty();
        }
        // 2. the documents: Tab, a list's keys, a field's keys, Enter on a field of a list's group
        let typed_before = self.explorer_query();
        let palette_before = self.palette_query();
        let handled = self.docs.documents().key(b, &mut self.engine, os, ev);
        if handled == Handled::Yes {
            self.explorer_filtered(os, &typed_before);
            self.palette_typed(&palette_before);
            // what a row's command wrote (the palette's choice, a file's intent) is done now, as the run loop does after
            // a step
            let out = self.all_dirty();
            self.explorer_take_raised();
            self.do_intents(os);
            return match self.run_palette(b) {
                Changed::Nothing => out,
                c => c,
            };
        }
        // 3. the keymap
        // the keys of a file's view work when no field takes the keys
        let view = !self.docs.docs().text_focused(os) && self.palette.at.is_none();
        let cx = KeyContext::new().with_flag("fileView", view);
        if let Resolution::Command(id) = self.keymap.resolve(&[ev], &cx) {
            return self.run_id(b, os, &id, Value::Null);
        }
        // 4. Enter runs what has the focus
        if plain
            && ev.key == KeyCode::Named(Named::Enter)
            && let Some((cmd, arg)) = self.docs.docs().focus_press(os)
        {
            return self.press(os, &cmd.to_string(), arg);
        }
        let text_focus = self.docs.docs().text_focused(os);
        // 5. `1` to `9` open the start page's recent projects: no field has the focus, and the palette is not open
        if let Some(i) = digit_row(&ev)
            && !text_focus
            && self.palette.at.is_none()
            && self.shows_start(os)
        {
            // only a row that a shown frame has at this place
            let seen = self.windows.get(&os).and_then(|w| w.recent_seen.get(i));
            let seen = seen == self.welcome.roots().get(i);
            if seen && let Some((row, _)) = self.start_rows().into_iter().nth(i) {
                self.welcome_press(os, "welcome.open-recent", Some(row.erase()));
            }
            return Changed::Nothing;
        }
        // 6. a character is the text of the field that has the focus
        match typed(&ev) {
            Some(t) => self.field_input(b, os, TextEv::Commit(t)),
            None => Changed::Nothing,
        }
    }

    /// TEXT (a typed character, or an input method's preedit or commit) for the field that has the focus in window OS.
    /// A preedit shows nowhere in the field's value.
    pub(crate) fn field_input(&mut self, b: &saman::Blocking, os: u64, text: TextEv) -> Changed {
        if !self.docs.docs().text_focused(os) {
            return Changed::Nothing;
        }
        // quick open's wait for an answer ends when the text changes
        if matches!(text, TextEv::Commit(_)) {
            self.quick.enter = false;
        }
        let (typed_before, palette_before) = (self.explorer_query(), self.palette_query());
        self.docs
            .documents()
            .text_input(b, &mut self.engine, os, text);
        self.explorer_filtered(os, &typed_before);
        self.palette_typed(&palette_before);
        self.all_dirty()
    }

    /// The one door of a user's command (the palette's choice, a chord, a click), run in window OS with ARGS. A command
    /// that fails is one notice for the user and never an error of the run loop.
    pub fn run_id(&mut self, b: &saman::Blocking, os: u64, id: &str, args: Value) -> Changed {
        // a new command ends the pick that waited for a file
        self.end_pick();
        match self.run_command(b, os, id, args) {
            Ok(changed) => changed,
            Err(e) => self.command_failed(id, &e),
        }
    }

    /// The notice of a command that did not run: ERR's message under the command's title, one per command.
    pub(crate) fn command_failed(&mut self, id: &str, err: &villa::Error) -> Changed {
        self.say_failed(id, err, format!("command:{id}"))
    }

    /// [`App::command_failed`] for a reason that is window OS's alone: its notice is not another window's.
    pub(crate) fn command_failed_in(&mut self, os: u64, id: &str, err: &villa::Error) -> Changed {
        self.say_failed(id, err, format!("command:{id}:{os}"))
    }

    fn say_failed(&mut self, id: &str, err: &villa::Error, key: String) -> Changed {
        let title = self
            .registry
            .get(id)
            .map_or_else(|| id.to_owned(), |c| c.title.clone());
        let level = match err.kind() {
            villa::Kind::Refused | villa::Kind::Invalid | villa::Kind::NotFound => Level::Warning,
            _ => Level::Error,
        };
        self.notices.post(Notice {
            source: "command".into(),
            level,
            title: format!("{title} did not run"),
            text: err.to_string(),
            key: Some(DedupTag(key)),
            ..Notice::default()
        });
        self.all_dirty()
    }

    /// The commands of one family have their own handler in the app; this is the one place that knows which. A command
    /// with no handler here is an error: the palette lists none ([`bod::Exposure::Palette`] is only for these).
    fn run_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        args: Value,
    ) -> villa::Result<Changed> {
        match id {
            "palette.open" => Ok(self.palette_open(os, Mode::Commands)),
            "palette.quick-open" => Ok(self.palette_open(os, Mode::Files)),
            "file.open-folder" | "file.new" | "window.close" | "window.minimise"
            | "window.maximise" => Ok(self.press(os, id, None)),
            "open.cancel" => Ok(self.cancel_open(os)),
            "project.open" | "project.open-recent" | "project.forget-recent" => {
                self.open_command(os, id, args)
            }
            // a file opens in a tab: the project, the open folders and the filter stay as they are
            "file.open" => {
                let path = args["path"]
                    .as_str()
                    .ok_or_else(|| villa::Error::invalid("Choose a file to open."))?;
                let path = runstav::path_text::decode(path);
                self.open_for_user(os, std::path::Path::new(&path), smidja::How::Pin)
            }
            "chrome.reset" => self.chrome_command(b, id, args),
            "ui.show-markup" | "ui.why" => self.ui_command(b, os, id, args),
            i if i.starts_with("view.") => self.view_command(os, i, &args),
            i if i.starts_with("cursor.") || i.starts_with("select.") || i == "edit.copy" => {
                self.cursor_command(os, i)
            }
            i if i.starts_with("zoom.") => self.command(b, os, i),
            i if i.starts_with("index.") => self.index_command(i),
            "explorer.focus" => self.explorer_focus(os),
            "explorer.filter" | "explorer.toggle-changed" | "explorer.collapse-all" => {
                if self.explorer.is_none() {
                    return Err(villa::Error::invalid(
                        "No project is open: there is no Explorer.",
                    ));
                }
                Ok(self.explorer_press(os, id, None))
            }
            _ => Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
    }
}

/// The row `1` to `9` names (0 first), or none for any other key.
pub(crate) fn digit_row(ev: &KeyEvent) -> Option<usize> {
    match ev.key {
        KeyCode::Char(c @ '1'..='9') if !ev.ctrl && !ev.alt && !ev.sup => {
            Some(c as usize - '1' as usize)
        }
        _ => None,
    }
}

/// The text a key types: a character with no control key.
pub(crate) fn typed(ev: &KeyEvent) -> Option<String> {
    match ev.key {
        KeyCode::Char(c) if !ev.ctrl && !ev.alt && !ev.sup => Some(c.to_string()),
        _ => None,
    }
}
