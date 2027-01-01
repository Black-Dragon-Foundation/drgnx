//! The app's key dispatch (docs/develop/ui.md, "Key dispatch"): a file's view that has the focus takes a key first; else the documents do,
//! then the keymap, then Enter.
//!
//! One key goes this way ([`App::key`]):
//! 0. An open menu takes every key (`App::menu_key`).
//! 1. A key after the first keys of a chord ends the chord, or goes on with it; a key that no chord has there, and Esc,
//!    drop them.
//! 2. Esc closes the card of the search field when it is open. The card's other keys move its mark, or run the marked row
//!    (`App::card_key`); the rest is for its field.
//! 3. A Clipboard view that has the keys takes its own ones (`App::clip_key`): Enter, the ways between its search, its
//!    list and its buttons, and the commands of the keymap.
//! 4. A file's view that has the focus takes every key: the keymap says a command, else a character is typed. Only in a file
//!    that takes no edit Tab goes on to the next step.
//! 5. Left and Right choose in a choice that has the focus.
//! 6. The documents take it ([`mynd::Documents::key`]): Tab walks the focus, a list's keys move its selection, a field's
//!    Backspace and Up and Down of a field in a group of a list, Enter on a field in such a group.
//! 7. The keymap ([`lykill::Keymap`], the profile `vscode`) says a command: it runs ([`App::run_id`]).
//! 8. Enter runs what has the focus (a row with a `press`, a button).
//! 9. `1` to `9` open the start page's recent projects while the page shows and no field has the focus.
//! 10. A character with no control key is text for the field that has the focus.
//!
//! The step only queues a key ([`App::queue_key`]), as it does no I/O; the run loop does the work ([`App::run_keys`]) with the
//! blocking token, as it does the start page's opens. An input method's preedit and commit wait in the same queue, so
//! they keep their order with the keys; the turn reads their text from the shell ([`App::read_composed`]) and they go to
//! the field that has the focus, as a typed character does. What an input method sends for a field that no longer has
//! the focus is dropped, so a composition never ends in another field.

use lykill::{KeyCode, KeyContext, KeyEvent, Keymap, Named, Profile, Resolution, Session};
use mynd::{BlockId, Handled, TextEv};
use serde_json::Value;
use skel::ime::Cause;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::palette::Mode;
use crate::turn::Desktop;

/// The setting that names the key profile.
pub(crate) const KEY_PROFILE: &str = "keys.profile";

/// The profile the app starts with, until the setting is read.
pub(crate) const DEFAULT_PROFILE: &str = "vscode";

/// The keymap the app starts with: the rows of [`DEFAULT_PROFILE`].
pub fn default_keymap() -> Keymap {
    Profile::builtin(DEFAULT_PROFILE).map_or_else(Keymap::new, |p| Keymap::from_profile(&p))
}

/// One thing the user typed, waiting for the turn.
pub(crate) enum Input {
    /// A key, and what a question of an agent needs to know of its press.
    Key(KeyEvent, crate::agents::Press),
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
    Text { text: TextEv, enable: u32 },
    /// An input method deletes BEFORE bytes of UTF-8 before the cursor (a field has nothing after it).
    Delete { before: u32, enable: u32 },
    /// What the pointer asks of the menus.
    Menu(crate::menus::Ask),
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

    /// The keys resolve through the rows of the shipped profile NAME from now on; whether that is another one than before.
    /// The one writer of the keymap: the setting `keys.profile` ([`App::take_key_setting`]) and a test call it. A chord
    /// that is half typed ends.
    #[doc(hidden)]
    pub fn use_profile(&mut self, name: &str) -> villa::Result<bool> {
        let found = lykill::builtin_names()
            .find(|n| *n == name)
            .and_then(|n| Some((n, Profile::builtin(n)?)));
        let Some((name, profile)) = found else {
            let names: Vec<&str> = lykill::builtin_names().collect();
            return Err(villa::Error::not_found(format!(
                "There is no key profile `{name}`. The profiles are: {}.",
                names.join(", ")
            )));
        };
        if name == self.key_profile {
            return Ok(false);
        }
        self.keymap = Keymap::from_profile(&profile);
        self.key_profile = name;
        self.chord.1 = Session::new(self.fixed.chord_wait);
        Ok(true)
    }

