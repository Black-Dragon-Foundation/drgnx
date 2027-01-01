//! The suggestions of the field "Evaluate" (docs/guide/debugging.md, "The debug console"): the adapter's completions
//! of the typed text, in a list over the field. One question at a time; an answer for a text that is no longer typed
//! is dropped. The first row is marked quietly; after an arrow key `Enter` takes the marked row.

use lykill::{KeyCode, KeyEvent, Named};
use mot::Token as T;
use runstav::methods::debug::{CompletionTarget, DebugCompletionList};
use serde_json::json;
use tafl::{List, Obj, Origin};

use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The rows that the list has at most.
const MOST: usize = 8;

tafl::model! {
    #[derive(Default)]
    pub struct SuggestRow {
        pub id: u64,
        pub text: String,
        pub kind: String,
        /// 0: not marked; 1: the row that `Tab` takes; 2: also `Enter` takes it.
        pub marked: u32,
    }
}

/// The list of one window's console.
#[derive(Clone, Default)]
pub(super) struct Suggest {
    /// The text of the last question, and whether its answer is still to come.
    asked: String,
    waiting: bool,
    targets: Vec<CompletionTarget>,
    at: usize,
    arrowed: bool,
    pub(super) shown: Vec<(u64, Obj<SuggestRow>)>,
}

impl mynd::Present for SuggestRow {
    fn present(ui: &mut mynd::Ui, row: Obj<Self>) {
        ui.switch(
            move |r| row.get(r).marked,
            move |ui, marked| {
                let marked = *marked;
                let mut line = ui.list_row(move |ui| {
                    ui.text(move |r| row.get(r).text)
                        .style(mynd::Style::SmallCode)
                        .cut();
                    ui.spacer();
                    ui.text(move |r| row.get(r).kind)
                        .style(mynd::Style::Small)
                        .colour(T::Subtle);
                });
                line.press("debug.suggest-take", Some(row.erase()));
                match marked {
                    1 => {
                        line.fill(T::SelQuiet);
                    }
                    2 => {
                        line.fill(T::Sel).ring(T::Focus);
                    }
                    _ => {}
                }
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("debug.suggest-take");
    }
}

/// TEXT with the span that TARGET replaces replaced by what it inserts. Without a span it is the last word.
pub(super) fn taken(text: &str, target: &CompletionTarget) -> String {
    let chars: Vec<char> = text.chars().collect();
    let word = chars
        .iter()
        .rev()
        .take_while(|c| c.is_alphanumeric() || **c == '_')
        .count();
    let start = target.start.map_or(chars.len() - word, |s| s as usize);
    let start = start.min(chars.len());
    let end = target.length.map_or(chars.len(), |l| start + l as usize);
    let end = end.clamp(start, chars.len());
    let insert = target.text.as_deref().unwrap_or(&target.label);
    let before: String = chars[..start].iter().collect();
    let after: String = chars[end..].iter().collect();
    format!("{before}{insert}{after}")
}

impl Suggest {
    fn close(&mut self) {
        self.targets.clear();
        self.at = 0;
        self.arrowed = false;
    }

    fn open(&self) -> bool {
        !self.targets.is_empty()
    }

    fn rows(&self) -> Vec<SuggestRow> {
        let rows = self.targets.iter().enumerate().map(|(i, t)| SuggestRow {
            id: i as u64,
            text: t.label.clone(),
            kind: t.ty.clone().unwrap_or_default(),
            marked: match (i == self.at, self.arrowed) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            },
        });
        rows.collect()
    }
}

impl App {
    /// Each turn: the field "Evaluate" of a console that has a new text asks for its completions. Whether a list went.
    pub(crate) fn sync_suggestions(&mut self) -> bool {
        let mut went = false;
        for os in self.console_windows() {
            let Some((root, field)) = self.console_eval(os) else {
                continue;
            };
            let text = self.engine.peek(field);
            let Some(s) = self.debug_consoles.suggest(os) else {
                continue;
            };
            if s.asked == text || s.waiting {
                continue;
            }
            s.asked.clone_from(&text);
            let d = self.debugger.get(&root);
            let stopped = d.and_then(|d| d.data.session());
            let stop = stopped.and_then(|s| s.stop.as_ref().map(|stop| (s, stop)));
            let at = stop.map(|(s, stop)| (s.id.clone(), stop.frame));
            match at.filter(|_| !text.trim().is_empty()) {
                Some((session, frame)) => {
                    if let Some(s) = self.debug_consoles.suggest(os) {
                        s.waiting = true;
                    }
                    let column = text.chars().count();
                    let params = json!({
                        "session": session,
                        "frame": frame,
                        "text": text,
                        "column": column,
                    });
                    ask!(
                        self,
                        root,
                        DebugCompletionList,
                        "debug/completions",
                        params,
                        DEADLINE,
                        move |got| DebugMsg::Completions { os, text, got }
                    );
                }
                None => {
                    if let Some(s) = self.debug_consoles.suggest(os) {
                        s.close();
                    }
                    self.draw_suggestions(os);
                    went = true;
                }
            }
        }
        went
    }

