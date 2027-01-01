//! The values of a stopped program: change one, copy one, watch one, look at the one at the cursor, ask for more of a
//! long list, and what Run and Debug holds about them between two stops (docs/guide/debugging.md).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use kvardi::Lp;
use mynd::LpRect;
use mynd::Pad;
use mynd::kit::size;
use mynd::view::ViewModel;
use runstav::methods::debug::{DebugChildList, DebugConsoleLines, DebugEvaluated, DebugWatchList};
use runstav::path_text;
use serde_json::{Value, json};
use tafl::{Obj, Origin, State};

use super::rows::{Data, DebugRow, PAGE};
use super::{DEADLINE, DebugMsg, Why, code, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// Where the card of an asked value goes: the window, the view, the version of its text, and the row of the name that
/// the pointer rests on (none: at the cursor).
pub(super) type Tip = (u64, Obj<ViewModel>, u64, Option<LpRect>);

/// The lines of one answer of `debug/console`.
const CONSOLE_PAGE: usize = 256;
/// The lines of a value that the card at the cursor shows, and the most of one line.
const CARD_LINES: usize = 200;
/// The characters of one line of a card: a longer line goes on in the next.
const CARD_WIDE: usize = 80;

tafl::model! {
    /// What stands over the field of a change; empty: nothing is changed.
    #[derive(Default)]
    pub struct SetHead {
        pub words: String,
    }
}

/// What the typed text of the field goes to.
enum To {
    Variable {
        session: String,
        epoch: u64,
        reference: i64,
        name: String,
    },
    /// The watch by its expression: its place in the list can change while the field is open.
    Watch { expr: String },
    /// The address is of one stop.
    Memory {
        session: String,
        epoch: u64,
        reference: String,
    },
}

/// The part of one project's Run and Debug that is about values.
pub(super) struct Panel {
    pub head: Obj<SetHead>,
    pub text: State<String>,
    to: Option<To>,
    words: String,
    /// The stop whose values are in NOW.
    stop: Option<(String, u64)>,
    /// The values shown at this stop and at the one before it, by row.
    now: HashMap<u64, String>,
    before: HashMap<u64, String>,
    /// The sessions whose earlier output was asked for.
    past: HashSet<String>,
    /// The window, view and version of the text that a card is asked for.
    pub(super) tip: Option<Tip>,
}

impl Panel {
    pub fn new(head: Obj<SetHead>, text: State<String>) -> Self {
        Panel {
            head,
            text,
            to: None,
            words: String::new(),
            stop: None,
            now: HashMap::new(),
            before: HashMap::new(),
            past: HashSet::new(),
            tip: None,
        }
    }

    pub fn words(&self) -> String {
        self.words.clone()
    }

    /// Mark in ROWS each value that is not the one of the stop before.
    pub fn mark(&mut self, data: &Data, rows: &mut [DebugRow]) {
        let at = data
            .session()
            .and_then(|s| Some((s.id.clone(), s.stop.as_ref()?.epoch)));
        if let Some(at) = at
            && self.stop.as_ref() != Some(&at)
        {
            self.before = std::mem::take(&mut self.now);
            self.stop = Some(at);
        }
        for r in rows {
            if matches!(r.kind.as_str(), "var" | "watch") && !r.value.is_empty() {
                r.current = self.before.get(&r.id).is_some_and(|v| *v != r.value);
                self.now.insert(r.id, r.value.clone());
            }
        }
    }
}

/// An answer of a call that this module made.
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    /// A call that changed what the hub holds. REFERENCE: the list whose child changed.
    Changed {
        reference: Option<i64>,
        got: Result<Value, Why>,
    },
    /// The next children of REFERENCE.
    More {
        reference: i64,
        got: Result<DebugChildList, Why>,
    },
    /// What SESSION printed from line SINCE on, before this editor looked.
    Past {
        session: String,
        since: u64,
        got: Result<DebugConsoleLines, Why>,
    },
    /// The pointer stayed on NAME in window OS.
    Rested { os: u64, name: String, version: u64 },
    /// The value at the cursor.
    Tip {
        expr: String,
        got: Result<DebugEvaluated, Why>,
    },
}

