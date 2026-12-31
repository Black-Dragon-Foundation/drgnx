//! Run and Debug: the view of the left dock over the debug sessions of the open project
//! (docs/guide/debugging.md). The hub owns the sessions and the breakpoints. This module holds what it answered, one
//! writer ([`App::debug_told`]), and makes the rows of it. It asks again when the hub's event says that a session or
//! a file's breakpoints changed.

mod page;
mod rows;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runstav::methods::debug::{
    DebugChildList, DebugConfigList, DebugConsoleLines, DebugEvaluated, DebugStarted,
    DebugStateList, DebugWatchList,
};
use runstav::path_text;
use serde_json::{Value, json};
use tafl::{List, Obj, Origin, State};

use crate::frame::{App, Changed};
use crate::link::Msg;

use rows::{Data, Point, Row};

pub(crate) const DOC: &str = "run-debug";

/// A read or a control of a session.
const DEADLINE: Duration = Duration::from_secs(60);
/// A start runs the configuration's tasks first: a build may take long.
const START: Duration = Duration::from_secs(1800);

/// Why a call failed: the kind and the words of the error.
pub(crate) type Why = (villa::Kind, String);

fn why(e: villa::Error) -> Why {
    (e.kind(), e.message().to_owned())
}

/// Ask the hub METHOD with PARAMS for a TY; its answer comes back to [`App::debug_told`] as WRAP says.
macro_rules! ask {
    ($app:expr, $ty:ty, $method:expr, $params:expr, $deadline:expr, $wrap:expr) => {
        if let Some(link) = $app.link.as_ref() {
            let call = link.hub().call::<_, $ty>($method, &$params, $deadline);
            let link = link.clone();
            let pool = link.pool().clone();
            let wrap = $wrap;
            pool.spawn("app:debug", async move {
                let got = call.await.map_err(why);
                link.tell(Msg::Debug(Box::new(wrap(got))));
            })
            .detach("a read or a control of a debug session ends with the hub's answer");
        }
    };
}

/// What the hub answered, and its events.
#[derive(Clone, Debug, PartialEq)]
pub enum DebugMsg {
    Configs(Result<DebugConfigList, Why>),
    State(Result<DebugStateList, Why>),
    Started(Result<DebugStarted, Why>),
    /// A control, a breakpoint's change or a selection ended.
    Done(Result<Value, Why>),
    Watches(Result<DebugWatchList, Why>),
    Children {
        reference: i64,
        got: Result<DebugChildList, Why>,
    },
    /// The value of EXPR: of a watch (WATCH), else what the user typed.
    Evaluated {
        expr: String,
        watch: bool,
        got: Result<DebugEvaluated, Why>,
    },
    Console(Result<DebugConsoleLines, Why>),
    /// An event of the hub whose name starts with `debug-`.
    Event {
        event: String,
        data: Value,
    },
}

tafl::model! {
    /// What stands over the rows.
    #[derive(Default)]
    pub struct Head {
        /// Of the session that shows: `starting`, `running`, `stopped`, `ending`; empty: there is none.
        pub state: String,
        pub error: String,
    }
}

/// The Run and Debug view of one project.
pub(crate) struct Debugger {
    root: PathBuf,
    data: Data,
    error: String,
    /// The stop the view shows: its session and epoch.
    at: Option<(String, u64)>,
    head: Obj<Head>,
    watch: State<String>,
    eval: State<String>,
    list: List<Row>,
    shown: Vec<(u64, Obj<Row>)>,
}

impl Debugger {
    fn params(&self, mut more: Value) -> Value {
        more["root"] = Value::String(path_text::encode(&self.root));
        more
    }

    fn head_now(&self) -> Head {
        Head {
            state: self
                .data
                .session()
                .map(|s| s.state.clone())
                .unwrap_or_default(),
            error: self.error.clone(),
        }
    }
}

fn points(list: &Value) -> Vec<Point> {
    let list = list.as_array().map_or(&[][..], Vec::as_slice);
    list.iter()
        .filter_map(|b| {
            Some(Point {
                id: b["id"].as_u64()?,
                line: u32::try_from(b["line"].as_u64()?).ok()?,
                enabled: b["enabled"].as_bool().unwrap_or(true),
            })
        })
        .collect()
}