    /// Take the setting `keys.profile`; whether the keys are other ones now. A name that is no profile keeps the keys that
    /// work, and a notice says which names there are.
    pub(crate) fn take_key_setting(&mut self) -> villa::Result<bool> {
        let name: String = self.settings.skipan().get(KEY_PROFILE)?;
        match self.use_profile(&name) {
            Ok(changed) => Ok(changed),
            Err(e) => {
                self.notices.post(Notice {
                    source: "editor".into(),
                    level: Level::Warning,
                    title: "The keys did not change".into(),
                    text: e.to_string(),
                    key: Some(DedupTag("keys-profile".into())),
                    ..Notice::default()
                });
                Ok(false)
            }
        }
    }

    /// Every place that shows a key shows the ones of the profile now on. The pages that are made again at each turn need
    /// nothing here.
    pub(crate) fn keys_changed(&mut self) {
        self.close_menu(crate::menus::Why::Replaced);
        if self.palette.at.is_some() {
            self.card_fill();
        }
        self.sync_chrome();
    }

    /// `C-g` of the Emacs keys cancels, as Esc does: it closes a menu and the card and ends a chord. A row of the keys
    /// that has `C-g` for itself where it is typed (one cursor, back in the Clipboard) wins.
    fn cancel_key(&mut self, os: u64, ev: KeyEvent) -> KeyEvent {
        let emacs = self
            .keymap
            .bindings_of("cursor.single")
            .iter()
            .any(|b| b.chord == [ev]);
        if !(emacs && ev.ctrl) {
            return ev;
        }
        let cx = self.key_context(os);
        let at = Session::new(self.fixed.chord_wait).feed(&self.keymap, ev, &cx);
        let busy = !self.chord.1.pending().is_empty() || self.menu_over(os);
        if !busy && matches!(at, Resolution::Command(_)) {
            return ev;
        }
        KeyEvent::plain(KeyCode::Named(Named::Escape))
    }

    /// A key of window OS waits for the run loop ([`App::run_keys`]).
    pub fn queue_key(&mut self, os: u64, ev: KeyEvent) {
        self.queue_key_of(os, ev, false);
    }