/// The value EXPR of a watch has children, or none any more.
pub(super) fn note_reference(data: &mut Data, expr: &str, got: &Result<DebugEvaluated, Why>) {
    match got.as_ref().ok().and_then(|v| v.reference) {
        Some(reference) => data.watch_refs.insert(expr.to_owned(), reference),
        None => data.watch_refs.remove(expr),
    };
}

/// Whether the command ID on a row or the field is one of this module's.
pub(super) fn mine(id: &str) -> bool {
    matches!(
        id,
        "debug.set-row"
            | "debug.set-ok"
            | "debug.set-cancel"
            | "debug.copy-row"
            | "debug.copy-expression-row"
            | "debug.watch-row"
            | "debug.edit-watch-row"
            | "debug.watch-up-row"
            | "debug.watch-down-row"
            | "debug.write-row"
            | "debug.show-value"
            | "debug.evaluate-selection"
            | "debug.watch-selection"
    )
}

/// The children's reference of the list that the row ID of ROWS stands in.
fn parent_of(rows: &[DebugRow], id: u64) -> Option<i64> {
    let at = rows.iter().position(|r| r.id == id)?;
    let depth = rows[at].depth;
    let parent = rows[..at].iter().rev().find(|r| r.depth < depth)?;
    match parent.kind.as_str() {
        "scope" | "var" => Some(parent.num),
        "watch" => parent.path.parse().ok(),
        _ => None,
    }
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let n = part
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(match i <= part.len() {
                true => char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]),
                false => '=',
            });
        }
    }
    out
}

/// The bytes of TEXT, pairs of hex digits with or without blanks between them.
fn hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u32> = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_digit(16))
        .collect::<Option<_>>()?;
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|p| u8::try_from(p[0] * 16 + p[1]).ok())
        .collect()
}

/// The lines of the card for VALUE of EXPR, whose type TY is said when the adapter gave one.
fn card(expr: &str, ty: Option<&str>, value: &str) -> Vec<String> {
    let text = match ty.filter(|t| !t.is_empty()) {
        Some(ty) => format!("{expr}: {ty} = {value}"),
        None => format!("{expr} = {value}"),
    };
    let mut lines: Vec<String> = text
        .lines()
        .flat_map(|l| {
            let chars: Vec<char> = l.chars().collect();
            let parts = chars.chunks(CARD_WIDE.max(1));
            parts.map(String::from_iter).collect::<Vec<_>>()
        })
        .collect();
    if lines.len() > CARD_LINES {
        lines.truncate(CARD_LINES);
        lines.push("\u{2026}".to_owned());
    }
    lines
}

/// The field of a change, under the rows.
pub(super) fn editing(ui: &mut mynd::Ui, h: Obj<SetHead>, text: State<String>) {
    ui.when(
        move |r| !h.get(r).words.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                ui.text(move |r| h.get(r).words)
                    .style(mynd::Style::Small)
                    .cut();
            })
            .pad(Pad::xy(size::S2, size::S1));
            super::page::field(ui, text, "The new text", "debug-set");
            ui.row(|ui| {
                ui.command_button("debug.set-ok").primary().small();
                ui.command_button("debug.set-cancel").quiet().small();
            })
            .gap(Lp(size::S1))
            .pad(Pad::xy(size::S2, size::S1));
        },
    );
}