impl App {
    /// Run and Debug is made again for ROOT, the folder of the project that is open now.
    pub(crate) fn open_debugger(&mut self, root: Option<std::path::PathBuf>) {
        if self.debugger.as_ref().map(|d| &d.root) == root.as_ref() {
            self.install_debugger();
            return;
        }
        self.debugger = None;
        let Some(root) = root else {
            return;
        };
        let e = &mut self.engine;
        let slab = e.slab(tafl::InstanceKey {
            doc: DOC.into(),
            path: Arc::from(&[][..]),
        });
        let watch = e.durable(slab, String::new());
        let eval = e.durable(slab, String::new());
        let list = e.list::<Row>();
        let head = e.write(Origin::Model, |w| w.insert(Head::default()));
        self.debugger = Some(Box::new(Debugger {
            root,
            data: Data::default(),
            error: String::new(),
            at: None,
            head,
            watch,
            eval,
            list,
            shown: Vec::new(),
        }));
        self.install_debugger();
        self.debug_read();
        self.sync_debugger();
    }

    /// The view's document, presentations and commands are in the documents.
    pub(crate) fn install_debugger(&mut self) {
        if let Some(d) = &self.debugger {
            page::install(self.docs.documents(), d.head, d.list, d.watch, d.eval);
        }
    }