    /// [`App::queue_key`] of a key that is HELD down, or not: the desktop sends a held one again and again.
    pub fn queue_key_of(&mut self, os: u64, ev: KeyEvent, held: bool) {
        let press = crate::agents::Press {
            seen: self.agents_seen(os),
            held,
            review: self.review_seen(os),
            list: self.completion_seen(os),
            text: self.offer_seen(os),
        };
        self.keys_in.push((os, Input::Key(ev, press)));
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
            let field = self.typed_in(os);
            let held = self.text_inputs.get(&os).map(|c| c.field);
            if held != field.as_ref().map(|f| f.0) && self.end_composition(os) {
                desk.text_input(os, false);
            }
            let Some((field, text)) = field else {
                continue;
            };
            // the surface's pixels are the device's over the compositor's scale
            let scale = self.displays.scale(os).unwrap_or_default();
            let docs = self.docs.documents();
            let caret = match docs.field_caret(os, field) {
                Some(r) => Some([r.x, r.y, r.w, r.h].map(|v| v as f32)),
                None => docs
                    .caret(field)
                    .map(|r| [r.x, r.y, r.w, r.h].map(|v| v.0 * scale.effective())),
            }
            .map(|r| r.map(|v| (v / scale.output).round() as i32))
            .map(|[x, y, w, h]| [x, y, w.max(1), h]);
            let new = !self.text_inputs.contains_key(&os);
            let told = self.text_inputs.entry(os).or_insert_with(|| Composing {
                field,
                enable: 0,
                text: String::new(),
                cause: None,
                caret: None,
            });
            let cause = told.cause.take().unwrap_or_default();
            if new {
                let secret = self.docs.docs().field_secret(field);
                desk.text_secret(os, secret);
            }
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
                // a composition that the text had before its place was built again is over
                let docs = self.docs.documents();
                if let Some(view) = docs.focused_view(os) {
                    docs.drop_composing(view);
                }
                told.enable = desk.text_input(os, true);
            }
        }
    }

    /// Where an input method types in window OS, and the text before the cursor there: the field that has the focus, or the
    /// view of a file that takes edits (the part of its line, at most 4,000 bytes).
    fn typed_in(&mut self, os: u64) -> Option<(BlockId, String)> {
        let docs = self.docs.docs();
        if let Some((field, text)) = docs.focused_field(&self.engine, os) {
            // a password is told to nothing, the input method too
            let text = if docs.field_secret(field) {
                String::new()
            } else {
                text
            };
            return Some((field, text));
        }
        let view = docs.focused_view(os)?;
        docs.editable(view).ok()?;
        Some((docs.focused(os)?, docs.text_before(view, 4000)?))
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

    /// Whether what window OS's input method posted under field number ENABLE is for the field that gets what is typed.
    fn composes_in_focus(&mut self, os: u64, enable: u32) -> bool {
        let typed = self.docs.docs().text_target(os);
        self.text_inputs
            .get(&os)
            .is_some_and(|c| Some(c.field) == typed && c.enable == enable)
    }

    /// The input method of window OS deletes BEFORE bytes before the cursor. It may name bytes after the cursor too; it is
    /// told of none after it, so there are none. A character that the bytes cut stays.
    fn delete_around(&mut self, b: &saman::Blocking, os: u64, before: u32) -> Changed {
        let Some((_, text)) = self.typed_in(os) else {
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

    /// The keys and the texts that came since the last call are done, in order. A paste stops them until the turn has asked
    /// the desktop for the clipboard ([`App::turn`]), which never waits: the ones after it go on in the same turn.
    pub fn run_keys(&mut self, b: &saman::Blocking) -> villa::Result<Changed> {
        let mut out = Changed::Nothing;
        // a paste that a held key asked for comes first
        if self.paste.is_some() || self.field_paste.is_some() {
            return Ok(out);
        }
        self.run_early(b);
        let mut waiting = std::mem::take(&mut self.keys_in).into_iter();
        while let Some((os, input)) = waiting.next() {
            match &input {
                Input::Key(..) => self.changed_by(os, Cause::Other),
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
                Input::Key(ev, press) => {
                    self.agents_pressed(Some(press));
                    let did = self.key(b, os, ev);
                    self.agents_pressed(None);
                    did
                }
                Input::Text { enable, .. } | Input::Delete { enable, .. }
                    if !self.composes_in_focus(os, enable) =>
                {
                    Changed::Nothing
                }
                Input::Text { text, .. } => self.field_input(b, os, text),
                Input::Delete { before, .. } => self.delete_around(b, os, before),
                Input::Menu(ask) => self.run_menu(b, os, ask),
                // the turn reads them before this ([`App::read_composed`])
                Input::Composed { .. } => Changed::Nothing,
            };
            // what the key pressed in the Clipboard or the History is done before the next key
            for did in [did, self.run_clipboard(b), self.run_pasts(b)] {
                if did.redraws() {
                    out = did;
                }
            }
            if self.paste.is_some() || self.field_paste.is_some() {
                let mut rest: Vec<_> = waiting.collect();
                rest.append(&mut self.keys_in);
                self.keys_in = rest;
                break;
            }
        }
        Ok(out)
    }

    /// What the keymap's conditions read in window OS: `fileView`, no field and no list of a page takes the keys;
    /// `fileText`, a text has them; `fileOnly`, the text of a file and no field; `selection`, some of that text is selected; `clipboard`, a Clipboard view has them;
    /// `clipboardEdit`, in place of that, the text of a piece that is edited has them; `forget`, the page that deletes a
    /// text has them; `history`, a History view has them, also in its older text; `agents`, the Agents panel or a conversation
    /// in a tab has them (the field of a message is a text too), and `agentAsk`, the question in the panel; `review`, the
    /// review of an agent's changes has them, `reviewChange`, its text does, and `undoCard`, the card of an undo has them.
    pub(crate) fn key_context(&mut self, os: u64) -> KeyContext {
        let asks = self.extensions_asks(os);
        let docs = self.docs.docs();
        let free = self.palette.at.is_none() && !self.covered(os);
        let view = docs.keys_view(os);
        let text = view.is_some();
        let sels = view.and_then(|v| docs.cursors_of(v, docs.user_writer()).ok());
        let selection = sels.is_some_and(|s| s.iter().any(|s| s.anchor != s.head));
        let edit = self.edits_piece(os);
        let clipboard = !edit && self.clip_at(os).is_some();
        let forget = self.forget_at(os).is_some();
        let history = self.past_at(os).is_some();
        let terminal = self.terms.focused_in(os);
        let agents = self.agents_have_keys(os) || self.talk_at(os).is_some();
        let writes = view.is_some_and(|v| self.is_field(v));
        let keys = self.review_keys(os);
        let console = docs
            .focus_press(os)
            .is_some_and(|(cmd, _)| cmd.0.starts_with("debug.console"));
        let rules = self.rules_at(os).is_some();
        let page = clipboard || forget || history || rules || keys != crate::review::Keys::No;
        KeyContext::new()
            .with_flag(
                "fileView",
                free && !docs.text_focused(os) && (text || !page) && (!agents || writes),
            )
            .with_flag("fileText", free && text)
            // the keys that move by lines, folds and paragraphs are a file's alone: not a field's, not a page's
            .with_flag("fileOnly", free && text && !writes && !page && !agents)
            // the keys of a find card: its field has them, or the text under it
            .with_flag("find", free && self.find_field_has_keys(os))
            .with_flag("findReplace", free && self.find_with_has_keys(os))
            .with_flag("selection", free && selection)
            .with_flag("clipboard", free && clipboard)
            .with_flag("terminal", free && terminal)
            .with_flag("debugView", free && self.debug_has_keys(os))
            .with_flag("debugConsole", free && console)
            // F10 opens the File menu, and steps over while a program is debugged
            .with_flag("debugging", free && self.debugging(os))
            .with_flag("clipboardEdit", free && edit)
            .with_flag("forget", free && forget)
            .with_flag("extensionsQuestion", free && asks)
            .with_flag("history", free && history)
            .with_flag("review", free && keys.in_review())
            .with_flag("reviewChange", free && keys == crate::review::Keys::Change)
            .with_flag("undoCard", free && keys == crate::review::Keys::Card)
            .with_flag("agents", agents)
            .with_flag(
                "agentAsk",
                agents && self.agents_ask_has_keys(os) && !self.agents_choosing(os),
            )
            .with_flag(
                "agentAgain",
                agents && self.agents_ask_has_keys(os) && self.agents_choosing(os),
            )
    }

    /// EV in window OS ends a chord, whose command runs, or is one of its first keys, which wait for the next one; none
    /// when it is part of no chord.
    pub(crate) fn run_chord(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let cx = self.key_context(os);
        // the second key of a chord in a field names a command that a file has too (`C-x h`)
        let cx = if !self.chord.1.pending().is_empty() && self.keys_field(os).is_some() {
            crate::field_edit::field_keys_context(cx)
        } else {
            cx
        };
        match self.chord.1.feed(&self.keymap, ev, &cx) {
            Resolution::Command(id) => Some(self.run_id(b, os, &id, Value::Null)),
            Resolution::Prefix => {
                self.chord.0 = os;
                Some(Changed::Nothing)
            }
            Resolution::None => None,
        }
    }

    /// Whether the first keys of a chord wait in window OS. The ones of another window, and the ones that waited too long,
    /// are dropped.
    fn chord_waits(&mut self, os: u64) -> bool {
        let wait = self.fixed.chord_wait;
        let (at, session) = &mut self.chord;
        session.expire();
        if *at != os {
            *session = Session::new(wait);
        }
        !session.pending().is_empty()
    }

    /// EV is the one key of `edit.copy`, as it is over the text of a file.
    pub(crate) fn copies(&self, ev: KeyEvent) -> bool {
        let cx = KeyContext::new().with_flag("fileView", true);
        let at = Session::new(self.fixed.chord_wait).feed(&self.keymap, ev, &cx);
        matches!(at, Resolution::Command(id) if id == "edit.copy")
    }

    /// One key press in window OS.
    pub fn key(&mut self, b: &saman::Blocking, os: u64, ev: KeyEvent) -> Changed {
        let said = self.hush(os);
        let escape = !ev.ctrl && !ev.alt && !ev.sup && ev.key == KeyCode::Named(Named::Escape);
        let got = self.key_in(b, os, ev);
        match self.tile_escape(os, escape, got) {
            did if said && !did.redraws() => self.all_dirty(),
            did => did,
        }
    }

    fn key_in(&mut self, b: &saman::Blocking, os: u64, ev: KeyEvent) -> Changed {
        let ev = self.cancel_key(os, ev);
        // an open menu takes every key
        if let Some(did) = self.menu_key(b, os, ev) {
            return did;
        }
        // the letters on the tiles, and their resize mode
        if let Some(did) = self.tile_key(os, ev) {
            return did;
        }
        // the list of places, fixes or problems
        if let Some(did) = self.pick_key(b, os, ev) {
            return did;
        }
        // Esc: the list, then the AI text, then a snippet's places
        if ev.key == KeyCode::Named(Named::Escape)
            && !ev.ctrl
            && !ev.alt
            && !ev.sup
            && let Some(did) = self.offer_escape(os)
        {
            return did;
        }
        // a snippet's places come before the list; a signature goes at keys that leave its line
        if let Some(did) = self.snippet_key(os, ev) {
            return did;
        }
        // the list of completions takes the keys that move in it and take from it
        if let Some(did) = self.complete_key(b, os, ev) {
            return did;
        }
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let escape = plain && ev.key == KeyCode::Named(Named::Escape);
        // 1. the key after the first keys of a chord; Esc drops them
        if self.chord_waits(os) {
            if escape {
                self.chord.1 = Session::new(self.fixed.chord_wait);
                return Changed::Nothing;
            }
            return self.run_chord(b, os, ev).unwrap_or(Changed::Nothing);
        }
        // 2. Esc ends a pick, else closes the palette
        if escape {
            if self.end_pick() {
                return self.all_dirty();
            }
            if self.palette_mode(os).is_some() {
                return self.palette_close(os);
            }
            if self.projects.at == Some(os) {
                return self.close_projects(os);
            }
            if self.folders.at == Some(os) {
                self.folder_press("window.folder-cancel");
                return self.all_dirty();
            }
            if self.end_yank(os)
                || self.explorer_end_filter(os)
                || self.debug_end_filter(os)
                || self.leave_strip(os)
            {
                return self.all_dirty();
            }
        }
        // a terminal that has the keys takes them, but those of the editor's own commands
        if let Some(did) = self.scm_key(os, ev) {
            return did;
        }
        if let Some(did) = self.debug_key(os, ev) {
            return did;
        }
        if let Some(did) = self.term_key(os, ev) {
            return did;
        }
        // the edit keys in a one-line field
        if let Some(did) = self.field_edit_key(b, os, ev) {
            return did;
        }
        // the list of kept texts: the key of a copy takes the selected one
        if self.palette_mode(os) == Some(Mode::Kept) && self.copies(ev) {
            return self.copy_kept(os);
        }
        // the card of the search field: its mark, its groups and Enter
        if let Some(did) = self.card_key(b, os, ev) {
            return did;
        }
        // while the list of projects is open, the keys are its
        let listed = self.projects.at == Some(os);
        // 3. a Clipboard view that has the keys: its own keys and commands
        if !listed && let Some(did) = self.clip_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.forget_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.rules_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.settings_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.work_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.page_key(os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.past_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.review_key(b, os, ev) {
            return did;
        }
        if !listed && let Some(did) = self.extensions_key(os, ev) {
            return did;
        }
        // the Agents panel, when it has the keys: its list, its question and its menu
        if !listed && let Some(did) = self.agents_key(b, os, ev) {
            return did;
        }
        // Esc closes the drawer of the left panel, when nothing in it took the key
        if ev.key == KeyCode::Named(Named::Escape) && self.close_left_drawer(os) {
            return self.all_dirty();
        }
        // 4. the text of a file has the focus: a command, else a typed character. In a file that takes no edit Tab walks
        // the focus, as there is nothing to indent
        let tab = plain && ev.key == KeyCode::Named(Named::Tab);
        let docs = self.docs.docs();
        if self.palette.at.is_none()
            && !listed
            && let Some(view) = docs.keys_view(os)
            && !(tab && docs.editable(view).is_err())
        {
            self.quick.enter = false;
            if let Some(did) = self.run_chord(b, os, ev) {
                return did;
            }
            if let Some(t) = typed(&ev) {
                return self.field_input(b, os, TextEv::Commit(t));
            }
        }
        // Enter acts only on what was on the screen: not on a given focus that no shown frame has where it is now
        if plain && ev.key == KeyCode::Named(Named::Enter) && self.docs.docs().focus_unseen(os) {
            return Changed::Nothing;
        }
        // Enter in the card waits for the files: any other key ends that wait
        self.quick.enter = false;
        // Tab from a window whose focus is nowhere starts at the active group's text
        if ev.key == KeyCode::Named(Named::Tab)
            && plain
            && self.palette.at.is_none()
            && !listed
            && self.docs.docs().focused(os).is_none()
            && let Some(tab) = self.current_tab(os)
            && self.view_cell(tab).is_some_and(|v| v.get().is_some())
        {
            self.keys_to(os, Some(tab));
            return self.all_dirty();
        }
        // 5. Left and Right choose in a choice that has the focus
        if plain
            && let KeyCode::Named(k @ (Named::Left | Named::Right)) = ev.key
            && let Some((cmd, arg)) = self.docs.docs().choice_step(os, k == Named::Left)
        {
            return self.press(os, &cmd.to_string(), arg);
        }
        // 6. the documents: Tab, a list's keys, a field's keys, Enter on a field of a list's group
        let typed_before = self.explorer_query(os);
        let palette_before = self.palette_query();
        let handled = self.docs.documents().key(b, &mut self.engine, os, ev);
        if handled == Handled::Yes {
            self.explorer_filtered(os, &typed_before);
            self.palette_typed(&palette_before);
            // what a row's command wrote (a file's intent) is done now, as the run loop does after a step
            let out = self.all_dirty();
            self.explorer_take_raised();
            self.do_intents(os);
            return out;
        }
        // 7. the keymap
        if let Some(did) = self.run_chord(b, os, ev) {
            return did;
        }
        // 8. Enter runs what has the focus
        if plain
            && ev.key == KeyCode::Named(Named::Enter)
            && let Some((cmd, arg)) = self.docs.docs().focus_press(os)
        {
            return self.press(os, &cmd.to_string(), arg);
        }
        let text_focus = self.docs.docs().text_focused(os);
        // 9. `1` to `9` open the start page's recent projects: no field has the focus, and the palette is not open
        if let Some(i) = digit_row(&ev)
            && !text_focus
            && self.palette.at.is_none()
            && !listed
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
        // 10. a character is the text of the field that has the focus, or of the one that its list gives it to
        match typed(&ev) {
            Some(t) => self.field_input(b, os, TextEv::Commit(t)),
            None => Changed::Nothing,
        }
    }

    /// TEXT (a typed character, or an input method's preedit or commit) for the field or the file's view that has the focus
    /// in window OS, or for the field of the list that has it. A preedit shows nowhere in the field's value. What is typed while
    /// a strip has the keys goes to the text under it, and the keys with it: only Enter, Tab and Esc are the strip's.
    pub(crate) fn field_input(&mut self, b: &saman::Blocking, os: u64, text: TextEv) -> Changed {
        // a menu has the keys: what an input method still sends is for no text
        if self.menu_over(os) {
            return Changed::Nothing;
        }
        if matches!(text, TextEv::Commit(_)) && self.in_strip(os) {
            self.leave_strip(os);
        }
        if let TextEv::Commit(t) = &text
            && self.early_text(b, os, t)
        {
            return self.all_dirty();
        }
        if let Some(view) = self.docs.docs().keys_view(os) {
            self.hush(os);
            return self.view_input(b, os, view, text);
        }
        if self.docs.docs().text_target(os).is_none() {
            return Changed::Nothing;
        }
        // the letter that a cut in a one-line field waits for
        if let TextEv::Commit(t) = &text
            && let Some(field) = self.zap_field.take()
            && self.keys_field(os) == Some(field)
            && let Some(letter) = t.chars().next()
        {
            let cut = mynd::Tweak::CutTo(letter);
            return self.change_field(os, |docs, e| docs.field_tweak(e, field, cut));
        }
        // quick open's wait for an answer ends when the text changes
        if matches!(text, TextEv::Commit(_)) {
            self.quick.enter = false;
        }
        let (typed_before, palette_before) = (self.explorer_query(os), self.palette_query());
        self.docs
            .documents()
            .text_input(b, &mut self.engine, os, text);
        self.explorer_filtered(os, &typed_before);
        self.palette_typed(&palette_before);
        self.all_dirty()
    }

    /// The one door of a user's command (the palette's choice, a chord, a click), run in window OS with ARGS. A command
    /// that fails is one notice for the user and never an error of the run loop. It ends the run of typing ([`ends_step`])
    /// and a composition.
    pub fn run_id(&mut self, b: &saman::Blocking, os: u64, id: &str, args: Value) -> Changed {
        // a field takes the edit commands of its own text: they end no list and no pick
        if let Some(field) = self.field_for(os, id) {
            self.hush(os);
            return self.field_command(os, field, id);
        }
        // any other command ends the list of completions; a letter erased filters it
        if !id.starts_with("completion.") && id != "edit.delete-backward" && id != "menu.choose" {
            self.complete_close(os);
        }
        // a new command ends the pick that waited for a file, and the modes of the tiles
        self.end_pick();
        if !crate::tiles::is_tile(id) {
            self.end_tiles();
        }
        self.small_for(os, id);
        self.projects_for(os, id);
        let said = self.hush(os);
        let docs = self.docs.documents();
        if let Some(view) = docs.keys_view(os) {
            docs.drop_composing(view);
            if ends_step(id) {
                docs.end_step(view);
            }
        }
        match self.run_command(b, os, id, args) {
            Ok(changed) if said && !changed.redraws() => self.all_dirty(),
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
        self.zap = None;
        self.zap_field = None;
        match id {
            "palette.open" => Ok(self.palette_open(os, Mode::Commands)),
            "palette.quick-open" => Ok(self.palette_open(os, Mode::Files)),
            "palette.file-menu" => Ok(self.palette_file_menu(os)),
            "menu.open" => self.menu_by_keys(b, os),
            "project.list" => Ok(self.project_list(os)),
            i if i.starts_with("window.folder-") => {
                self.folder_press(i);
                Ok(self.all_dirty())
            }
            i if crate::tiles::is_tile(i) => self.tile_command(b, os, i),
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
            // the page of a Markdown file: its buttons' door, so that a key and the palette run them too
            "view.as-page" | "view.page-beside" | "view.copy-code" | "view.edit-here" => {
                Ok(self.press(os, id, None))
            }
            i if i.starts_with("view.") => self.view_command(os, i, &args),
            i if i.starts_with("find.") => self.find_command(b, os, i),
            i if i.starts_with("completion.") => self.completion_command(b, os, i),
            i if i.starts_with("code.") => self.code_command(b, os, i),
            i if i.starts_with("fold.") => {
                let shown = self.shown_view(os);
                let (_, view) = shown.ok_or_else(|| villa::Error::invalid("No file is open."))?;
                self.fold_at(b, i, view, None)
            }
            i if i.starts_with("cursor.")
                || i.starts_with("select.")
                || crate::held::is_copy(i) =>
            {
                self.cursor_command(os, i)
            }
            "file.save" => self.save_command(os),
            "file.open-unsaved" => self.open_unsaved(os),
            "file.open-changed" => self.open_changed(os),
            "file.show-kept" => self.show_kept(os),
            "notices.copy-path" => self.copy_notice_path(os, None),
            "places.forget" | "places.forget-now" => Ok(self.forget_places(id)),
            "tab.open-closed" => self.open_closed(os),
            "strip.focus" | "file.compare" | "file.keep-mine" | "file.keep-disk"
            | "file.close-changed" | "file.look-again" | "file.go-back" => {
                self.strip_command(os, id, None)
            }
            "pack.install" | "pack.later" | "pack.refuse" => self.pack_command(os, id, None),
            "keys.use-emacs" => self.change_setting(b, KEY_PROFILE, "emacs".into()),
            "keys.use-vscode" => self.change_setting(b, KEY_PROFILE, "vscode".into()),
            "focus.next" | "focus.previous" => Ok(self.focus_part(os, id == "focus.previous")),
            i if crate::clipboard::act::is_act(i) => self.clip_command(b, os, i),
            "edit.paste-older" => self.paste_older(b, os),
            "edit.yank-older" => self.yank_older(b, os),
            "history.forget-text" => self.forget_command(os),
            "forget.next" | "forget.previous" => {
                Ok(self.forget_step(b, os, id == "forget.previous"))
            }
            i if i.starts_with("forget.") => self.forget_act(os, i, None),
            i if i.starts_with("rules.") => self.rules_act(os, i, None),
            i if i.starts_with("term.") => self.term_command(os, i),
            i if i.starts_with("history.") => self.history_command(b, os, i),
            "agent.undo" => self.undo_command(os, &args),
            i if i.starts_with("agent.") => self.agents_command(os, i, None),
            i if crate::review::is_act(i) => self.review_act(os, i, None),
            i if i.starts_with("work.") && i != "work.focus" => Ok(self.work_press(os, i, None)),
            i if i.starts_with("cards.") => Ok(self.cards_press(os, i, None)),
            i if i.starts_with("settings.") => Ok(self.settings_press(os, i, None)),
            i if i.starts_with("edit.") => self.edit_command(b, os, i),
            i if i.starts_with("zoom.") => self.command(b, os, i),
            i if i.starts_with("index.") => self.index_command(os, i),
            i if i.starts_with("scm.") => self.scm_command(os, i),
            i if i.starts_with("debug.") => self.debug_command(os, i),
            i if i.starts_with("extensions.") => Ok(self.extensions_press(os, i, None)),
            "explorer.focus" => self.explorer_focus(os),
            "panel.toggle" => self.toggle_panel(os),
            "panel.views" => {
                self.queue_menu(os, crate::menus::Ask::Views);
                Ok(self.all_dirty())
            }
            "explorer.filter" | "explorer.toggle-changed" | "explorer.collapse-all" => {
                if self.explorers.is_empty() {
                    return Err(villa::Error::invalid(
                        "No project is open: there is no Explorer.",
                    ));
                }
                Ok(self.explorer_press(os, id, None))
            }
            // a view of the left panel that declares this command as its own
            i => match crate::workbench::place_of_command(i) {
                Some(place) => self.go_to_view(os, &place, true),
                None => Err(villa::Error::unavailable("The editor cannot do this yet.")),
            },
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

bod::command! {
    id: "keys.use-emacs",
    title: "Use the Emacs keys",
    doc: "Turn on the Emacs keys (C-x C-s saves). The choice is the setting keys.profile and works at once in every window.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 4, 1),
    handler: |_cx, _args| Ok(serde_json::json!({ "keys": "emacs" })),
}

bod::command! {
    id: "keys.use-vscode",
    title: "Use the VS Code keys",
    doc: "Turn on the VS Code keys (Ctrl S saves). The choice is the setting keys.profile and works at once in every window.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 4, 2),
    handler: |_cx, _args| Ok(serde_json::json!({ "keys": "vscode" })),
}

bod::command! {
    id: "focus.next",
    title: "Move the focus to the next part",
    doc: "Move the keys to the next part of the window that takes them, also out of the text of a file, where Tab is an indent.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 2, 1).short("Next part of the window"),
    handler: |_cx, _args| Ok(serde_json::json!({ "focus": "next" })),
}

bod::command! {
    id: "focus.previous",
    title: "Move the focus to the part before",
    doc: "Move the keys to the part of the window before this one, also out of the text of a file.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 2, 2).short("Previous part of the window"),
    handler: |_cx, _args| Ok(serde_json::json!({ "focus": "previous" })),
}

/// Whether the command ID ends the run of typing: a delete goes on with the run of deletes, and a tab with the typing.
pub(crate) fn ends_step(id: &str) -> bool {
    !id.starts_with("edit.delete-") && id != "edit.tab"
}
/// The text a key types: a character with no control key.
pub(crate) fn typed(ev: &KeyEvent) -> Option<String> {
    match ev.key {
        KeyCode::Char(c) if !ev.ctrl && !ev.alt && !ev.sup => Some(c.to_string()),
        _ => None,
    }
}