impl App {
    /// The command ID of this module, on ROW or with no row.
    pub(super) fn value_command(
        &mut self,
        os: u64,
        id: &str,
        row: Option<DebugRow>,
    ) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        match (id, row) {
            ("debug.set-ok", _) => self.value_typed(&root),
            ("debug.set-cancel", _) => {
                Ok(self.value_field(&root, None, String::new(), String::new()))
            }
            ("debug.show-value", _) => self.value_at_cursor(os, &root),
            ("debug.evaluate-selection" | "debug.watch-selection", _) => {
                let expr = self.selected_expr(os)?;
                if id == "debug.watch-selection" {
                    self.watch_add(&root, &expr);
                } else {
                    self.value_evaluate(os, &root, expr)?;
                }
                Ok(Changed::Nothing)
            }
            ("debug.copy-row", Some(row)) if matches!(row.kind.as_str(), "var" | "watch") => {
                Ok(self.value_copy(os, &root, &row.value))
            }
            ("debug.copy-row", Some(row)) if row.kind == "exception" => {
                Ok(self.copied_words(os, &row.path))
            }
            ("debug.copy-expression-row", Some(row)) if row.kind == "var" => {
                Ok(self.copied_words(os, &row.path))
            }
            ("debug.watch-row", Some(row)) if row.kind == "var" => {
                self.watch_add(&root, &row.path);
                Ok(Changed::Nothing)
            }
            ("debug.set-row", Some(row)) if row.kind == "var" => {
                let session = self.debug_session(os)?;
                let Some(d) = self.debugger.get_mut(&root) else {
                    return Ok(Changed::Nothing);
                };
                let epoch = d.at.as_ref().map(|a| a.1);
                let reference = parent_of(&d.rows(), row.id);
                let (Some(epoch), Some(reference)) = (epoch, reference) else {
                    return Err(villa::Error::invalid("The program runs: stop it first."));
                };
                let words = format!("New value of {}", row.name);
                let to = To::Variable {
                    session,
                    epoch,
                    reference,
                    name: row.name,
                };
                Ok(self.value_opens(os, &root, to, words, row.value))
            }
            ("debug.write-row", Some(row)) if !row.memory.is_empty() => {
                let session = self.debug_session(os)?;
                let stop = self.debugger.get(&root).and_then(|d| d.at.as_ref());
                let Some(epoch) = stop.map(|a| a.1) else {
                    return Err(villa::Error::invalid("The program runs: stop it first."));
                };
                let words = format!("Bytes to write where {} is, in hex", row.name);
                let to = To::Memory {
                    session,
                    epoch,
                    reference: row.memory,
                };
                Ok(self.value_opens(os, &root, to, words, String::new()))
            }
            ("debug.edit-watch-row", Some(row)) if row.kind == "watch" => {
                let words = format!("Change the watch {}", row.name);
                let to = To::Watch {
                    expr: row.name.clone(),
                };
                Ok(self.value_opens(os, &root, to, words, row.name))
            }
            ("debug.watch-up-row" | "debug.watch-down-row", Some(row)) if row.kind == "watch" => {
                let to = match id {
                    "debug.watch-up-row" => (row.num - 1).max(0),
                    _ => row.num + 1,
                };
                self.watch_change(&root, json!({ "op": "move", "index": row.num, "to": to }));
                Ok(Changed::Nothing)
            }
            _ => Err(villa::Error::invalid("This row does not have that.")),
        }
    }

    /// The field of a new value opens for the variable NAME of window OS (a scene has no click).
    pub(crate) fn debug_edit_named(&mut self, os: u64, name: &str) -> villa::Result<()> {
        let d = self.debug_root(os).and_then(|r| self.debugger.get_mut(&r));
        let row = d.and_then(|d| {
            let mut rows = d.rows().into_iter();
            rows.find(|r| r.kind == "var" && r.name == name)
        });
        let row = row.ok_or_else(|| villa::Error::invalid("No such variable shows."))?;
        self.value_command(os, "debug.set-row", Some(row))?;
        Ok(())
    }

    /// The command ID on the row NAME of a variable or a watch of window OS, as its menu runs it (a test has no click).
    #[doc(hidden)]
    pub fn debug_row_named(&mut self, os: u64, id: &str, name: &str) -> villa::Result<()> {
        let d = self.debug_root(os).and_then(|r| self.debugger.get_mut(&r));
        let row = d.and_then(|d| {
            let mut rows = d.rows().into_iter();
            rows.find(|r| matches!(r.kind.as_str(), "var" | "watch") && r.name == name)
        });
        let row = row.ok_or_else(|| villa::Error::invalid("No such row shows."))?;
        self.value_command(os, id, Some(row))?;
        Ok(())
    }

    /// The field of a change shows with WORDS over it and TEXT in it; none of TO: it goes.
    fn value_field(&mut self, root: &Path, to: Option<To>, words: String, text: String) -> Changed {
        let Some(d) = self.debugger.get_mut(root) else {
            return Changed::Nothing;
        };
        d.values.to = to;
        d.values.words = words;
        let field = d.values.text;
        self.engine.write(Origin::Model, |w| field.set(w, text));
        self.sync_debugger(root);
        self.all_dirty()
    }

    /// The field of a change of TO opens in window OS, and has the keys.
    fn value_opens(
        &mut self,
        os: u64,
        root: &Path,
        to: To,
        words: String,
        text: String,
    ) -> Changed {
        let changed = self.value_field(root, Some(to), words, text);
        self.docs.documents().focus_field(os, "debug-set");
        changed
    }

    /// The typed text goes where the field was opened for.
    fn value_typed(&mut self, root: &Path) -> villa::Result<Changed> {
        let Some(d) = self.debugger.get_mut(root) else {
            return Ok(Changed::Nothing);
        };
        let text = self.engine.peek(d.values.text);
        let at = d.at.clone();
        match d.values.to.take() {
            Some(To::Variable {
                session,
                epoch,
                reference,
                name,
            }) => {
                let params = json!({
                    "session": session, "epoch": epoch, "reference": reference,
                    "name": name, "value": text,
                });
                ask!(
                    self,
                    root.to_path_buf(),
                    Value,
                    "debug/set-value",
                    params,
                    DEADLINE,
                    move |got| DebugMsg::Value(Told::Changed {
                        reference: Some(reference),
                        got,
                    })
                );
            }
            Some(To::Watch { expr }) if !text.trim().is_empty() => {
                let Some(index) = d.data.watches.iter().position(|e| *e == expr) else {
                    let words = format!("The watch {expr} is gone.");
                    return Ok(self.value_field(root, None, words, text));
                };
                self.watch_change(root, json!({ "op": "edit", "index": index, "expr": text }));
            }
            Some(To::Watch { .. }) | None => {}
            Some(To::Memory {
                session,
                epoch,
                reference,
            }) => {
                if at != Some((session.clone(), epoch)) {
                    let words = "This value is old: the program went on.".to_owned();
                    return Ok(self.value_field(root, None, words, text));
                }
                let Some(bytes) = hex(&text) else {
                    // the field stays for a second try
                    if let Some(d) = self.debugger.get_mut(root) {
                        d.values.to = Some(To::Memory {
                            session,
                            epoch,
                            reference,
                        });
                    }
                    return Err(villa::Error::invalid(
                        "Type the bytes as pairs of hex digits, as 0a ff.",
                    ));
                };
                let params = json!({
                    "session": session, "reference": reference, "data": base64(&bytes),
                });
                ask!(
                    self,
                    root.to_path_buf(),
                    Value,
                    "debug/write-memory",
                    params,
                    DEADLINE,
                    |got| DebugMsg::Value(Told::Changed {
                        reference: None,
                        got,
                    })
                );
            }
        }
        Ok(self.value_field(root, None, String::new(), String::new()))
    }

    fn watch_change(&mut self, root: &Path, change: Value) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let params = d.params(change);
        ask!(
            self,
            root.to_path_buf(),
            DebugWatchList,
            "debug/watch",
            params,
            DEADLINE,
            DebugMsg::Watches
        );
    }

    fn watch_add(&mut self, root: &Path, expr: &str) {
        self.watch_change(root, json!({ "op": "add", "expr": expr }));
    }

    /// The selected text of the view of window OS.
    fn selected_expr(&mut self, os: u64) -> villa::Result<String> {
        let none = || villa::Error::invalid("Select an expression in the text first.");
        let (_, view) = self.shown_view(os).ok_or_else(none)?;
        let taken = self.docs.documents().selected(view)?.ok_or_else(none)?;
        Ok(taken.text)
    }

    /// EXPR is evaluated as typed into the field: the console has the answer.
    fn value_evaluate(&mut self, os: u64, root: &Path, expr: String) -> villa::Result<()> {
        let session = self.debug_session(os)?;
        let params = json!({ "session": session, "expr": expr, "context": "repl" });
        ask!(
            self,
            root.to_path_buf(),
            DebugEvaluated,
            "debug/evaluate",
            params,
            DEADLINE,
            move |got| DebugMsg::Evaluated {
                expr,
                watch: false,
                got,
            }
        );
        Ok(())
    }

    /// The value of the selection, else of the word at the cursor, in a card there.
    fn value_at_cursor(&mut self, os: u64, root: &Path) -> villa::Result<Changed> {
        let none = || villa::Error::invalid("Put the cursor on a name first.");
        let session = self.debug_session(os)?;
        let (_, view) = self.shown_view(os).ok_or_else(none)?;
        let spot = self.docs.docs().spot(view).ok_or_else(none)?;
        let picked = self.docs.documents().selected(view)?.map(|t| t.text);
        let expr = picked.or(spot.word).ok_or_else(none)?;
        let Some(d) = self.debugger.get_mut(root) else {
            return Ok(Changed::Nothing);
        };
        d.values.tip = Some((os, view, spot.version, None));
        let params = json!({ "session": session, "expr": expr, "context": "hover" });
        ask!(
            self,
            root.to_path_buf(),
            DebugEvaluated,
            "debug/evaluate",
            params,
            DEADLINE,
            move |got| DebugMsg::Value(Told::Tip { expr, got })
        );
        Ok(Changed::Nothing)
    }

    /// The card at the cursor, when TOLD is the value that was asked for it. True when it shows.
    pub(crate) fn debug_tip_told(
        &mut self,
        b: &saman::Blocking,
        root: &Path,
        told: &DebugMsg,
    ) -> bool {
        let DebugMsg::Value(Told::Tip { expr, got }) = told else {
            return false;
        };
        let tip = self
            .debugger
            .get_mut(root)
            .and_then(|d| d.values.tip.take());
        let Some((os, view, version, rest)) = tip else {
            return false;
        };
        // a rest on a name that has no value (a keyword) says nothing
        if rest.is_some() && got.is_err() {
            return false;
        }
        let lines = match got {
            Ok(v) => card(expr, v.ty.as_deref(), &v.result),
            Err(e) => card(expr, None, &e.1),
        };
        self.words_card(b, os, view, version, rest, lines);
        true
    }

    /// VALUE on the clipboard. It is a text of the stopped frame's file, so that file's rules hold for it.
    pub(super) fn value_copy(&mut self, os: u64, root: &Path, value: &str) -> Changed {
        let file: Option<PathBuf> = self.debugger.get(root).and_then(|d| {
            let stop = d.data.session()?.stop.as_ref()?;
            let frame = stop.frames.iter().find(|f| f.id == stop.frame)?;
            Some(path_text::decode(frame.path.as_deref()?).into())
        });
        match file {
            Some(file) => self.copied_text(os, &file, value.to_owned()),
            None => self.copied_words(os, value),
        }
    }

    /// The row ROW says that there is more: ask for the next of it.
    pub(super) fn debug_more(&mut self, root: &Path, row: &DebugRow) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let Some((session, epoch)) = d.at.clone() else {
            return;
        };
        if row.path == "frames" {
            let params = json!({ "session": session, "epoch": epoch });
            ask!(
                self,
                root.to_path_buf(),
                Value,
                "debug/stack",
                params,
                DEADLINE,
                |got| DebugMsg::Value(Told::Changed {
                    reference: None,
                    got,
                })
            );
            return;
        }
        let reference = row.num;
        let params = json!({
            "session": session, "epoch": epoch, "reference": reference,
            "start": d.data.held(reference),
        });
        ask!(
            self,
            root.to_path_buf(),
            DebugChildList,
            "debug/children",
            params,
            DEADLINE,
            move |got| DebugMsg::Value(Told::More { reference, got })
        );
    }

    /// A watch whose value has fields opens or closes.
    pub(super) fn debug_watch_open(&mut self, root: &Path, row: &DebugRow) {
        let Ok(reference) = row.path.parse::<i64>() else {
            return;
        };
        let Some(d) = self.debugger.get_mut(root) else {
            return;
        };
        if d.data.open.remove(&reference) {
            return;
        }
        d.data.open.insert(reference);
        if d.data.children.contains_key(&reference) {
            return;
        }
        let Some((session, epoch)) = d.at.clone() else {
            return;
        };
        let params = json!({ "session": session, "epoch": epoch, "reference": reference });
        ask!(
            self,
            root.to_path_buf(),
            DebugChildList,
            "debug/children",
            params,
            DEADLINE,
            move |got| DebugMsg::Children { reference, got }
        );
    }

    /// A frame whose source is no file: its text in the page.
    pub(super) fn debug_source_of(&mut self, os: u64, root: &Path, id: i64) -> villa::Result<()> {
        let found = self.debugger.get(root).and_then(|d| {
            let session = d.data.session()?;
            let frame = session.stop.as_ref()?.frames.iter().find(|f| f.id == id)?;
            let source = frame.source.filter(|_| frame.path.is_none())?;
            Some((session.id.clone(), source, frame.name.clone()))
        });
        let Some((session, source, of)) = found else {
            return Ok(());
        };
        let place = code::Place {
            what: code::What::Source,
            session,
            reference: source.to_string(),
            of,
            offset: 0,
        };
        self.open_code(os, place)
    }

    /// What the shown session printed before this editor looked, asked once.
    pub(super) fn debug_past(&mut self, root: &Path) {
        let Some(d) = self.debugger.get_mut(root) else {
            return;
        };
        let Some(session) = d.data.session().map(|s| s.id.clone()) else {
            return;
        };
        if d.data.logs.of(&session).is_none() && d.values.past.insert(session.clone()) {
            self.debug_past_from(root, session, 0);
        }
    }

    fn debug_past_from(&mut self, root: &Path, session: String, since: u64) {
        let params = json!({ "session": session, "since": since });
        ask!(
            self,
            root.to_path_buf(),
            DebugConsoleLines,
            "debug/console",
            params,
            DEADLINE,
            move |got| DebugMsg::Value(Told::Past {
                session,
                since,
                got,
            })
        );
    }

    /// An answer of this module's calls. True when a view changed.
    pub(super) fn value_told(&mut self, root: &Path, told: &Told) -> bool {
        if let Told::Rested { os, name, version } = told {
            self.debug_rested(root, *os, name, *version);
            return false;
        }
        let Some(d) = self.debugger.get_mut(root) else {
            return false;
        };
        match told {
            Told::Changed {
                reference,
                got: Ok(_),
            } => {
                if let Some(reference) = *reference {
                    // a scope's first page comes with the state: only what was asked on top of it is old
                    let held = d.data.children.remove(&reference).is_some();
                    if held
                        && !d.data.in_state(reference)
                        && let Some((session, epoch)) = d.at.clone()
                    {
                        let params = json!({
                            "session": session, "epoch": epoch, "reference": reference,
                        });
                        ask!(
                            self,
                            root.to_path_buf(),
                            DebugChildList,
                            "debug/children",
                            params,
                            DEADLINE,
                            move |got| DebugMsg::Children { reference, got }
                        );
                    }
                }
                self.debug_state(root);
                self.debug_watches(root);
                return false;
            }
            Told::More {
                reference,
                got: Ok(list),
            } => {
                if list.variables.len() < PAGE {
                    d.data.complete.insert(*reference);
                }
                let held = d.data.children.entry(*reference).or_default();
                held.extend(list.variables.iter().cloned());
            }
            Told::Past {
                session,
                since,
                got: Ok(lines),
            } => {
                // the answer has what came as events too
                if *since == 0 {
                    d.data.logs.clear(session);
                }
                for line in &lines.lines {
                    let said = super::console::Said::of_past(line);
                    d.data.logs.push(session, said, false);
                }
                if lines.lines.len() >= CONSOLE_PAGE {
                    self.debug_past_from(root, session.clone(), lines.next);
                }
            }
            Told::Changed { got: Err(e), .. }
            | Told::More { got: Err(e), .. }
            | Told::Past { got: Err(e), .. } => d.error.clone_from(&e.1),
            Told::Tip { .. } | Told::Rested { .. } => return false,
        }
        self.sync_debugger(root);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches: bytes written to memory that are not the typed ones, or a typing error that writes something
    #[test]
    fn typed_hex_becomes_the_bytes_of_the_write() {
        assert_eq!(hex("0a ff 00"), Some(vec![10, 255, 0]));
        assert_eq!(hex("0a f"), None);
        assert_eq!(hex("zz"), None);
        assert_eq!(hex(""), None);
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man!"), "TWFuIQ==");
    }
}