    /// Read the configurations and the sessions of the project.
    fn debug_read(&mut self) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        let params = d.params(json!({}));
        ask!(
            self,
            DebugConfigList,
            "debug/configs",
            params,
            DEADLINE,
            DebugMsg::Configs
        );
        self.debug_state();
    }

    fn debug_state(&mut self) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        let params = d.params(json!({}));
        ask!(
            self,
            DebugStateList,
            "debug/state",
            params,
            DEADLINE,
            DebugMsg::State
        );
    }

    /// The watches' values at the stop the view shows.
    fn debug_watches(&mut self) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        let Some(session) = d.data.session().filter(|s| s.stop.is_some()) else {
            return;
        };
        let id = session.id.clone();
        for expr in d.data.watches.clone() {
            let params = json!({ "session": id, "expr": expr, "context": "watch" });
            ask!(
                self,
                DebugEvaluated,
                "debug/evaluate",
                params,
                DEADLINE,
                move |got| DebugMsg::Evaluated {
                    expr,
                    watch: true,
                    got,
                }
            );
        }
    }

    /// What the hub told. True when the view changed.
    pub(crate) fn debug_told(&mut self, told: &DebugMsg) -> bool {
        let Some(d) = self.debugger.as_mut() else {
            return false;
        };
        match told {
            DebugMsg::Configs(Ok(list)) => d.data.configs.clone_from(&list.configs),
            DebugMsg::State(Ok(state)) => {
                d.data.sessions.clone_from(&state.sessions);
                d.data.watches.clone_from(&state.watches);
                d.data.breakpoints = state
                    .breakpoints
                    .iter()
                    .map(|f| {
                        let points = f.points.iter().map(|p| Point {
                            id: p.id,
                            line: p.line,
                            enabled: p.enabled,
                        });
                        (f.path.clone(), points.collect())
                    })
                    .collect();
                let at = d.data.session().and_then(|s| {
                    let stop = s.stop.as_ref()?;
                    Some((s.id.clone(), stop.epoch))
                });
                if at != d.at {
                    // the references of the variables are of one stop
                    d.data.open.clear();
                    d.data.children.clear();
                    d.data.watched.clear();
                    d.at = at;
                    self.debug_watches();
                }
            }
            DebugMsg::Watches(Ok(list)) => {
                d.data.watches.clone_from(&list.expressions);
                self.debug_watches();
            }
            DebugMsg::Children {
                reference,
                got: Ok(list),
            } => {
                d.data.children.insert(*reference, list.variables.clone());
            }
            DebugMsg::Evaluated { expr, watch, got } => {
                let value = match got {
                    Ok(v) => v.result.clone(),
                    Err(e) => e.1.clone(),
                };
                if *watch {
                    d.data.watched.insert(expr.clone(), value);
                } else {
                    d.data.say(format!("> {expr}"));
                    d.data.say(value);
                }
            }
            DebugMsg::Console(Ok(lines)) => {
                for line in &lines.lines {
                    d.data.say(line.text.clone());
                }
            }
            DebugMsg::Started(Ok(started)) => {
                if started.needs.is_some() {
                    // trust, inputs and the process picker have no page yet
                    d.error = "This configuration asks for trust or an input first. \
                               Trust the folder with `drgnx trust`."
                        .to_owned();
                }
            }
            DebugMsg::Done(Ok(answer)) => {
                // a change of a breakpoint answers the file's list
                if let Some(path) = answer["path"].as_str() {
                    set_points(&mut d.data, path, points(&answer["breakpoints"]));
                }
            }
            DebugMsg::Event { event, data } => return self.debug_event(event, data),
            DebugMsg::Configs(Err(e))
            | DebugMsg::State(Err(e))
            | DebugMsg::Started(Err(e))
            | DebugMsg::Done(Err(e))
            | DebugMsg::Watches(Err(e))
            | DebugMsg::Children { got: Err(e), .. }
            | DebugMsg::Console(Err(e)) => d.error.clone_from(&e.1),
        }
        self.sync_debugger();
        true
    }

    fn debug_event(&mut self, event: &str, data: &Value) -> bool {
        let Some(d) = self.debugger.as_mut() else {
            return false;
        };
        match event {
            "debug-state" | "debug-ended" => self.debug_state(),
            "debug-frame" => {
                let path = data["path"].as_str().filter(|_| data["open"] == true);
                let line = data["line"].as_u64();
                if let (Some(path), Some(line)) = (path, line) {
                    let file = path_text::decode(path);
                    let line = u32::try_from(line).unwrap_or(1);
                    let windows: Vec<u64> = self.wins.keys().copied().collect();
                    if let Some(os) = windows.first()
                        && let Err(e) = self.debug_go(*os, file.as_ref(), line)
                    {
                        tracing::warn!("the stopped line does not open: {e}");
                    }
                }
                self.debug_state();
            }
            "debug-output" => {
                let session = data["session"].as_str();
                if d.data
                    .session()
                    .is_none_or(|s| Some(s.id.as_str()) != session)
                {
                    return false;
                }
                for line in data["lines"].as_array().into_iter().flatten() {
                    d.data
                        .say(line["text"].as_str().unwrap_or_default().to_owned());
                }
            }
            "debug-breakpoints" => {
                if let Some(path) = data["path"].as_str()
                    && Path::new(&path_text::decode(path)).starts_with(&d.root)
                {
                    set_points(&mut d.data, path, points(&data["breakpoints"]));
                }
            }
            "debug-notice" => {
                d.error = data["message"].as_str().unwrap_or_default().to_owned();
            }
            _ => return false,
        }
        self.sync_debugger();
        true
    }

    /// Open FILE at LINE (1-based) in window OS.
    fn debug_go(&mut self, os: u64, file: &Path, line: u32) -> villa::Result<Changed> {
        self.open_for_user(os, file, smidja::How::Preview)?;
        self.view_command(os, "view.goto-line", &json!({ "line": line }))
    }

    /// Write what the view shows: the head and the rows.
    pub(crate) fn sync_debugger(&mut self) {
        let Some(d) = self.debugger.as_mut() else {
            return;
        };
        let head = d.head_now();
        let want = rows::plan(&d.data);
        let held: std::collections::HashMap<u64, Obj<Row>> = d.shown.iter().copied().collect();
        let (slot, list, before) = (d.head, d.list, &d.shown);
        let shown = self.engine.write(Origin::Model, |w| {
            slot.update(w, |m| *m = head);
            let objs: Vec<(u64, Obj<Row>)> = want
                .iter()
                .map(|row| match held.get(&row.id) {
                    Some(o) => {
                        o.update(w, |m| *m = row.clone());
                        (row.id, *o)
                    }
                    None => (row.id, w.insert(row.clone())),
                })
                .collect();
            crate::models::order(w, list, before, &objs);
            objs
        });
        d.shown = shown;
        self.all_dirty();
    }

    /// Enter in one of the two fields; none: the key is not Run and Debug's.
    pub(crate) fn debug_key(&mut self, os: u64, ev: lykill::KeyEvent) -> Option<Changed> {
        use lykill::{KeyCode, Named};
        if self.debugger.is_none() || ev.key != KeyCode::Named(Named::Enter) {
            return None;
        }
        let docs = self.docs.docs();
        let block = docs.focused(os)?;
        let id = match docs.tag(block)? {
            "debug-watch" => "debug.watch-add",
            "debug-eval" => "debug.evaluate",
            _ => return None,
        };
        let done = self.debug_command(os, id);
        Some(done.unwrap_or_else(|e| self.command_failed_in(os, id, &e)))
    }

    /// The breakpoint change OP of the file PATH.
    fn debug_breakpoint(&mut self, op: Value) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        let params = d.params(json!({ "op": op }));
        ask!(
            self,
            Value,
            "debug/breakpoints",
            params,
            DEADLINE,
            DebugMsg::Done
        );
    }

    fn debug_control(&mut self, op: &str) -> villa::Result<()> {
        let session = self.debug_session()?;
        let params = json!({ "session": session, "op": op });
        ask!(
            self,
            Value,
            "debug/control",
            params,
            DEADLINE,
            DebugMsg::Done
        );
        Ok(())
    }

    fn debug_session(&self) -> villa::Result<String> {
        let session = self.debugger.as_ref().and_then(|d| d.data.session());
        session
            .map(|s| s.id.clone())
            .ok_or_else(|| villa::Error::invalid("No debug session runs."))
    }

    /// The file and the line (1-based) of the caret in window OS.
    fn debug_caret(&mut self, os: u64) -> villa::Result<(String, u32)> {
        let none = || villa::Error::invalid("No file is open.");
        let (tab, view) = self.shown_view(os).ok_or_else(none)?;
        let path = self.path_of_tab(tab).ok_or_else(none)?;
        let (line, _) = self.docs.documents().view_cursor(view).unwrap_or((0, 0));
        let line = u32::try_from(line + 1).unwrap_or(1);
        Ok((path_text::encode(&path), line))
    }

    /// Start the configuration ID, else the one started last, else the first.
    fn debug_start(&mut self, os: u64, id: Option<String>) -> villa::Result<()> {
        let caret = self.debug_caret(os).ok();
        let Some(d) = self.debugger.as_mut() else {
            return Ok(());
        };
        let id = id
            .or_else(|| d.data.configs.first().map(|c| c.id.clone()))
            .ok_or_else(|| villa::Error::invalid("This project has no configuration to run."))?;
        d.error = String::new();
        d.data.console.clear();
        let mut params = d.params(json!({ "config": id }));
        if let Some((file, line)) = caret {
            params["file"] = json!(file);
            params["line"] = json!(line);
        }
        ask!(
            self,
            DebugStarted,
            "debug/start",
            params,
            START,
            DebugMsg::Started
        );
        Ok(())
    }

    /// A command of the view with no row: from the palette, a key or the head's buttons.
    pub(crate) fn debug_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        if self.debugger.is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is nothing to debug.",
            ));
        }
        match id {
            "debug.focus" => {
                self.show_left(os, DOC, "Run and Debug")?;
                self.docs.documents().want_list(os, DOC);
                self.debug_read();
            }
            "debug.start" => self.debug_start(os, None)?,
            "debug.continue" => self.debug_control("continue")?,
            "debug.pause" => self.debug_control("pause")?,
            "debug.step-over" => self.debug_control("next")?,
            "debug.step-in" => self.debug_control("step-in")?,
            "debug.step-out" => self.debug_control("step-out")?,
            "debug.stop" => self.debug_control("stop")?,
            "debug.restart" => self.debug_control("restart")?,
            "debug.toggle-breakpoint" => {
                let (path, line) = self.debug_caret(os)?;
                let held = self.debugger.as_ref().and_then(|d| {
                    let list = d.data.breakpoints.get(&path)?;
                    list.iter().find(|p| p.line == line).map(|p| p.id)
                });
                self.debug_breakpoint(match held {
                    Some(id) => json!({ "op": "remove", "id": id }),
                    None => json!({ "op": "add", "path": path, "line": line }),
                });
            }
            "debug.run-to-cursor" => {
                let session = self.debug_session()?;
                let (path, line) = self.debug_caret(os)?;
                let params = json!({ "session": session, "path": path, "line": line });
                ask!(
                    self,
                    Value,
                    "debug/run-to-cursor",
                    params,
                    DEADLINE,
                    DebugMsg::Done
                );
            }
            "debug.watch-add" => {
                let Some(d) = self.debugger.as_ref() else {
                    return Ok(Changed::Nothing);
                };
                let (field, expr) = (d.watch, self.engine.peek(d.watch));
                if expr.trim().is_empty() {
                    return Err(villa::Error::invalid("Type an expression first."));
                }
                let params = d.params(json!({ "op": "add", "expr": expr }));
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                ask!(
                    self,
                    DebugWatchList,
                    "debug/watch",
                    params,
                    DEADLINE,
                    DebugMsg::Watches
                );
            }
            "debug.evaluate" => {
                let session = self.debug_session()?;
                let Some(d) = self.debugger.as_ref() else {
                    return Ok(Changed::Nothing);
                };
                let (field, expr) = (d.eval, self.engine.peek(d.eval));
                if expr.trim().is_empty() {
                    return Ok(Changed::Nothing);
                }
                let params = json!({ "session": session, "expr": expr, "context": "repl" });
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                ask!(
                    self,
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
            }
            _ => return Ok(Changed::Nothing),
        }
        self.sync_debugger();
        Ok(self.all_dirty())
    }

    /// A press on a row or a button of the view.
    pub(crate) fn debug_press(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        // the row under the press, made again from what the view holds
        let row = arg.and_then(|a| {
            let d = self.debugger.as_ref()?;
            let id = d.shown.iter().find(|(_, o)| o.erase() == a)?.0;
            rows::plan(&d.data).into_iter().find(|r| r.id == id)
        });
        let done = match (id, row) {
            ("debug.open-row", Some(row)) => self.debug_open_row(os, row),
            ("debug.remove-row", Some(row)) => self.debug_remove_row(row),
            _ => self.debug_command(os, id),
        };
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    fn debug_remove_row(&mut self, row: Row) -> villa::Result<Changed> {
        match row.kind.as_str() {
            "watch" => {
                if let Some(d) = self.debugger.as_ref() {
                    let params = d.params(json!({ "op": "remove", "index": row.num }));
                    ask!(
                        self,
                        DebugWatchList,
                        "debug/watch",
                        params,
                        DEADLINE,
                        DebugMsg::Watches
                    );
                }
            }
            "bp" => self.debug_breakpoint(json!({ "op": "remove", "id": row.num })),
            _ => {}
        }
        Ok(Changed::Nothing)
    }

    fn debug_open_row(&mut self, os: u64, row: Row) -> villa::Result<Changed> {
        let Some(d) = self.debugger.as_mut() else {
            return Ok(Changed::Nothing);
        };
        match row.kind.as_str() {
            "section" => {
                if !d.data.folded.remove(&row.path) {
                    d.data.folded.insert(row.path);
                }
            }
            "config" => self.debug_start(os, Some(row.path))?,
            "scope" if row.open => {
                d.data.folded.insert(row.path);
                d.data.open.remove(&row.num);
            }
            "var" if row.open => {
                d.data.open.remove(&row.num);
            }
            "scope" | "var" if row.more => {
                d.data.folded.remove(&row.path);
                d.data.open.insert(row.num);
                if !d.data.children.contains_key(&row.num)
                    && let Some((session, epoch)) = d.at.clone()
                {
                    let reference = row.num;
                    let params =
                        json!({ "session": session, "epoch": epoch, "reference": reference });
                    ask!(
                        self,
                        DebugChildList,
                        "debug/children",
                        params,
                        DEADLINE,
                        move |got| DebugMsg::Children { reference, got }
                    );
                }
            }
            "frame" => {
                let session = self.debug_session()?;
                let params = json!({ "session": session, "frame": row.num });
                ask!(
                    self,
                    Value,
                    "debug/select",
                    params,
                    DEADLINE,
                    DebugMsg::Done
                );
                if !row.path.is_empty() {
                    let file = path_text::decode(&row.path);
                    self.debug_go(os, file.as_ref(), row.line)?;
                }
            }
            "bp" => {
                let file = path_text::decode(&row.path);
                self.debug_go(os, file.as_ref(), row.line)?;
            }
            _ => {}
        }
        self.sync_debugger();
        Ok(self.all_dirty())
    }
}

