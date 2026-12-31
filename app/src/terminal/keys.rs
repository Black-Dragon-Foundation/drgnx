//! The keys of a terminal: every key goes to its program, but those of the editor's commands that the setting
//! `terminal.editor-keys` names.

use lykill::{KeyCode, KeyEvent, Named, Resolution, Session};
use serde_json::{Value, json};

use crate::frame::{App, Changed};

/// The setting: the commands, by the start of their name, whose keys stay the editor's while a terminal has the keys.
const EDITOR_KEYS: &str = "terminal.editor-keys";

/// The name of EV's key as the hub knows it, and the text that it types.
fn name_of(ev: KeyEvent) -> Option<(String, Option<String>)> {
    let named = |name: &str| Some((name.to_owned(), None));
    match ev.key {
        KeyCode::Named(n) => match n {
            Named::Enter => named("return"),
            Named::Tab => named("tab"),
            Named::Escape => named("escape"),
            Named::Backspace => named("backspace"),
            Named::Delete => named("delete"),
            Named::Insert => named("insert"),
            Named::Up => named("up"),
            Named::Down => named("down"),
            Named::Left => named("left"),
            Named::Right => named("right"),
            Named::Home => named("home"),
            Named::End => named("end"),
            Named::PageUp => named("page-up"),
            Named::PageDown => named("page-down"),
            Named::Menu => None,
            Named::F(n) => Some((format!("f{n}"), None)),
        },
        KeyCode::Char(c) => {
            let text = (!ev.ctrl && !ev.alt && !ev.sup).then(|| c.to_string());
            let name = if c == ' ' {
                "space".to_owned()
            } else {
                c.to_string()
            };
            Some((name, text))
        }
    }
}

/// The modifiers of EV by their names.
fn mods_of(ev: KeyEvent) -> Vec<&'static str> {
    let held = [
        (ev.ctrl, "ctrl"),
        (ev.shift, "shift"),
        (ev.alt, "alt"),
        (ev.sup, "super"),
    ];
    held.iter().filter(|h| h.0).map(|h| h.1).collect()
}

impl App {
    /// EV in window OS, when a terminal has its keys or its search field has them; none: the editor takes the key.
    pub(crate) fn term_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        if self.terms.open.is_empty() || self.palette_mode(os).is_some() {
            return None;
        }
        if self.projects.at == Some(os) {
            return None;
        }
        let tab = self.current_tab(os)?.0;
        if !self.terms.open.contains_key(&tab) {
            return None;
        }
        let docs = self.docs.docs();
        if let Some(block) = docs.focused(os) {
            // the search field takes its text; Enter and Escape move and leave
            if docs.tag(block).is_none_or(|t| t != "terminal-find") {
                return None;
            }
            let id = match ev.key {
                KeyCode::Named(Named::Enter) if ev.shift => "term.find-previous",
                KeyCode::Named(Named::Enter) => "term.find-next",
                KeyCode::Named(Named::Escape) => "term.find-close",
                _ => return None,
            };
            let done = self.term_command(os, id);
            return Some(done.unwrap_or_else(|e| self.command_failed_in(os, id, &e)));
        }
        if docs.wanted_view(os).is_some() || self.editor_keeps(os, ev) {
            return None;
        }
        let (key, text) = name_of(ev)?;
        let v = self.terms.open.get_mut(&tab)?;
        // a key that goes to the program shows the screen's end and marks nothing
        v.back = 0;
        v.selected = None;
        let mut params = json!({ "id": v.id, "key": key, "mods": mods_of(ev) });
        if let Some(text) = text {
            params["text"] = Value::String(text);
        }
        if let KeyCode::Char(c) = ev.key {
            let plain = c.to_lowercase().next().unwrap_or(c);
            params["unshifted"] = json!(u32::from(plain));
        }
        self.term_send("term/key", params);
        Some(self.all_dirty())
    }

    /// Whether EV is the key of a command that stays the editor's over a terminal.
    fn editor_keeps(&mut self, os: u64, ev: KeyEvent) -> bool {
        let cx = self.key_context(os);
        let Resolution::Command(id) =
            Session::new(self.fixed.chord_wait).feed(&self.keymap, ev, &cx)
        else {
            return false;
        };
        let kept: Vec<String> = self.term_setting(EDITOR_KEYS).unwrap_or_default();
        kept.iter().any(|start| id.starts_with(start.as_str()))
    }
}