    /// The completions for TEXT of the console of window OS. An old text opens no list.
    pub(super) fn suggestions_told(
        &mut self,
        os: u64,
        text: &str,
        got: &Result<DebugCompletionList, super::Why>,
    ) {
        let now = self.console_eval(os).map(|(_, f)| self.engine.peek(f));
        let Some(s) = self.debug_consoles.suggest(os) else {
            return;
        };
        s.waiting = false;
        s.close();
        if now.as_deref() == Some(text)
            && let Ok(list) = got
        {
            s.targets = list.targets.iter().take(MOST).cloned().collect();
        }
        self.draw_suggestions(os);
    }

    fn draw_suggestions(&mut self, os: u64) {
        let Some((list, s)) = self.debug_consoles.suggest_list(os) else {
            return;
        };
        let want = s.rows();
        let before = s.shown.clone();
        let held: std::collections::HashMap<u64, Obj<SuggestRow>> =
            before.iter().copied().collect();
        let shown = self.engine.write(Origin::Model, |w| {
            let objs: Vec<(u64, Obj<SuggestRow>)> = want
                .into_iter()
                .map(|row| match held.get(&row.id) {
                    Some(o) => {
                        let id = row.id;
                        o.update(w, |m| *m = row);
                        (id, *o)
                    }
                    None => (row.id, w.insert(row)),
                })
                .collect();
            crate::models::order(w, list, &before, &objs);
            objs
        });
        if let Some(s) = self.debug_consoles.suggest(os) {
            s.shown = shown;
        }
        self.all_dirty();
    }

    /// The row AT of the list of window OS (none: the marked one) goes into the field.
    pub(super) fn take_suggestion(&mut self, os: u64, at: Option<usize>) {
        let Some((_, field)) = self.console_eval(os) else {
            return;
        };
        let text = self.engine.peek(field);
        let Some(s) = self.debug_consoles.suggest(os) else {
            return;
        };
        let Some(target) = s.targets.get(at.unwrap_or(s.at)) else {
            return;
        };
        let now = taken(&text, target);
        s.close();
        // what was taken is not asked about
        s.asked.clone_from(&now);
        let docs = self.docs.documents();
        if let Some(block) = docs.focused(os)
            && docs.field_select_all(&self.engine, block)
        {
            docs.field_insert(&mut self.engine, block, &now);
        } else {
            self.engine.write(Origin::User, |w| field.set(w, now));
        }
        self.draw_suggestions(os);
    }

    /// A key in the field "Evaluate" while its list is open; none: the key is not the list's.
    pub(super) fn suggest_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        let docs = self.docs.docs();
        let block = docs.focused(os)?;
        if docs.tag(block) != Some("debug-eval") {
            return None;
        }
        let s = self.debug_consoles.suggest(os).filter(|s| s.open())?;
        let last = s.targets.len() - 1;
        match ev.key {
            KeyCode::Named(Named::Down | Named::Up) => {
                // the first arrow key marks the row it is on as the one that `Enter` takes
                if s.arrowed {
                    s.at = if ev.key == KeyCode::Named(Named::Down) {
                        (s.at + 1).min(last)
                    } else {
                        s.at.saturating_sub(1)
                    };
                }
                s.arrowed = true;
            }
            KeyCode::Named(Named::Tab) => self.take_suggestion(os, None),
            KeyCode::Named(Named::Enter) if s.arrowed => self.take_suggestion(os, None),
            KeyCode::Named(Named::Escape) => s.close(),
            KeyCode::Named(Named::Enter) => {
                // the typed text is evaluated: the list goes with it
                s.close();
                self.draw_suggestions(os);
                return None;
            }
            _ => return None,
        }
        self.draw_suggestions(os);
        Some(self.all_dirty())
    }
}

/// The list over the field of a console.
pub(super) fn list(ui: &mut mynd::Ui, rows: List<SuggestRow>) {
    ui.list(rows, |ui, row| {
        ui.show(row);
    })
    .label("Suggestions");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(label: &str, start: Option<u32>, length: Option<u32>) -> CompletionTarget {
        CompletionTarget {
            label: label.to_owned(),
            text: None,
            ty: None,
            start,
            length,
        }
    }

    // Catches: a suggestion that replaces the whole text, or that stands after what was typed
    #[test]
    fn a_suggestion_replaces_the_span_it_names_else_the_last_word() {
        assert_eq!(
            taken("body.ma", &target("mass", Some(5), Some(2))),
            "body.mass"
        );
        assert_eq!(taken("body.ma", &target("mass", None, None)), "body.mass");
        assert_eq!(taken("", &target("mass", Some(9), Some(9))), "mass");
    }
}
