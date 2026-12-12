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
//! blocking token, as it does the start page's opens.

use lykill::{KeyCode, KeyContext, KeyEvent, Keymap, Named, Profile, Resolution};
use mynd::{Handled, TextEv};
use serde_json::Value;

use crate::frame::{App, Changed};
use crate::palette::Mode;

/// The keymap the app starts with: the rows of the profile `vscode`.
pub fn default_keymap() -> Keymap {
    Profile::builtin("vscode").map_or_else(Keymap::new, |p| Keymap::from_profile(&p))
}

impl App {
    /// The chord that runs command ID, in the Emacs spelling; empty when it has none.
    pub(crate) fn chord_of(&self, id: &str) -> String {
        self.keymap
            .bindings_of(id)
            .first()
            .map(|b| lykill::format_chord(&b.chord))
            .unwrap_or_default()
    }

    /// A key of window OS waits for the run loop ([`App::run_keys`]).
    pub fn queue_key(&mut self, os: u64, ev: KeyEvent) {
        self.keys_in.push((os, ev));
    }

    /// The keys that came since the last call are done, in order.
    pub fn run_keys(&mut self, b: &saman::Blocking) -> villa::Result<Changed> {
        let mut out = Changed::Nothing;
        for (os, ev) in std::mem::take(&mut self.keys_in) {
            if self.key(b, os, ev) == Changed::Redraw {
                out = Changed::Redraw;
            }
        }
        Ok(out)
    }

    /// One key press in window OS.
    pub fn key(&mut self, b: &saman::Blocking, os: u64, ev: KeyEvent) -> Changed {
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        // 1. Esc closes the palette
        if plain && ev.key == KeyCode::Named(Named::Escape) && self.palette_mode(os).is_some() {
            return self.palette_close(os);
        }
        // 2. the documents: Tab, a list's keys, a field's keys, Enter on a field of a list's group
        let handled = self.docs.documents().key(b, &mut self.engine, os, ev);
        if handled == Handled::Yes {
            // what a row's command wrote (the palette's choice) is done now, as the run loop does after a step
            let mut out = self.all_dirty();
            match self.run_palette(b) {
                Ok(Changed::Nothing) => {}
                Ok(c) => out = c,
                Err(e) => tracing::warn!("the palette's choice failed: {e}"),
            }
            return out;
        }
        // 3. the keymap
        if let Resolution::Command(id) = self.keymap.resolve(&[ev], &KeyContext::new()) {
            return match self.run_id(b, os, &id, Value::Null) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("the command `{id}` failed: {e}");
                    Changed::Nothing
                }
            };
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
            && self.start_state().shown
        {
            if let Some((row, _)) = self.start_rows().into_iter().nth(i) {
                self.welcome_press("welcome.open-recent", Some(row.erase()));
            }
            return Changed::Nothing;
        }
        // 6. a character is the text of the field that has the focus
        if let Some(t) = typed(&ev)
            && text_focus
        {
            self.docs
                .documents()
                .text_input(b, &mut self.engine, os, TextEv::Commit(t));
            return self.all_dirty();
        }
        Changed::Nothing
    }

    /// Run the command ID (the palette's choice, a chord, a click) in window OS with ARGS, as the user. The commands of one
    /// family have their own handler in the app; this is the one place that knows which.
    pub fn run_id(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        args: Value,
    ) -> villa::Result<Changed> {
        match id {
            "palette.open" => Ok(self.palette_open(os, Mode::Commands)),
            "palette.quick-open" => Ok(self.palette_open(os, Mode::Files)),
            "file.open-folder" | "window.close" | "window.minimise" | "window.maximise" => {
                Ok(self.press(os, id, None))
            }
            "project.open" | "project.open-recent" | "file.open" => self.open_command(b, id, args),
            "chrome.reset" => self.chrome_command(b, id, args),
            i if i.starts_with("zoom.") => self.command(b, os, i),
            i if i.starts_with("index.") => self.index_command(i),
            i if i.starts_with("explorer.") => Ok(self.explorer_press(i, None)),
            _ => {
                self.registry.run(id, args, &mut bod::Cx::user())?;
                Ok(Changed::Nothing)
            }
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