fn set_points(data: &mut Data, path: &str, points: Vec<Point>) {
    if points.is_empty() {
        data.breakpoints.remove(path);
    } else {
        data.breakpoints.insert(path.to_owned(), points);
    }
}

macro_rules! debug_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            handler: |_cx, _args| Ok(json!({})),
        }
    };
    (key $id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({})),
        }
    };
}

debug_command!(
    "debug.focus",
    "Run and Debug",
    "Show Run and Debug in the left dock."
);
debug_command!(
    "debug.start",
    "Debug: start",
    "Start the project's first run configuration."
);
debug_command!(
    "debug.continue",
    "Debug: continue",
    "Let the stopped program run."
);
debug_command!(
    "debug.pause",
    "Debug: pause",
    "Stop the running program where it is."
);
debug_command!("debug.step-over", "Debug: step over", "Run the next line.");
debug_command!(
    "debug.step-in",
    "Debug: step into",
    "Step into the call on this line."
);
debug_command!(
    "debug.step-out",
    "Debug: step out",
    "Run until this function returns."
);
debug_command!("debug.stop", "Debug: stop", "End the debug session.");
debug_command!(
    "debug.restart",
    "Debug: restart",
    "Start the session again."
);
debug_command!(
    "debug.toggle-breakpoint",
    "Debug: toggle breakpoint",
    "Set or remove a breakpoint on the caret's line."
);
debug_command!(
    "debug.run-to-cursor",
    "Debug: run to cursor",
    "Run until the caret's line."
);
debug_command!(key "debug.watch-add", "Debug: add watch", "Add the typed expression to the watches.");
debug_command!(key "debug.evaluate", "Debug: evaluate", "Evaluate the typed expression.");
debug_command!(key "debug.open-row", "Debug: open row", "Open the row of Run and Debug.");
debug_command!(key "debug.remove-row", "Debug: remove row", "Remove the watch or the breakpoint.");
