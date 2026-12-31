//! Run and Debug: the view of the left dock over the debug sessions of the open project
//! (docs/guide/debugging.md). The hub owns the sessions and the breakpoints. This module holds what it answered, one
//! writer ([`App::debug_told`]), and makes the rows of it. It asks again when the hub's event says that a session or
//! a file's breakpoints changed.

mod inline;
mod marks;
mod page;
mod rows;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runstav::methods::debug::{
    DebugChildList, DebugConfigList, DebugConsoleLines, DebugEvaluated, DebugProcessList,
    DebugStarted, DebugStateList, DebugWatchList,
};
use runstav::methods::debug_runs::{DebugRunView, DebugRuns};
use runstav::path_text;
use serde_json::{Value, json};
use tafl::{List, Obj, Origin, State};

use crate::frame::{App, Changed};
use crate::link::Msg;

use rows::{Ask, Data, Need, Point, Row};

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

// after `ask!`, which it uses
pub(crate) mod code;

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
    /// What the process picker offers.
    Processes(Result<DebugProcessList, Why>),
    /// The recorded runs.
    Runs(Result<DebugRuns, Why>),
    /// The stops of the run RUN.
    RunStops {
        run: String,
        got: Result<DebugRunView, Why>,
    },
    /// An adapter was installed.
    Installed(Result<String, Why>),
    /// The folder is trusted now.
    Trusted(Result<Value, Why>),
    /// The lines of the memory or machine code page.
    Code {
        place: code::Place,
        got: Result<Vec<String>, Why>,
    },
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
        /// The breakpoint whose condition and message are typed (`file, line N`); empty: none.
        pub editing: String,
        /// What a start asks now: `trust`, `text`, `pick`, `process` or `secret`; empty: nothing.
        pub ask: String,
        pub ask_title: String,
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
    condition: State<String>,
    log: State<String>,
    hit: State<String>,
    function: State<String>,
    answer: State<String>,
    /// The start that was sent last: what its answers are added to.
    pending: Option<Value>,
    /// The breakpoint that is edited: its id and its words.
    editing: Option<(i64, String)>,
    list: List<Row>,
    shown: Vec<(u64, Obj<Row>)>,
    /// The breakpoints that the last list of their file said no program has taken.
    unbound: std::collections::HashSet<u64>,
    configs: Configs,
}

/// Where the read of the project's configurations is. It is read when Run and Debug shows or a start needs it, not at
/// each change of the root.
enum Configs {
    Unread,
    /// Asked for. `start` is the window whose start waits for the answer.
    Reading {
        start: Option<u64>,
    },
    Read,
}

impl Debugger {
    fn params(&self, mut more: Value) -> Value {
        more["root"] = Value::String(path_text::encode(&self.root));
        more
    }

    fn head_now(&self) -> Head {
        let (ask, ask_title) = match self.data.asking.as_ref().and_then(Ask::now) {
            Some(Need::Trust) => (
                "trust",
                "Trust this folder? Its run configurations start programs of this folder with your rights."
                    .to_owned(),
            ),
            Some(Need::Input {
                password: true,
                title,
                ..
            }) => (
                "secret",
                format!("{title}: drgnx has no hidden field yet, so it does not ask for a password."),
            ),
            Some(Need::Input { options, title, .. }) if !options.is_empty() => {
                ("pick", title.clone())
            }
            Some(Need::Input { title, .. }) => ("text", title.clone()),
            Some(Need::Process) => ("process", "Pick the process to attach to.".to_owned()),
            None => ("", String::new()),
        };
        Head {
            ask: ask.to_owned(),
            ask_title,
            state: self
                .data
                .session()
                .map(|s| s.state.clone())
                .unwrap_or_default(),
            error: self.error.clone(),
            editing: self
                .editing
                .as_ref()
                .map(|(_, words)| words.clone())
                .unwrap_or_default(),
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
                condition: b["condition"].as_str().unwrap_or_default().to_owned(),
                log: b["log"].as_str().unwrap_or_default().to_owned(),
                hit: b["hit"].as_str().unwrap_or_default().to_owned(),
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
        let condition = e.durable(slab, String::new());
        let log = e.durable(slab, String::new());
        let hit = e.durable(slab, String::new());
        let function = e.durable(slab, String::new());
        let answer = e.durable(slab, String::new());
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
            condition,
            log,
            hit,
            function,
            answer,
            pending: None,
            editing: None,
            list,
            shown: Vec::new(),
            unbound: std::collections::HashSet::new(),
            configs: Configs::Unread,
        }));
        self.install_debugger();
        // the breakpoints and the sessions: the gutter and the keys need them with the view closed
        self.debug_state();
        self.sync_debugger();
    }

    /// The view's document, presentations and commands are in the documents.
    pub(crate) fn install_debugger(&mut self) {
        if let Some(d) = &self.debugger {
            let fields = page::Fields {
                watch: d.watch,
                eval: d.eval,
                condition: d.condition,
                log: d.log,
                hit: d.hit,
                function: d.function,
                answer: d.answer,
            };
            page::install(self.docs.documents(), d.head, d.list, fields);
        }
    }

    /// Run and Debug shows and its configurations were never asked for: they are read.
    pub(crate) fn sync_debug_reads(&mut self) {
        let unread = self
            .debugger
            .as_ref()
            .is_some_and(|d| matches!(d.configs, Configs::Unread));
        let shown = |os: &u64| self.views.left_view(*os) == Some(self.side_doc(*os, DOC));
        if unread && self.wins.keys().any(shown) {
            self.debug_read();
        }
    }

    /// Read the configurations and the sessions of the project.
    pub(crate) fn debug_read(&mut self) {
        // the defaults are those of the language of the file that is open
        let file = self
            .wins
            .keys()
            .next()
            .copied()
            .and_then(|os| self.debug_file(os));
        let Some(d) = self.debugger.as_mut() else {
            return;
        };
        if matches!(d.configs, Configs::Unread) {
            d.configs = Configs::Reading { start: None };
        }
        let mut params = d.params(json!({}));
        if let Some((file, language)) = file {
            params["file"] = json!(file);
            params["language"] = json!(language);
        }
        ask!(
            self,
            DebugConfigList,
            "debug/configs",
            params,
            DEADLINE,
            DebugMsg::Configs
        );
        self.debug_state();
        self.debug_runs();
    }

    fn debug_runs(&mut self) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        let params = d.params(json!({}));
        ask!(
            self,
            DebugRuns,
            "debug/runs/list",
            params,
            DEADLINE,
            DebugMsg::Runs
        );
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
        if let DebugMsg::Code { place, got } = told {
            return self.code_told(place, got);
        }
        let Some(d) = self.debugger.as_mut() else {
            return false;
        };
        // a change that has no file: the lists of the project are read again
        let mut reread = false;
        // trust is the only thing a start waited for: it goes again
        let mut again = false;
        // a start asks for something
        let mut asks = false;
        // the configurations changed
        let mut read_again = false;
        // a start that waited for the configurations
        let mut start_at = None;
        match told {
            DebugMsg::Configs(Ok(list)) => {
                d.data.configs.clone_from(&list.configs);
                if let Configs::Reading { start } = d.configs {
                    start_at = start;
                }
                d.configs = Configs::Read;
            }
            // the next look or start asks again
            DebugMsg::Configs(Err(e)) => {
                d.configs = Configs::Unread;
                d.error.clone_from(&e.1);
            }
            DebugMsg::State(Ok(state)) => {
                d.data.sessions.clone_from(&state.sessions);
                d.data.watches.clone_from(&state.watches);
                d.data.functions.clone_from(&state.functions);
                d.data.filters.clone_from(&state.filters);
                d.data.breakpoints = state
                    .breakpoints
                    .iter()
                    .map(|f| {
                        let points = f.points.iter().map(|p| Point {
                            id: p.id,
                            line: p.line,
                            enabled: p.enabled,
                            condition: p.condition.clone().unwrap_or_default(),
                            log: p.log.clone().unwrap_or_default(),
                            hit: p.hit.clone().unwrap_or_default(),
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
                let needs = started.needs.as_ref().map(rows::needs).unwrap_or_default();
                asks = !needs.is_empty();
                d.data.asking = asks.then(|| Ask {
                    needs,
                    ..Ask::default()
                });
            }
            DebugMsg::Processes(Ok(list)) => {
                if let Some(ask) = d.data.asking.as_mut() {
                    ask.processes.clone_from(&list.processes);
                }
            }
            DebugMsg::Trusted(Ok(_)) => again = true,
            DebugMsg::Runs(Ok(list)) => d.data.runs.clone_from(&list.runs),
            DebugMsg::RunStops { run, got: Ok(view) } => {
                d.data.run_stops = Some((run.clone(), view.stops.clone()));
            }
            DebugMsg::Installed(Ok(said)) => {
                d.data.say(said.clone());
                read_again = true;
            }
            DebugMsg::Done(Ok(answer)) => {
                // a change of a breakpoint answers the file's list
                match answer["path"].as_str() {
                    Some(path) => {
                        marks::note_bound(&mut d.unbound, &answer["breakpoints"]);
                        set_points(&mut d.data, path, points(&answer["breakpoints"]));
                    }
                    None => reread = answer.get("breakpoints").is_some(),
                }
            }
            DebugMsg::Code { .. } => {}
            DebugMsg::Event { event, data } => return self.debug_event(event, data),
            DebugMsg::State(Err(e))
            | DebugMsg::Started(Err(e))
            | DebugMsg::Done(Err(e))
            | DebugMsg::Watches(Err(e))
            | DebugMsg::Children { got: Err(e), .. }
            | DebugMsg::Processes(Err(e))
            | DebugMsg::Trusted(Err(e))
            | DebugMsg::Installed(Err(e))
            | DebugMsg::Runs(Err(e))
            | DebugMsg::RunStops { got: Err(e), .. }
            | DebugMsg::Console(Err(e)) => d.error.clone_from(&e.1),
        }
        if asks {
            self.debug_asks();
        }
        if again {
            self.debug_send_start();
        }
        if reread {
            self.debug_state();
        }
        if read_again {
            self.debug_read();
        }
        if let Some(os) = start_at
            && let Err(e) = self.debug_start(os, None)
            && let Some(d) = self.debugger.as_mut()
        {
            d.error = e.to_string();
        }
        self.sync_debugger();
        true
    }

    fn debug_event(&mut self, event: &str, data: &Value) -> bool {
        // a program or a task of a session runs in a terminal of the hub: it shows in a tab
        if event == "debug-terminal" {
            let (Some(term), Some(os)) = (data["term"].as_str(), self.wins.keys().next().copied())
            else {
                return false;
            };
            return self.term_told(&crate::terminal::TermMsg::Opened {
                os,
                got: Arc::new(Ok(json!({ "id": term }))),
            });
        }
        let Some(d) = self.debugger.as_mut() else {
            return false;
        };
        match event {
            "debug-state" => self.debug_state(),
            "debug-ended" => {
                self.debug_state();
                self.debug_runs();
            }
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
                    marks::note_bound(&mut d.unbound, &data["breakpoints"]);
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
            "debug-function" => "debug.function-add",
            "debug-answer" => "debug.ask-ok",
            "debug-condition" | "debug-hit" | "debug-log" => "debug.bp-save",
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

    /// Whether a debug session of the project runs.
    pub(crate) fn debugging(&self) -> bool {
        let d = self.debugger.as_ref();
        d.is_some_and(|d| d.data.session().is_some())
    }

    fn debug_session(&self) -> villa::Result<String> {
        let session = self.debugger.as_ref().and_then(|d| d.data.session());
        session
            .map(|s| s.id.clone())
            .ok_or_else(|| villa::Error::invalid("No debug session runs."))
    }

    /// The file that window OS shows, and its language.
    fn debug_file(&mut self, os: u64) -> Option<(String, String)> {
        let (tab, _) = self.shown_view(os)?;
        let path = self.path_of_tab(tab)?;
        let doc = self.doc_of_tab(tab)?;
        let language = self.docs.docs().text_doc(doc, |d| d.language.0.clone());
        Some((path_text::encode(&path), language.ok()?))
    }

    /// The adapter of ROW's configuration is installed; the configurations are read again then.
    fn debug_install(&mut self, row: Row) -> villa::Result<Changed> {
        let params = json!({ "adapter": row.memory });
        ask!(
            self,
            String,
            "debug/install",
            params,
            START,
            DebugMsg::Installed
        );
        if let Some(d) = self.debugger.as_mut() {
            d.error = String::new();
            d.data
                .say(format!("Installing the adapter for {}.", row.name));
        }
        self.sync_debugger();
        Ok(self.all_dirty())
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
        let language = self.debug_file(os).map(|(_, l)| l);
        let Some(d) = self.debugger.as_mut() else {
            return Ok(());
        };
        if id.is_none() && !matches!(d.configs, Configs::Read) {
            d.configs = Configs::Reading { start: Some(os) };
            self.debug_read();
            return Ok(());
        }
        let id = id
            .or_else(|| d.data.configs.first().map(|c| c.id.clone()))
            .ok_or_else(|| villa::Error::invalid("This project has no configuration to run."))?;
        d.error = String::new();
        d.data.console.clear();
        d.data.asking = None;
        // the editor has tabs: the tasks of the start run in terminals it shows
        let mut params = d.params(json!({ "config": id, "terminal": true }));
        if let Some((file, line)) = caret {
            params["file"] = json!(file);
            params["line"] = json!(line);
        }
        if let Some(language) = language {
            params["language"] = json!(language);
        }
        d.pending = Some(params);
        self.debug_send_start();
        Ok(())
    }

    /// The start that waits goes to the hub, with the answers it has.
    fn debug_send_start(&mut self) {
        let Some(d) = self.debugger.as_mut() else {
            return;
        };
        let Some(mut params) = d.pending.clone() else {
            return;
        };
        if let Some(ask) = d.data.asking.take() {
            // the answers of an earlier round stay: the hub asks only for what it lacks
            let mut inputs = params["inputs"].as_array().cloned().unwrap_or_default();
            inputs.extend(
                ask.answers
                    .iter()
                    .map(|(id, value)| json!({ "id": id, "value": value })),
            );
            params["inputs"] = Value::Array(inputs);
            d.pending = Some(params.clone());
        }
        ask!(
            self,
            DebugStarted,
            "debug/start",
            params,
            START,
            DebugMsg::Started
        );
    }

    /// The need that is asked now is prepared: its field is filled, the processes are read.
    fn debug_asks(&mut self) {
        let Some(d) = self.debugger.as_ref() else {
            return;
        };
        match d.data.asking.as_ref().and_then(Ask::now) {
            Some(Need::Process) => {
                let params = json!({});
                ask!(
                    self,
                    DebugProcessList,
                    "debug/processes",
                    params,
                    DEADLINE,
                    DebugMsg::Processes
                );
            }
            Some(Need::Input { default, .. }) => {
                let (field, words) = (d.answer, default.clone());
                self.engine.write(Origin::Model, |w| field.set(w, words));
            }
            Some(Need::Trust) | None => {}
        }
    }

    /// VALUE answers the need that is asked now.
    fn debug_answer(&mut self, value: String) {
        let Some(ask) = self.debugger.as_mut().and_then(|d| d.data.asking.as_mut()) else {
            return;
        };
        if ask.answer(value) {
            self.debug_send_start();
        } else {
            self.debug_asks();
        }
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
                self.go_to_view(os, DOC, true)?;
            }
            "debug.start" => self.debug_start(os, None)?,
            // F5 starts the program when none is debugged
            "debug.continue" if !self.debugging() => self.debug_start(os, None)?,
            "debug.continue" => self.debug_control("continue")?,
            "debug.pause" => self.debug_control("pause")?,
            "debug.step-over" => self.debug_control("next")?,
            "debug.step-in" => self.debug_control("step-in")?,
            "debug.step-out" => self.debug_control("step-out")?,
            "debug.stop" => self.debug_control("stop")?,
            "debug.restart" => self.debug_control("restart")?,
            "debug.toggle-breakpoint" => {
                let (path, line) = self.debug_caret(os)?;
                self.toggle_breakpoint(Path::new(&path_text::decode(&path)), line);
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
            "debug.bp-save" => {
                let Some(d) = self.debugger.as_mut() else {
                    return Ok(Changed::Nothing);
                };
                let Some((id, _)) = d.editing.take() else {
                    return Ok(Changed::Nothing);
                };
                let (condition, hit, log) = (d.condition, d.hit, d.log);
                let op = json!({
                    "op": "edit",
                    "id": id,
                    "condition": self.engine.peek(condition),
                    "hit": self.engine.peek(hit),
                    "log": self.engine.peek(log),
                });
                self.debug_breakpoint(op);
                // the list comes back with the new words
                self.debug_state();
            }
            "debug.bp-cancel" => {
                if let Some(d) = self.debugger.as_mut() {
                    d.editing = None;
                }
            }
            "debug.function-add" => {
                let Some(d) = self.debugger.as_ref() else {
                    return Ok(Changed::Nothing);
                };
                let (field, name) = (d.function, self.engine.peek(d.function));
                if name.trim().is_empty() {
                    return Err(villa::Error::invalid("Type a function's name first."));
                }
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                self.debug_breakpoint(json!({ "op": "add-function", "name": name.trim() }));
            }
            "debug.trust" => {
                let Some(d) = self.debugger.as_ref() else {
                    return Ok(Changed::Nothing);
                };
                let params = json!({ "path": path_text::encode(&d.root), "trusted": true });
                ask!(
                    self,
                    Value,
                    "agents/trust-folder",
                    params,
                    DEADLINE,
                    DebugMsg::Trusted
                );
            }
            "debug.ask-ok" => {
                let Some(d) = self.debugger.as_ref() else {
                    return Ok(Changed::Nothing);
                };
                let (field, words) = (d.answer, self.engine.peek(d.answer));
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                self.debug_answer(words);
            }
            "debug.ask-cancel" => {
                if let Some(d) = self.debugger.as_mut() {
                    d.data.asking = None;
                    d.pending = None;
                }
            }
            "debug.code-earlier" => self.move_code(-1),
            "debug.code-later" => self.move_code(1),
            "debug.code-again" => self.move_code(0),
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
            ("debug.edit-row", Some(row)) => self.debug_edit_row(row),
            ("debug.heap-row", Some(row)) => self.debug_graph_row(os, row),
            ("debug.pin-row", Some(row)) => self.debug_pin(row),
            ("debug.install-row", Some(row)) => self.debug_install(row),
            ("debug.memory-row", Some(row)) => self.debug_code_row(os, row, true),
            ("debug.code-row", Some(row)) => self.debug_code_row(os, row, false),
            _ => self.debug_command(os, id),
        };
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The objects that ROW's local, or the locals of its scope, reach, in the page.
    fn debug_graph_row(&mut self, os: u64, row: Row) -> villa::Result<Changed> {
        let session = self.debug_session()?;
        let locals = row.kind == "scope";
        let place = code::Place {
            what: code::What::Graph,
            session,
            reference: if locals {
                String::new()
            } else {
                row.name.clone()
            },
            of: row.name,
            offset: 0,
        };
        self.open_code(os, place)?;
        Ok(self.all_dirty())
    }

    /// The run of ROW is kept past its time, or not any more.
    fn debug_pin(&mut self, row: Row) -> villa::Result<Changed> {
        let params = json!({ "run": row.path, "pinned": !row.current });
        ask!(
            self,
            Value,
            "debug/run/pin",
            params,
            DEADLINE,
            DebugMsg::Done
        );
        // the hub does the calls of one connection in their order: the list has the change
        self.debug_runs();
        Ok(Changed::Nothing)
    }

    /// The memory (MEMORY) or the machine code that ROW stands at, in the page.
    fn debug_code_row(&mut self, os: u64, row: Row, memory: bool) -> villa::Result<Changed> {
        let session = self.debug_session()?;
        let place = code::Place {
            what: if memory {
                code::What::Memory
            } else {
                code::What::Instructions
            },
            session,
            reference: row.memory,
            of: row.name,
            offset: 0,
        };
        self.open_code(os, place)?;
        Ok(self.all_dirty())
    }

    /// The fields of ROW's breakpoint stand under the list, filled with what it has.
    fn debug_edit_row(&mut self, row: Row) -> villa::Result<Changed> {
        let Some(d) = self.debugger.as_mut() else {
            return Ok(Changed::Nothing);
        };
        let held = d.data.breakpoints.get(&row.path).and_then(|list| {
            let id = u64::try_from(row.num).ok()?;
            list.iter().find(|p| p.id == id)
        });
        let Some(point) = held else {
            return Ok(Changed::Nothing);
        };
        let (condition, log) = (point.condition.clone(), point.log.clone());
        let hit = point.hit.clone();
        d.editing = Some((row.num, format!("{}, line {}", row.name, row.line)));
        let (held_condition, held_log, held_hit) = (d.condition, d.log, d.hit);
        self.engine.write(Origin::Model, |w| {
            held_hit.set(w, hit);
            held_condition.set(w, condition);
            held_log.set(w, log);
        });
        self.sync_debugger();
        Ok(self.all_dirty())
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
            "fn" => {
                self.debug_breakpoint(json!({ "op": "remove-function", "name": row.name }));
            }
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
            "filter" => {
                let op = usize::try_from(row.num)
                    .ok()
                    .and_then(|i| d.data.filters.get(i))
                    .map(|f| {
                        json!({
                            "op": "filter",
                            "adapter": f.adapter,
                            "name": f.filter,
                            "enabled": !f.on,
                        })
                    });
                if let Some(op) = op {
                    // the answer names no file: the lists are read again when it comes
                    self.debug_breakpoint(op);
                }
            }
            "choice" | "process" => self.debug_answer(row.path),
            "run" if row.open => d.data.run_stops = None,
            "run" => {
                let run = row.path;
                let params = json!({ "run": run });
                ask!(
                    self,
                    DebugRunView,
                    "debug/run/get",
                    params,
                    DEADLINE,
                    move |got| DebugMsg::RunStops { run, got }
                );
            }
            "stop" => {
                let place = code::Place {
                    what: code::What::Past,
                    session: row.path,
                    reference: String::new(),
                    of: format!("{} at {}", row.name, row.value),
                    offset: row.num,
                };
                self.open_code(os, place)?;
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
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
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
    key
    "debug.edit-row",
    "Edit the breakpoint",
    "Type the condition or the log message of the breakpoint of the row."
);
debug_command!(
    key
    "debug.bp-save",
    "Set",
    "Take the typed condition and log message."
);
debug_command!(
    key
    "debug.bp-cancel",
    "Cancel",
    "Leave the breakpoint as it was."
);
debug_command!(
    key
    "debug.function-add",
    "Debug: break on a function",
    "Stop where the typed function is called."
);
debug_command!(
    key
    "debug.trust",
    "Trust the folder",
    "Let the run configurations of this folder start its programs."
);
debug_command!(key "debug.ask-ok", "Start", "Take the typed answer.");
debug_command!(key "debug.ask-cancel", "Cancel", "Do not start.");
debug_command!(key "debug.heap-row", "Debug: object graph", "Show what the value reaches.");
debug_command!(key "debug.pin-row", "Debug: keep the run", "Keep the recorded run, or not.");
debug_command!(key "debug.install-row", "Debug: install the adapter", "Install what the configuration needs.");
debug_command!(key "debug.memory-row", "Debug: memory", "Read the memory where the variable is.");
debug_command!(key "debug.code-row", "Debug: machine code", "Read the machine code where the frame stands.");
debug_command!(key "debug.code-earlier", "Earlier", "Show the screen before.");
debug_command!(key "debug.code-later", "Later", "Show the screen after.");
debug_command!(key "debug.code-again", "Read again", "Read the shown place again.");
debug_command!(
    "debug.focus",
    "Run and Debug",
    "Show Run and Debug in the left dock.",
    bod::Group::at(bod::Menu::View, 1, 3)
);
debug_command!(
    "debug.start",
    "Debug: start",
    "Start the project's first run configuration.",
    bod::Group::at(bod::Menu::Run, 1, 1).short("Start")
);
debug_command!(
    "debug.continue",
    "Debug: continue",
    "Let the stopped program run.",
    bod::Group::at(bod::Menu::Run, 1, 2).short("Continue")
);
debug_command!(
    "debug.pause",
    "Debug: pause",
    "Stop the running program where it is.",
    bod::Group::at(bod::Menu::Run, 1, 3).short("Pause")
);
debug_command!(
    "debug.step-over",
    "Debug: step over",
    "Run the next line.",
    bod::Group::at(bod::Menu::Run, 2, 1).short("Step over")
);
debug_command!(
    "debug.step-in",
    "Debug: step into",
    "Step into the call on this line.",
    bod::Group::at(bod::Menu::Run, 2, 2).short("Step into")
);
debug_command!(
    "debug.step-out",
    "Debug: step out",
    "Run until this function returns.",
    bod::Group::at(bod::Menu::Run, 2, 3).short("Step out")
);
debug_command!(
    "debug.stop",
    "Debug: stop",
    "End the debug session.",
    bod::Group::at(bod::Menu::Run, 1, 4).short("Stop")
);
debug_command!(
    "debug.restart",
    "Debug: restart",
    "Start the session again.",
    bod::Group::at(bod::Menu::Run, 1, 5).short("Restart")
);
debug_command!(
    "debug.toggle-breakpoint",
    "Debug: toggle breakpoint",
    "Set or remove a breakpoint on the caret's line.",
    bod::Group::at(bod::Menu::Run, 3, 1).short("Set or remove a breakpoint")
);
debug_command!(
    "debug.run-to-cursor",
    "Debug: run to cursor",
    "Run until the caret's line.",
    bod::Group::at(bod::Menu::Run, 2, 4).short("Run to the cursor")
);
debug_command!(key "debug.watch-add", "Debug: add watch", "Add the typed expression to the watches.");
debug_command!(key "debug.evaluate", "Debug: evaluate", "Evaluate the typed expression.");
debug_command!(key "debug.open-row", "Debug: open row", "Open the row of Run and Debug.");
debug_command!(key "debug.remove-row", "Debug: remove row", "Remove the watch or the breakpoint.");
