//! Run and Debug: the view of the left dock over the debug sessions of the open project
//! (docs/guide/debugging.md). The hub owns the sessions and the breakpoints. This module holds what it answered, one
//! writer ([`App::debug_told`]), and makes the rows of it. It asks again when the hub's event says that a session or
//! a file's breakpoints changed.

mod filter;
mod follow;
mod graph;
mod inline;
mod marks;
mod page;
mod rows;
mod scene;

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
use crate::project::Project;
use crate::side::{FIRST, SideView};

use rows::{Ask, Data, DebugRow, Need, Point};

pub(crate) const DOC: &str = "run-debug";
/// The tag of the list of the view.
const LIST: &str = "debug-list";

/// Whether O is a row of the view.
pub(crate) fn is_row(o: tafl::AnyObj) -> bool {
    o.downcast::<DebugRow>().is_some()
}

/// The commands that the menu of ROW offers, with the words of each.
fn menu_of(row: &DebugRow) -> Vec<(&'static str, &'static str)> {
    let memory = !row.memory.is_empty();
    let mut acts = Vec::new();
    match row.kind.as_str() {
        "var" => {
            acts.extend([
                ("debug.copy-row", "Copy value"),
                ("debug.copy-expression-row", "Copy expression"),
                ("debug.set-row", "Set value\u{2026}"),
                ("debug.watch-row", "Add to Watch"),
                ("debug.watch-change-row", "Break when this value changes"),
            ]);
            if row.depth == 1 && row.more {
                acts.push(("debug.heap-row", "Object graph"));
            }
            if memory {
                acts.push(("debug.memory-row", "Read its memory"));
                acts.push(("debug.write-row", "Write to its memory\u{2026}"));
            }
        }
        "scope" => acts.push(("debug.heap-row", "Object graph")),
        "watch" => acts.extend([
            ("debug.copy-row", "Copy value"),
            ("debug.edit-watch-row", "Change the watch\u{2026}"),
            ("debug.watch-up-row", "Move up"),
            ("debug.watch-down-row", "Move down"),
            ("debug.remove-row", "Remove the watch"),
        ]),
        "exception" => acts.push(("debug.copy-row", "Copy the type and the message")),
        "bp" => acts.extend([
            ("debug.edit-row", "Condition or log message\u{2026}"),
            ("debug.enable-row", "Turn off or on"),
            ("debug.remove-row", "Remove the breakpoint"),
        ]),
        "fn" => acts.extend([
            ("debug.edit-row", "Condition\u{2026}"),
            ("debug.remove-row", "Remove the breakpoint"),
        ]),
        "ibp" | "data" => acts.push(("debug.remove-row", "Remove the breakpoint")),
        "probe" => acts.extend([
            ("debug.enable-row", "Turn off or on"),
            ("debug.remove-row", "Remove the probe"),
        ]),
        "frame" if memory => acts.push(("debug.code-row", "Machine code")),
        "run" => acts.push(("debug.pin-row", "Keep or let go")),
        _ => {}
    }
    acts
}

/// A read or a control of a session.
const DEADLINE: Duration = Duration::from_secs(60);
/// A start runs the configuration's tasks first: a build may take long.
const START: Duration = Duration::from_secs(1800);

/// Why a call failed: the kind and the words of the error.
pub(crate) type Why = (villa::Kind, String);

fn why(e: villa::Error) -> Why {
    (e.kind(), e.message().to_owned())
}

/// Ask the hub METHOD with PARAMS for a TY; its answer comes back to [`App::debug_told`] of the project at ROOT as
/// WRAP says.
macro_rules! ask {
    ($app:expr, $root:expr, $ty:ty, $method:expr, $params:expr, $deadline:expr, $wrap:expr) => {
        if let Some(link) = $app.link.as_ref() {
            let call = link.hub().call::<_, $ty>($method, &$params, $deadline);
            let link = link.clone();
            let pool = link.pool().clone();
            let wrap = $wrap;
            let root: std::path::PathBuf = $root;
            pool.spawn("app:debug", async move {
                let got = call.await.map_err(why);
                link.tell(Msg::Debug(Box::new((root, wrap(got)))));
            })
            .detach("a read or a control of a debug session ends with the hub's answer");
        }
    };
}

// after `ask!`, which they use
mod breakpoints;
pub(crate) mod code;
pub(crate) mod console;
mod control;
mod dots;
mod hover;
mod machine;
mod probes;
mod stop;
mod suggest;
mod value;
mod waits;

/// What the hub answered, and its events.
#[derive(Clone, Debug, PartialEq)]
pub enum DebugMsg {
    Configs(Result<DebugConfigList, Why>),
    State(Result<DebugStateList, Why>),
    Started(Result<DebugStarted, Why>),
    /// A control, a breakpoint's change or a selection ended.
    Done(Result<Value, Why>),
    /// A control of the session ended (Continue, Pause, a step, Stop, Restart), from window OS by the command ID.
    Controlled {
        os: u64,
        id: &'static str,
        got: Result<Value, Why>,
    },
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
    /// A session's data breakpoints, after a change of them.
    Data(Result<runstav::methods::debug::DebugDataBreakpoints, Why>),
    /// What a hot reload took and left.
    Reloaded(Result<Value, Why>),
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
    /// The completions of the text TEXT of the field "Evaluate" of window OS.
    Completions {
        os: u64,
        text: String,
        got: Result<runstav::methods::debug::DebugCompletionList, Why>,
    },
    /// The probes of the project.
    Probes(Result<runstav::methods::debug_runs::DebugProbes, Why>),
    /// The recorded stop for PLACE.
    Past {
        place: code::Place,
        got: Result<runstav::methods::debug_runs::DebugPastStop, Why>,
    },
    /// Where the adapter can stop on LINE of PATH.
    Places {
        path: String,
        line: u32,
        got: Result<runstav::methods::debug::DebugBreakpointLocationsList, Why>,
    },
    /// The object graph for PLACE.
    Graph {
        place: code::Place,
        got: Result<runstav::methods::debug_heap::DebugHeapGraph, Why>,
    },
    /// A session's instruction breakpoints.
    Instructions(Result<runstav::methods::debug::DebugBreakpointsView, Why>),
    /// The instructions of the machine code page.
    Machine {
        place: code::Place,
        got: Result<Vec<runstav::methods::debug::DisassembledInstruction>, Why>,
    },
    /// An answer of a call of `value`.
    Value(value::Told),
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
        /// The session is attached to a program that it did not start.
        pub attach: bool,
        /// The session's program can take changed functions (hot reload).
        pub reload: bool,
        pub error: String,
        /// The breakpoint whose condition and message are typed (`file, line N`); empty: none.
        pub editing: String,
        /// The fields are of a function breakpoint: only the condition.
        pub condition_only: bool,
        /// The choices of "Waits for", a line each: the value, a tab, the words. Empty: the fields have no such list.
        pub after_choices: String,
        /// The value that is picked there; empty: no other breakpoint.
        pub after: String,
        /// The filter's field shows.
        pub filtering: bool,
        /// How many rows hold the filter's word; empty while it has none.
        pub hits: String,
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
    list: List<DebugRow>,
    shown: Vec<(u64, Obj<DebugRow>)>,
    /// The rows that are marked or under the pointer.
    lit: Vec<u64>,
    /// The breakpoints that the last list of their file said no program has taken.
    unbound: std::collections::HashSet<u64>,
    /// The passwords typed for the start that waits: none of them is shown, whatever the hub says of the start.
    secrets: Vec<String>,
    /// The sessions whose console came by itself already.
    opened: std::collections::HashSet<String>,
    /// The breakpoints of the open texts, by the file's path: where each stands now (`follow.rs`).
    followed: std::collections::HashMap<String, follow::File>,
    /// Where the breakpoint that is typed goes, when it is not set yet (`breakpoints.rs`).
    new_at: Option<(String, u32)>,
    /// What the fields hold for "Waits for", and its choices (`waits.rs`).
    after: Option<u64>,
    after_choices: Vec<(String, String)>,
    /// The filter (`filter.rs`): whether its field shows, the field, and the word that the rows are narrowed to.
    filtering: bool,
    filter: State<String>,
    word: String,
    hits: usize,
    /// The next start runs without debugging.
    quiet: bool,
    /// The name under the pointer that waits to be looked at (`hover.rs`).
    rest: Option<hover::Rest>,
    values: value::Panel,
    configs: Configs,
}

/// TEXT with SECRET taken out, in each spelling a message can hold it: as it is, escaped as in JSON (once and twice,
/// also what Rust's debug form writes) and quoted as a shell writes it.
fn hidden(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    let json = |s: &str| {
        let quoted = Value::String(s.to_owned()).to_string();
        quoted[1..quoted.len() - 1].to_owned()
    };
    let mut double = String::new();
    let mut each = String::new();
    for c in secret.chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            double.push('\\');
        }
        double.push(c);
        if !c.is_alphanumeric() && !"_-./:@%+=,".contains(c) {
            each.push('\\');
        }
        each.push(c);
    }
    let once = json(secret);
    let mut spellings = vec![
        json(&once),
        once,
        secret.replace('\'', r"'\''"),
        secret.replace('\'', r#"'"'"'"#),
        double,
        each,
        secret.to_owned(),
    ];
    // the longest first: a shorter spelling can be a part of it
    spellings.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for spelling in spellings {
        out = out.replace(&spelling, "\u{2022}\u{2022}\u{2022}");
    }
    out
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
    /// Whether the start that waits asks for a password now: its field holds it.
    fn asks_password(&self) -> bool {
        let now = self.data.asking.as_ref().and_then(Ask::now);
        matches!(now, Some(Need::Input { password: true, .. }))
    }

    /// The rows as the view shows them now: all of them, or those that the filter leaves.
    fn rows(&mut self) -> Vec<DebugRow> {
        if self.word.is_empty() {
            return rows::plan(&self.data);
        }
        self.data.wide = true;
        let all = rows::plan(&self.data);
        self.data.wide = false;
        let (rows, hits) = filter::narrowed(all, &self.word);
        self.hits = hits;
        rows
    }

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
            }) => ("secret", title.clone()),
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
            attach: self.data.session().is_some_and(|s| s.attach),
            reload: self.data.session().is_some_and(|s| s.adapter == "debugpy"),
            error: self.error.clone(),
            condition_only: matches!(
                self.editing,
                Some((breakpoints::FUNCTION | breakpoints::FILTER, _))
            ),
            editing: self
                .editing
                .as_ref()
                .map(|(_, words)| words.clone())
                .unwrap_or_default(),
            // a function and an exception filter wait for nothing, nor does one that is not set yet
            after_choices: match self.editing {
                Some((id, _)) if id >= 0 => waits::lines(&self.after_choices),
                _ => String::new(),
            },
            after: self.after.map(|id| id.to_string()).unwrap_or_default(),
            filtering: self.filtering,
            hits: match self.word.is_empty() {
                true => String::new(),
                false => self.hits.to_string(),
            },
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
                column: b["column"].as_u64().and_then(|c| u32::try_from(c).ok()),
                enabled: b["enabled"].as_bool().unwrap_or(true),
                condition: b["condition"].as_str().unwrap_or_default().to_owned(),
                log: b["log"].as_str().unwrap_or_default().to_owned(),
                hit: b["hit"].as_str().unwrap_or_default().to_owned(),
                after: b["triggered_by"].as_u64(),
                waiting: b["waiting"].as_bool() == Some(true),
            })
        })
        .collect()
}

impl App {
    /// Run and Debug is made again for ROOT, the folder of the project that is open now.
    /// The project at ROOT has a Run and Debug (one that it has already stays); those of projects that are no longer
    /// held are dropped.
    pub(crate) fn open_debugger(&mut self, root: Option<PathBuf>) {
        let held = &self.open_projects;
        let stays = |r: &PathBuf| {
            root.as_ref() == Some(r) || held.holding(r).is_some_and(|p| p.root() == r)
        };
        let gone = self.debugger.iter().filter(|(r, _)| !stays(r));
        let gone: Vec<State<String>> = gone.map(|(_, d)| d.answer).collect();
        self.debugger.retain(|r, _| stays(r));
        for field in gone {
            self.engine
                .write(Origin::Model, |w| field.set(w, String::new()));
        }
        let Some(root) = root.filter(|r| !self.debugger.contains_key(r)) else {
            self.install_debugger();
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
        let filter = e.durable(slab, String::new());
        let list = e.list::<DebugRow>();
        let head = e.write(Origin::Model, |w| w.insert(Head::default()));
        let set = e.durable(slab, String::new());
        let set_head = e.write(Origin::Model, |w| w.insert(value::SetHead::default()));
        let debugger = Box::new(Debugger {
            root: root.clone(),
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
            lit: Vec::new(),
            unbound: std::collections::HashSet::new(),
            opened: std::collections::HashSet::new(),
            secrets: Vec::new(),
            followed: std::collections::HashMap::new(),
            new_at: None,
            after: None,
            after_choices: Vec::new(),
            filtering: false,
            filter,
            word: String::new(),
            hits: 0,
            quiet: false,
            rest: None,
            values: value::Panel::new(set_head, set),
            configs: Configs::Unread,
        });
        self.debugger.insert(root.clone(), debugger);
        if let Some(d) = self.debugger.get_mut(&root) {
            // closed until it is opened: a second start while a program runs
            d.data.folded.insert("start-more".to_owned());
        }
        self.install_debugger();
        // the breakpoints and the sessions: the gutter and the keys need them with the view closed
        self.debug_state(&root);
        self.sync_debugger(&root);
    }

    /// The view's documents are in the documents: the bare one for the first window, and one for each other window, each
    /// over the Run and Debug of the window's project.
    pub(crate) fn install_debugger(&mut self) {
        let first = self
            .wins
            .iter()
            .find(|(_, w)| **w == FIRST)
            .map(|(os, _)| *os);
        let mut views = vec![(SideView::RunDebug.doc(FIRST), first)];
        for (&os, &place) in &self.wins {
            views.extend(SideView::RunDebug.own(place).map(|name| (name, Some(os))));
        }
        for (name, os) in views {
            let root = match os {
                Some(os) => self.root_at(os),
                None => self.open_projects.shown().map(Project::root),
            };
            match root.and_then(|r| self.debugger.get(r)) {
                Some(d) => {
                    let fields = page::Fields {
                        watch: d.watch,

                        condition: d.condition,
                        log: d.log,
                        hit: d.hit,
                        function: d.function,
                        answer: d.answer,
                        filter: d.filter,
                        set: d.values.text,
                        set_head: d.values.head,
                    };
                    let (head, list) = (d.head, d.list);
                    page::install(self.docs.documents(), &name, head, list, fields);
                }
                None => self.docs.documents().unregister(&name),
            }
        }
    }

    /// The root of window OS's project, when it has a Run and Debug.
    fn debug_root(&self, os: u64) -> Option<PathBuf> {
        let root = self.root_at(os)?;
        self.debugger.contains_key(root).then(|| root.to_path_buf())
    }

    /// The held project that FILE is in, when it has a Run and Debug. For a file outside every one, the project of window
    /// OS, which shows the file; with no window, the one that was asked for last.
    fn debug_root_of(&self, file: &Path, os: Option<u64>) -> Option<PathBuf> {
        let inside = self.debugger.keys().filter(|r| file.starts_with(r));
        let root = inside.max_by_key(|r| r.as_os_str().len());
        let of_window = os.and_then(|os| self.root_at(os));
        let other = of_window.or_else(|| self.open_projects.shown().map(Project::root));
        let root = root.map(PathBuf::as_path).or(other)?;
        self.debugger.contains_key(root).then(|| root.to_path_buf())
    }

    /// Run and Debug shows and its configurations were never asked for: they are read.
    pub(crate) fn sync_debug_reads(&mut self) {
        let unread = |os: &u64| {
            let shown = self.views.left_view(*os) == Some(self.side_doc(*os, DOC));
            let root = self.debug_root(*os).filter(|_| shown)?;
            let d = self.debugger.get(&root)?;
            matches!(d.configs, Configs::Unread).then_some(root)
        };
        let roots: std::collections::BTreeSet<PathBuf> =
            self.wins.keys().filter_map(unread).collect();
        for root in roots {
            self.debug_read(&root);
        }
    }

    /// Read the configurations and the sessions of the project at ROOT.
    pub(crate) fn debug_read(&mut self, root: &Path) {
        // the defaults are those of the language of the file that is open in a window of the project
        let os = self
            .wins
            .keys()
            .copied()
            .find(|os| self.root_at(*os) == Some(root));
        let file = os.and_then(|os| self.debug_file(os));
        let Some(d) = self.debugger.get_mut(root) else {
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
            root.to_path_buf(),
            DebugConfigList,
            "debug/configs",
            params,
            DEADLINE,
            DebugMsg::Configs
        );
        self.debug_state(root);
        self.debug_runs(root);
        self.debug_probes(root);
    }

    fn debug_runs(&mut self, root: &Path) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let params = d.params(json!({}));
        ask!(
            self,
            root.to_path_buf(),
            DebugRuns,
            "debug/runs/list",
            params,
            DEADLINE,
            DebugMsg::Runs
        );
    }

    fn debug_state(&mut self, root: &Path) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let params = d.params(json!({}));
        ask!(
            self,
            root.to_path_buf(),
            DebugStateList,
            "debug/state",
            params,
            DEADLINE,
            DebugMsg::State
        );
    }

    /// The watches' values at the stop the view shows.
    fn debug_watches(&mut self, root: &Path) {
        let Some(d) = self.debugger.get(root) else {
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
                root.to_path_buf(),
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

    /// What the hub told the Run and Debug of the project at ROOT; an event has no root. True when a view changed.
    pub(crate) fn debug_told(&mut self, root: &Path, told: &DebugMsg) -> bool {
        if let DebugMsg::Code { place, got } = told {
            return self.code_told(place, got);
        }
        if let DebugMsg::Machine { place, got } = told {
            return self.machine_told(place, got);
        }
        if let DebugMsg::Past { place, got } = told {
            return self.past_told(place, got);
        }
        if let DebugMsg::Graph { place, got } = told {
            return self.graph_told(place, got);
        }
        if let DebugMsg::Event { event, data } = told {
            return self.debug_event(event, data);
        }
        if let DebugMsg::Value(told) = told {
            return self.value_told(root, told);
        }
        let Some(d) = self.debugger.get_mut(root) else {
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
                // a session that ended takes what was typed for a password with it
                let ended = (d.data.sessions.iter())
                    .any(|old| state.sessions.iter().all(|new| new.id != old.id));
                if ended && d.asks_password() {
                    let field = d.answer;
                    self.engine
                        .write(Origin::Model, |w| field.set(w, String::new()));
                }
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
                            column: p.column,
                            enabled: p.enabled,
                            condition: p.condition.clone().unwrap_or_default(),
                            log: p.log.clone().unwrap_or_default(),
                            hit: p.hit.clone().unwrap_or_default(),
                            after: p.triggered_by,
                            waiting: p.waiting,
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
                    d.data.watch_refs.clear();
                    d.data.complete.clear();
                    d.data.places.clear();
                    d.at = at;
                    self.debug_watches(root);
                }
                self.debug_past(root);
            }
            DebugMsg::Watches(Ok(list)) => {
                d.data.watches.clone_from(&list.expressions);
                self.debug_watches(root);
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
                    value::note_reference(&mut d.data, expr, got);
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
                if !asks {
                    // the start went: nothing keeps what was typed for it
                    d.pending = None;
                    d.secrets.clear();
                }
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
            DebugMsg::Probes(Ok(told)) => d.data.probes.listed(&told.probes),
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
                        marks::note_bound(&mut d.unbound, &mut d.data.said, &answer["breakpoints"]);
                        set_points(&mut d.data, path, points(&answer["breakpoints"]));
                    }
                    None => reread = answer.get("breakpoints").is_some(),
                }
            }
            DebugMsg::Controlled { got: Ok(_), .. } => {}
            // said once: in the view while it shows, else in a notice
            DebugMsg::Controlled {
                os,
                id,
                got: Err(e),
            } => {
                d.error.clone_from(&e.1);
                if self.views.left_view(*os) != Some(self.side_doc(*os, DOC)) {
                    let why = villa::Error::new(e.0, e.1.clone());
                    self.command_failed_in(*os, id, &why);
                }
            }
            DebugMsg::Data(Ok(list)) => d.data.note_data(list),
            DebugMsg::Reloaded(Ok(answer)) => {
                for line in control::reloaded(answer) {
                    d.data.say(line);
                }
            }
            DebugMsg::Completions { os, text, got } => self.suggestions_told(*os, text, got),
            DebugMsg::Places { path, line, got } => {
                if let Ok(list) = got {
                    let on = list.locations.iter().filter(|l| l.line == *line);
                    let columns = on.map(|l| l.column).collect();
                    d.data.places.insert((path.clone(), *line), columns);
                }
            }
            DebugMsg::Instructions(got) => self.instructions_told(root, got),
            DebugMsg::Code { .. }
            | DebugMsg::Machine { .. }
            | DebugMsg::Graph { .. }
            | DebugMsg::Past { .. }
            | DebugMsg::Event { .. }
            | DebugMsg::Value(_) => {}
            DebugMsg::State(Err(e))
            | DebugMsg::Started(Err(e))
            | DebugMsg::Done(Err(e))
            | DebugMsg::Watches(Err(e))
            | DebugMsg::Children { got: Err(e), .. }
            | DebugMsg::Processes(Err(e))
            | DebugMsg::Trusted(Err(e))
            | DebugMsg::Installed(Err(e))
            | DebugMsg::Runs(Err(e))
            | DebugMsg::Probes(Err(e))
            | DebugMsg::RunStops { got: Err(e), .. }
            | DebugMsg::Console(Err(e))
            | DebugMsg::Data(Err(e))
            | DebugMsg::Reloaded(Err(e)) => d.error.clone_from(&e.1),
        }
        // a refused start says why, never with what was typed for it
        if matches!(told, DebugMsg::Started(Err(_)))
            && let Some(d) = self.debugger.get_mut(root)
        {
            for secret in d.secrets.drain(..) {
                d.error = hidden(&d.error, &secret);
            }
            d.pending = None;
        }
        if asks {
            self.debug_asks(root);
        }
        if again {
            self.debug_send_start(root);
        }
        if reread {
            self.debug_state(root);
        }
        if read_again {
            self.debug_read(root);
        }
        if let Some(os) = start_at
            && let Err(e) = self.debug_start(os, None)
            && let Some(d) = self.debugger.get_mut(root)
        {
            d.error = e.to_string();
        }
        self.sync_debugger(root);
        true
    }

    /// The roots of the held projects that have a Run and Debug.
    fn debug_roots(&self) -> Vec<PathBuf> {
        self.debugger.keys().cloned().collect()
    }

    /// The project whose sessions have the one of the event DATA.
    /// The project whose session ID is.
    pub(super) fn debug_root_of_session_id(&self, id: &str) -> Option<PathBuf> {
        let mut all = self.debugger.iter();
        let found = all.find(|(_, d)| d.data.sessions.iter().any(|s| s.id == id));
        found.map(|(root, _)| root.clone())
    }

    fn debug_root_of_session(&self, data: &Value) -> Option<PathBuf> {
        let session = data["session"].as_str()?;
        let mut held = self.debugger.iter();
        let of = held.find(|(_, d)| d.data.sessions.iter().any(|s| s.id == session));
        of.map(|(root, _)| root.clone())
    }

    /// A window of the project at ROOT, else the first one.
    fn debug_window(&self, root: Option<&Path>) -> Option<u64> {
        let of = |os: &u64| root.is_some() && self.root_at(*os) == root;
        let mine = self.wins.keys().copied().find(of);
        mine.or_else(|| self.wins.keys().next().copied())
    }

    fn debug_event(&mut self, event: &str, data: &Value) -> bool {
        // a program or a task of a session runs in a terminal of the hub: it shows in a tab
        if event == "debug-terminal" {
            let root = self.debug_root_of_session(data);
            let os = self.debug_window(root.as_deref());
            let (Some(term), Some(os)) = (data["term"].as_str(), os) else {
                return false;
            };
            return self.term_told(&crate::terminal::TermMsg::Opened {
                os,
                got: Arc::new(Ok(json!({ "id": term }))),
            });
        }
        match event {
            // an event names no project: each one reads its own
            "debug-state" | "debug-ended" => {
                for root in self.debug_roots() {
                    self.debug_state(&root);
                    if event == "debug-ended" {
                        self.debug_runs(&root);
                    }
                }
            }
            "debug-frame" => {
                // a new stop shows, whatever session was picked
                for d in self.debugger.values_mut() {
                    d.data.picked.clear();
                }
                let path = data["path"].as_str().filter(|_| data["open"] == true);
                let line = data["line"].as_u64();
                if let (Some(path), Some(line)) = (path, line) {
                    let file = PathBuf::from(path_text::decode(path));
                    let line = u32::try_from(line).unwrap_or(1);
                    let root = self
                        .debug_root_of_session(data)
                        .or_else(|| self.debug_root_of(&file, None));
                    if let Some(os) = self.debug_window(root.as_deref())
                        && let Err(e) = self.debug_go(os, &file, line)
                    {
                        tracing::warn!("the stopped line does not open: {e}");
                    }
                }
                for root in self.debug_roots() {
                    self.debug_state(&root);
                }
            }
            "debug-heap" => {
                self.graph_pushed(data);
            }
            "debug-probes" | "debug-probe-hits" | "debug-investigation" => {
                self.probe_told(event, data);
            }
            "debug-output" => {
                let Some(session) = data["session"].as_str() else {
                    return false;
                };
                let mine = |d: &Debugger| d.data.sessions.iter().any(|s| s.id == session);
                let Some((root, d)) = self.debugger.iter_mut().find(|(_, d)| mine(d)) else {
                    return false;
                };
                for line in data["lines"].as_array().into_iter().flatten() {
                    let said = console::Said::of_event(line);
                    d.data.logs.push(session, said, line["more"] == true);
                }
                // the console comes by itself once a session; a user who closes it is not asked again
                let first = d.opened.insert(session.to_owned());
                let root = root.clone();
                self.sync_debugger(&root);
                if first
                    && let Some(os) = self.debug_window(Some(&root))
                    && let Err(e) = self.open_console(os, false)
                {
                    tracing::warn!("the debug console does not open: {e}");
                }
            }
            "debug-breakpoints" => {
                let Some(path) = data["path"].as_str() else {
                    // a session's instruction breakpoints have no file
                    let Some(session) = data["session"].as_str() else {
                        return false;
                    };
                    let list = data["breakpoints"].as_array().cloned().unwrap_or_default();
                    let mine = |d: &Debugger| d.data.sessions.iter().any(|s| s.id == session);
                    let Some((root, d)) = self.debugger.iter_mut().find(|(_, d)| mine(d)) else {
                        return false;
                    };
                    d.data.instructions.take(session, &list);
                    let root = root.clone();
                    self.sync_debugger(&root);
                    self.draw_code();
                    return true;
                };
                let file = PathBuf::from(path_text::decode(path));
                for root in self.debug_roots() {
                    if file.starts_with(&root)
                        && let Some(d) = self.debugger.get_mut(&root)
                    {
                        marks::note_bound(&mut d.unbound, &mut d.data.said, &data["breakpoints"]);
                        set_points(&mut d.data, path, points(&data["breakpoints"]));
                        self.sync_debugger(&root);
                    }
                }
            }
            "debug-notice" => {
                let of = self.debug_root_of_session(data);
                for root in self.debug_roots() {
                    if of.as_ref().is_none_or(|of| *of == root)
                        && let Some(d) = self.debugger.get_mut(&root)
                    {
                        d.error = data["message"].as_str().unwrap_or_default().to_owned();
                        self.sync_debugger(&root);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// Open FILE at LINE (1-based) in window OS.
    fn debug_go(&mut self, os: u64, file: &Path, line: u32) -> villa::Result<Changed> {
        self.open_for_user(os, file, smidja::How::Preview)?;
        self.view_command(os, "view.goto-line", &json!({ "line": line }))
    }

    /// Write what the views of the project at ROOT show: the head and the rows.
    pub(crate) fn sync_debugger(&mut self, root: &Path) {
        let Some(d) = self.debugger.get_mut(root) else {
            return;
        };
        let mut want = d.rows();
        for row in &mut want {
            row.lit = d.lit.contains(&row.id);
        }
        let head = d.head_now();
        d.values.mark(&d.data, &mut want);
        let (set_head, words) = (d.values.head, d.values.words());
        let held: std::collections::HashMap<u64, Obj<DebugRow>> = d.shown.iter().copied().collect();
        let (slot, list, before) = (d.head, d.list, &d.shown);
        let shown = self.engine.write(Origin::Model, |w| {
            slot.update(w, |m| *m = head);
            set_head.update(w, |m| m.words = words);
            let objs: Vec<(u64, Obj<DebugRow>)> = want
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
        self.sync_consoles(root);
        self.machine_follows(root);
        self.all_dirty();
    }

    /// Each turn: what was typed for a password leaves its field when no window shows Run and Debug of its project
    /// (the view is closed, or the project is). Whether a field changed.
    pub(crate) fn sync_debug_secret(&mut self) -> bool {
        let shown: Vec<PathBuf> = (self.window_ids().into_iter())
            .filter(|os| self.views.left_view(*os).as_deref() == Some(DOC))
            .filter_map(|os| self.root_at(os).map(Path::to_path_buf))
            .collect();
        let hidden =
            (self.debugger.iter()).filter(|(root, d)| d.asks_password() && !shown.contains(root));
        let hidden: Vec<State<String>> = hidden.map(|(_, d)| d.answer).collect();
        let mut changed = false;
        for field in hidden {
            if !self.engine.peek(field).is_empty() {
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                changed = true;
            }
        }
        changed
    }

    /// How many confirmed passwords the project of window OS holds for its start (a test of the password field).
    #[doc(hidden)]
    pub fn debug_secrets_held(&self, os: u64) -> usize {
        let d = self.root_at(os).and_then(|r| self.debugger.get(r));
        d.map_or(0, |d| d.secrets.len())
    }

    /// What the field of a question of a start holds, in window OS (a test of the password field).
    #[doc(hidden)]
    pub fn debug_typed(&mut self, os: u64) -> Option<String> {
        let root = self.root_at(os)?.to_path_buf();
        let field = self.debugger.get(&root)?.answer;
        Some(self.engine.peek(field))
    }

    /// Each turn: the row that is marked and the row under the pointer show their buttons. Whether one changed.
    pub(crate) fn sync_debug_lit(&mut self) -> bool {
        let over = self.pointer.and_then(|(os, at)| {
            let at = self.lp_at(os, at);
            let hit = self.docs.docs().hit(os, at)?;
            hit.object
        });
        let mut lit = vec![over];
        for os in self.window_ids() {
            let docs = self.docs.documents();
            lit.push(docs.selected_item(&mut self.engine, os, DOC));
        }
        let lit: Vec<tafl::AnyObj> = lit.into_iter().flatten().collect();
        let mut changed = Vec::new();
        for (root, d) in &mut self.debugger {
            let shown = d.shown.iter();
            let now: Vec<u64> = shown
                .filter(|(_, row)| lit.contains(&row.erase()))
                .map(|(id, _)| *id)
                .collect();
            if d.lit != now {
                d.lit = now;
                changed.push(root.clone());
            }
        }
        for root in &changed {
            self.sync_debugger(root);
        }
        !changed.is_empty()
    }

    /// The marked row of the list of window OS, when the list has the keys: what a menu opens on, and its block.
    pub(crate) fn debug_row_with_keys(&mut self, os: u64) -> Option<(tafl::AnyObj, mynd::BlockId)> {
        let docs = self.docs.docs();
        let list = docs.focused(os).filter(|b| docs.tag(*b) == Some(LIST))?;
        let docs = self.docs.documents();
        let row = docs.chosen_item(&mut self.engine, os, DOC)?;
        let block = self.docs.docs().item_block(list, row.key())?;
        Some((row, block))
    }

    /// What the menu of the row O offers: each command and its words.
    pub(crate) fn debug_row_acts(
        &mut self,
        os: u64,
        o: tafl::AnyObj,
    ) -> Vec<(&'static str, &'static str)> {
        let found = self.debug_root(os).and_then(|root| {
            let d = self.debugger.get_mut(&root)?;
            let id = d.shown.iter().find(|(_, x)| x.erase() == o)?.0;
            d.rows().into_iter().find(|r| r.id == id)
        });
        found.map_or_else(Vec::new, |row| menu_of(&row))
    }

    /// Enter in one of the two fields; none: the key is not Run and Debug's.
    pub(crate) fn debug_key(&mut self, os: u64, ev: lykill::KeyEvent) -> Option<Changed> {
        use lykill::{KeyCode, Named};
        self.debug_root(os)?;
        if let Some(done) = self.suggest_key(os, ev) {
            return Some(done);
        }
        if let Some(done) = self.graph_key(os, ev) {
            return Some(done);
        }
        if ev.key != KeyCode::Named(Named::Enter) {
            return None;
        }
        let docs = self.docs.docs();
        let block = docs.focused(os)?;
        // Enter on a row of the list: a list runs a row's command through the documents, which reach no app code
        if docs.tag(block) == Some(LIST) {
            if docs.focus_unseen(os) {
                return Some(Changed::Nothing);
            }
            let row = self
                .docs
                .documents()
                .chosen_item(&mut self.engine, os, DOC)?;
            return Some(self.debug_press(os, "debug.open-row", Some(row)));
        }
        let id = match docs.tag(block)? {
            "debug-watch" => "debug.watch-add",
            "debug-function" => "debug.function-add",
            "debug-answer" | "debug-secret" => "debug.ask-ok",
            "debug-condition" | "debug-hit" | "debug-log" => "debug.bp-save",
            "debug-eval" => "debug.evaluate",
            "debug-set" => "debug.set-ok",
            _ => return None,
        };
        let done = self.debug_command(os, id);
        Some(done.unwrap_or_else(|e| self.command_failed_in(os, id, &e)))
    }

    /// The breakpoint change OP of the project at ROOT.
    fn debug_breakpoint(&mut self, root: &Path, op: Value) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let params = d.params(json!({ "op": op }));
        ask!(
            self,
            root.to_path_buf(),
            Value,
            "debug/breakpoints",
            params,
            DEADLINE,
            DebugMsg::Done
        );
    }

    /// The command ID of window OS: the operation OP on the session of its project. Its answer is that project's.
    fn debug_control(&mut self, os: u64, id: &'static str, op: &str) -> villa::Result<()> {
        let session = self.debug_session(os)?;
        let Some(root) = self.debug_root(os) else {
            return Ok(());
        };
        if let Some(d) = self.debugger.get_mut(&root) {
            d.error = String::new();
        }
        let params = json!({ "session": session, "op": op });
        ask!(
            self,
            root,
            Value,
            "debug/control",
            params,
            DEADLINE,
            move |got| DebugMsg::Controlled { os, id, got }
        );
        Ok(())
    }

    /// Whether a debug session of window OS's project runs.
    pub(crate) fn debugging(&self, os: u64) -> bool {
        let d = self.root_at(os).and_then(|r| self.debugger.get(r));
        d.is_some_and(|d| d.data.session().is_some())
    }

    fn debug_session(&self, os: u64) -> villa::Result<String> {
        let d = self.root_at(os).and_then(|r| self.debugger.get(r));
        d.and_then(|d| d.data.session())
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

    /// The adapter of ROW's configuration is installed; the configurations of window OS's project are read again then.
    fn debug_install(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let params = json!({ "adapter": row.memory });
        ask!(
            self,
            root.clone(),
            String,
            "debug/install",
            params,
            START,
            DebugMsg::Installed
        );
        if let Some(d) = self.debugger.get_mut(&root) {
            d.error = String::new();
            d.data
                .say(format!("Installing the adapter for {}.", row.name));
        }
        self.sync_debugger(&root);
        self.open_console(os, false)?;
        Ok(self.all_dirty())
    }

    /// The line where the stopped program of window OS stands now, from a page of a recorded stop.
    fn back_to_live(&mut self, os: u64) -> villa::Result<()> {
        let found = self.debug_root(os).and_then(|root| {
            let session = self.debugger.get(&root)?.data.session()?;
            let stop = session.stop.as_ref()?;
            let frame = stop.frames.iter().find(|f| f.id == stop.frame)?;
            Some((frame.path.clone()?, frame.line))
        });
        match found {
            Some((path, line)) => {
                self.debug_go(os, path_text::decode(&path).as_ref(), line)?;
            }
            None => {
                self.go_to_view(os, DOC, true)?;
            }
        }
        Ok(())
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
        let Some(root) = self.debug_root(os) else {
            return Ok(());
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return Ok(());
        };
        if id.is_none() && !matches!(d.configs, Configs::Read) {
            d.configs = Configs::Reading { start: Some(os) };
            self.debug_read(&root);
            return Ok(());
        }
        let id = id
            .or_else(|| d.data.configs.first().map(|c| c.id.clone()))
            .ok_or_else(|| villa::Error::invalid("This project has no configuration to run."))?;
        d.error = String::new();
        // what was said with no session is of the start before
        if d.data.session().is_none() {
            d.data.logs.clear("");
        }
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
        if std::mem::take(&mut d.quiet) {
            params["no_debug"] = json!(true);
        }
        d.pending = Some(params);
        // what was typed for a start before goes with it: in the field, and what was confirmed
        d.secrets.clear();
        let typed = d.answer;
        self.engine
            .write(Origin::Model, |w| typed.set(w, String::new()));
        self.debug_send_start(&root);
        Ok(())
    }

    /// The start that waits goes to the hub, with the answers it has.
    fn debug_send_start(&mut self, root: &Path) {
        let Some(d) = self.debugger.get_mut(root) else {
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
            root.to_path_buf(),
            DebugStarted,
            "debug/start",
            params,
            START,
            DebugMsg::Started
        );
    }

    /// The need that is asked now is prepared: its field is filled, the processes are read.
    fn debug_asks(&mut self, root: &Path) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        match d.data.asking.as_ref().and_then(Ask::now) {
            Some(Need::Process) => {
                let params = json!({});
                ask!(
                    self,
                    root.to_path_buf(),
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
    fn debug_answer(&mut self, root: &Path, value: String) {
        let d = self.debugger.get_mut(root);
        let Some(ask) = d.and_then(|d| d.data.asking.as_mut()) else {
            return;
        };
        if ask.answer(value) {
            self.debug_send_start(root);
        } else {
            self.debug_asks(root);
        }
    }

    /// A command of the view with no row: from the palette, a key or the head's buttons.
    pub(crate) fn debug_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        if value::mine(id) {
            return self.value_command(os, id, None);
        }
        if id.starts_with("debug.console") {
            return self.console_command(os, id, None);
        }
        if let Some(done) = self.machine_key(os, id) {
            return done;
        }
        let Some(root) = self.debug_root(os) else {
            return Err(villa::Error::invalid(
                "No project is open: there is nothing to debug.",
            ));
        };
        let done = self.breakpoint_command(os, &root, id);
        if let Some(done) = done.or_else(|| self.control_command(os, &root, id)) {
            done?;
            self.sync_debugger(&root);
            return Ok(self.all_dirty());
        }
        match id {
            "debug.focus" => {
                self.go_to_view(os, DOC, true)?;
            }
            "debug.filter" => self.debug_filter(os)?,
            "debug.start" => self.debug_start(os, None)?,
            // F5 starts the program when none is debugged
            "debug.continue" if !self.debugging(os) => self.debug_start(os, None)?,
            "debug.continue" => self.debug_control(os, "debug.continue", "continue")?,
            "debug.pause" => self.debug_control(os, "debug.pause", "pause")?,
            "debug.step-over" => self.debug_control(os, "debug.step-over", "next")?,
            "debug.step-in" => self.debug_control(os, "debug.step-in", "step-in")?,
            "debug.step-out" => self.debug_control(os, "debug.step-out", "step-out")?,
            "debug.stop" => self.debug_control(os, "debug.stop", "stop")?,
            "debug.restart" => self.debug_control(os, "debug.restart", "restart")?,
            "debug.breakpoint-inline" => self.toggle_part_at_cursor(os)?,
            "debug.toggle-breakpoint" => {
                let (path, line) = self.debug_caret(os)?;
                self.toggle_breakpoint(Some(os), Path::new(&path_text::decode(&path)), line);
            }
            "debug.run-to-cursor" => {
                let session = self.debug_session(os)?;
                let (path, line) = self.debug_caret(os)?;
                let params = json!({ "session": session, "path": path, "line": line });
                ask!(
                    self,
                    root.clone(),
                    Value,
                    "debug/run-to-cursor",
                    params,
                    DEADLINE,
                    DebugMsg::Done
                );
            }
            "debug.bp-save" => {
                let Some(d) = self.debugger.get_mut(&root) else {
                    return Ok(Changed::Nothing);
                };
                let Some((id, _)) = d.editing.take() else {
                    return Ok(Changed::Nothing);
                };
                let mut points = d.data.breakpoints.values().flatten();
                let held = points.find(|p| i64::try_from(p.id) == Ok(id));
                let after = d.after;
                let waits_anew = held.is_some_and(|p| p.after != after);
                let (condition, hit, log) = (d.condition, d.hit, d.log);
                let op = json!({
                    "op": "edit",
                    "id": id,
                    "condition": self.engine.peek(condition),
                    "hit": self.engine.peek(hit),
                    "log": self.engine.peek(log),
                });
                self.debug_breakpoint(&root, op);
                if waits_anew {
                    let op = json!({ "op": "trigger", "id": id, "triggered_by": after });
                    self.debug_breakpoint(&root, op);
                }
                // the list comes back with the new words
                self.debug_state(&root);
            }
            "debug.bp-cancel" => {
                if let Some(d) = self.debugger.get_mut(&root) {
                    d.editing = None;
                }
            }
            "debug.function-add" => {
                let Some(d) = self.debugger.get(&root) else {
                    return Ok(Changed::Nothing);
                };
                let (field, name) = (d.function, self.engine.peek(d.function));
                if name.trim().is_empty() {
                    return Err(villa::Error::invalid("Type a function's name first."));
                }
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                self.debug_breakpoint(&root, json!({ "op": "add-function", "name": name.trim() }));
            }
            "debug.trust" => {
                let params = json!({ "path": path_text::encode(&root), "trusted": true });
                ask!(
                    self,
                    root.clone(),
                    Value,
                    "agents/trust-folder",
                    params,
                    DEADLINE,
                    DebugMsg::Trusted
                );
            }
            "debug.ask-ok" => {
                let Some(d) = self.debugger.get(&root) else {
                    return Ok(Changed::Nothing);
                };
                let (field, words) = (d.answer, self.engine.peek(d.answer));
                let secret = matches!(
                    d.data.asking.as_ref().and_then(Ask::now),
                    Some(Need::Input { password: true, .. })
                );
                if secret && words.is_empty() {
                    return Ok(Changed::Nothing);
                }
                self.engine
                    .write(Origin::Model, |w| field.set(w, String::new()));
                if secret && let Some(d) = self.debugger.get_mut(&root) {
                    d.secrets.push(words.clone());
                }
                self.debug_answer(&root, words);
            }
            "debug.ask-cancel" => {
                if let Some(d) = self.debugger.get_mut(&root) {
                    d.data.asking = None;
                    d.pending = None;
                    d.secrets.clear();
                    let field = d.answer;
                    self.engine
                        .write(Origin::Model, |w| field.set(w, String::new()));
                }
            }
            "debug.code-earlier" => self.move_code(-1),
            "debug.code-later" => self.move_code(1),
            "debug.code-again" => self.move_code(0),
            "debug.code-live" => self.back_to_live(os)?,
            "debug.watch-add" => {
                let Some(d) = self.debugger.get(&root) else {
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
                    root.clone(),
                    DebugWatchList,
                    "debug/watch",
                    params,
                    DEADLINE,
                    DebugMsg::Watches
                );
            }
            "debug.evaluate" => {
                let session = self.debug_session(os)?;
                let Some(d) = self.debugger.get(&root) else {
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
                    root.clone(),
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
        self.sync_debugger(&root);
        Ok(self.all_dirty())
    }

    /// A press on a row or a button of the view.
    pub(crate) fn debug_press(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        if id.starts_with("debug.console") || id == "debug.suggest-take" {
            let done = self.console_command(os, id, arg);
            return done.unwrap_or_else(|e| self.command_failed_in(os, id, &e));
        }
        // the lines of the machine code page are its own
        if id.starts_with("debug.graph-") {
            self.graph_command(os, id, arg);
            return self.all_dirty();
        }
        if id.starts_with("debug.asm-") {
            let address = arg.and_then(|a| self.debug_code.address_of(a));
            if id == "debug.asm-dot"
                && let Some(address) = address
            {
                self.toggle_instruction(&address);
            }
            match id {
                "debug.asm-step-over" => self.instruction_step("next"),
                "debug.asm-step-in" => self.instruction_step("step-in"),
                "debug.asm-step-out" => self.instruction_step("step-out"),
                _ => {}
            }
            return self.all_dirty();
        }
        // the row under the press, made again from what the view holds
        let row = arg.and_then(|a| {
            let root = self.debug_root(os)?;
            let d = self.debugger.get_mut(&root)?;
            let id = d.shown.iter().find(|(_, o)| o.erase() == a)?.0;
            d.rows().into_iter().find(|r| r.id == id)
        });
        let done = match (id, row) {
            (id, row) if value::mine(id) => self.value_command(os, id, row),
            ("debug.open-row", Some(row)) if row.kind == "session" => {
                self.debug_pick_session(os, row)
            }
            ("debug.open-row", Some(row)) => self.debug_open_row(os, row),
            ("debug.remove-row", Some(row)) if row.kind == "data" => self.debug_drop_data(os, row),
            ("debug.remove-row", Some(row)) if row.kind == "probe" => {
                self.change_probe(os, &row, true);
                Ok(Changed::Nothing)
            }
            ("debug.remove-row", Some(row)) => self.debug_remove_row(os, row),
            ("debug.enable-row", Some(row)) if row.kind == "probe" => {
                self.change_probe(os, &row, false);
                Ok(Changed::Nothing)
            }
            ("debug.probe", _) => self.probe_at_cursor(os).map(|()| Changed::Nothing),
            ("debug.edit-row", Some(row)) if row.kind == "fn" => self.debug_edit_function(os, row),
            ("debug.edit-row", Some(row)) if row.kind == "filter" => {
                self.debug_edit_filter(os, row)
            }
            ("debug.edit-row", Some(row)) => self.debug_edit_row(os, row),
            ("debug.enable-row", Some(row)) => self.debug_enable_row(os, row),
            ("debug.watch-change-row", Some(row)) => self.debug_watch_change(os, row),
            ("debug.heap-row", Some(row)) => self.debug_graph_row(os, row),
            ("debug.pin-row", Some(row)) => self.debug_pin(os, row),
            ("debug.install-row", Some(row)) => self.debug_install(os, row),
            ("debug.memory-row", Some(row)) => self.debug_code_row(os, row, true),
            ("debug.code-row", Some(row)) => self.debug_code_row(os, row, false),
            _ => self.debug_command(os, id),
        };
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The objects that ROW's local, or the locals of its scope, reach, in the page.
    fn debug_graph_row(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let session = self.debug_session(os)?;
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
    fn debug_pin(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let params = json!({ "run": row.path, "pinned": !row.current });
        ask!(
            self,
            root.clone(),
            Value,
            "debug/run/pin",
            params,
            DEADLINE,
            DebugMsg::Done
        );
        // the hub does the calls of one connection in their order: the list has the change
        self.debug_runs(&root);
        Ok(Changed::Nothing)
    }

    /// The memory (MEMORY) or the machine code that ROW stands at, in the page.
    fn debug_code_row(&mut self, os: u64, row: DebugRow, memory: bool) -> villa::Result<Changed> {
        let session = self.debug_session(os)?;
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
    fn debug_edit_row(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let Some(d) = self.debugger.get_mut(&root) else {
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
        let (id, after) = (point.id, point.after);
        let choices = self.waits_choices(&root, id);
        let Some(d) = self.debugger.get_mut(&root) else {
            return Ok(Changed::Nothing);
        };
        (d.after, d.after_choices) = (after, choices);
        d.editing = Some((row.num, format!("{}, line {}", row.name, row.line)));
        let (held_condition, held_log, held_hit) = (d.condition, d.log, d.hit);
        self.engine.write(Origin::Model, |w| {
            held_hit.set(w, hit);
            held_condition.set(w, condition);
            held_log.set(w, log);
        });
        self.sync_debugger(&root);
        Ok(self.all_dirty())
    }

    fn debug_remove_row(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        match row.kind.as_str() {
            "watch" => {
                if let Some(d) = self.debugger.get(&root) {
                    let params = d.params(json!({ "op": "remove", "index": row.num }));
                    ask!(
                        self,
                        root.clone(),
                        DebugWatchList,
                        "debug/watch",
                        params,
                        DEADLINE,
                        DebugMsg::Watches
                    );
                }
            }
            "bp" => self.debug_breakpoint(&root, json!({ "op": "remove", "id": row.num })),
            "ibp" => {
                let session = self.debug_session(os)?;
                let op = json!({ "op": "remove-instruction", "id": row.num });
                self.instruction_op(&session, op);
            }
            "fn" => {
                self.debug_breakpoint(&root, json!({ "op": "remove-function", "name": row.name }));
            }
            _ => {}
        }
        Ok(Changed::Nothing)
    }

    fn debug_open_row(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return Ok(Changed::Nothing);
        };
        // while the filter looks, what it opened stays as the user left it
        let folds = matches!(row.kind.as_str(), "section" | "scope" | "var" | "lib");
        if !d.word.is_empty() && folds && row.open {
            return Ok(Changed::Nothing);
        }
        match row.kind.as_str() {
            "section" => {
                if !d.data.folded.remove(&row.path) {
                    d.data.folded.insert(row.path);
                }
            }
            "config" => self.debug_start(os, Some(row.path))?,
            "exception" => {
                if !d.data.folded.remove(stop::OPENED) {
                    d.data.folded.insert(stop::OPENED.to_owned());
                }
            }
            "scope" if row.open => {
                d.data.folded.insert(row.path);
                d.data.open.remove(&row.num);
            }
            "var" if row.open => {
                d.data.open.remove(&row.num);
            }
            "watch" if row.more => self.debug_watch_open(&root, &row),
            "more" => self.debug_more(&root, &row),
            "lib" => {
                if !d.data.folded.remove(&row.path) {
                    d.data.folded.insert(row.path);
                }
            }
            "scope" | "var" if row.more => {
                if row.kind == "scope" {
                    d.data.folded.remove(&row.path);
                }
                d.data.open.insert(row.num);
                if !d.data.children.contains_key(&row.num)
                    && let Some((session, epoch)) = d.at.clone()
                {
                    let reference = row.num;
                    let params =
                        json!({ "session": session, "epoch": epoch, "reference": reference });
                    ask!(
                        self,
                        root.clone(),
                        DebugChildList,
                        "debug/children",
                        params,
                        DEADLINE,
                        move |got| DebugMsg::Children { reference, got }
                    );
                }
            }
            "frame" => {
                let session = self.debug_session(os)?;
                let params = json!({ "session": session, "frame": row.num });
                ask!(
                    self,
                    root.clone(),
                    Value,
                    "debug/select",
                    params,
                    DEADLINE,
                    DebugMsg::Done
                );
                if row.path.is_empty() {
                    self.debug_source_of(os, &root, row.num)?;
                } else {
                    let file = path_text::decode(&row.path);
                    self.debug_go(os, file.as_ref(), row.line)?;
                }
            }
            "thread" => {
                self.debug_thread(os, &root, row.num)?;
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
                    self.debug_breakpoint(&root, op);
                }
            }
            "choice" | "process" => self.debug_answer(&root, row.path),
            "probe" => {
                let file = path_text::decode(&row.path);
                self.debug_go(os, file.as_ref(), row.line)?;
            }
            "fix" => return self.review_fix(os),
            "run" if row.open => d.data.run_stops = None,
            "run" => {
                let run = row.path;
                let params = json!({ "run": run });
                ask!(
                    self,
                    root.clone(),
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
        self.sync_debugger(&root);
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
    "debug.run-without-debugging",
    "Debug: run without debugging",
    "Start the program and do not stop at breakpoints.",
    bod::Group::at(bod::Menu::Run, 1, 2).short("Start without debugging")
);
debug_command!(
    "debug.disconnect",
    "Debug: disconnect",
    "Leave the attached program running and end the session."
);
debug_command!(
    "debug.stop-and-kill",
    "Debug: stop and end the program",
    "End the session and the attached program."
);
debug_command!(
    "debug.hot-reload",
    "Debug: hot reload this file",
    "Give the stopped Python program the saved functions of the file."
);
debug_command!(
    "debug.open-launch-json",
    "Debug: open launch.json",
    "Open the run configurations of the project; make the file when there is none.",
    bod::Group::at(bod::Menu::Run, 1, 7).short("Open launch.json")
);
debug_command!(key "debug.watch-change-row", "Debug: break on value change", "Stop when the variable of the row changes.");
debug_command!(key "debug.enable-row", "Debug: turn the breakpoint", "Turn the breakpoint of the row off or on.");
debug_command!(
    "debug.breakpoint-enable",
    "Debug: turn breakpoint off or on",
    "Turn the breakpoint of the caret's line off or on."
);
debug_command!(
    "debug.breakpoint-condition",
    "Debug: conditional breakpoint",
    "Stop on the caret's line only when a condition is true.",
    bod::Group::at(bod::Menu::Run, 3, 2).short("Add a condition\u{2026}")
);
debug_command!(
    "debug.breakpoint-hit-count",
    "Debug: breakpoint hit count",
    "Stop on the caret's line only after a number of hits."
);
debug_command!(
    "debug.breakpoint-log",
    "Debug: logpoint",
    "Print a message on the caret's line and do not stop.",
    bod::Group::at(bod::Menu::Run, 3, 3).short("Add a logpoint\u{2026}")
);
debug_command!(
    "debug.breakpoints-toggle-all",
    "Debug: turn all breakpoints off or on",
    "Turn each breakpoint of the project off, or each one on when all are off.",
    bod::Group::at(bod::Menu::Run, 3, 4).short("Turn all breakpoints off or on")
);
debug_command!(
    "debug.breakpoints-remove-all",
    "Debug: remove all breakpoints",
    "Remove each breakpoint of the project.",
    bod::Group::at(bod::Menu::Run, 3, 5).short("Remove all breakpoints")
);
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
debug_command!(key "debug.code-live", "Back to live", "Go to where the stopped program stands now.");
debug_command!(key "debug.graph-go", "Go to the object", "Choose this card, or the object that this field refers to.");
debug_command!(key "debug.graph-list", "Objects as a list or as cards", "Show the object graph as a list of rows, or as cards.");
debug_command!(key "debug.graph-more", "Draw up to 200 objects", "Read the object graph again with more objects.");
debug_command!(key "debug.suggest-take", "Take the suggestion", "Put this suggestion into the field.");
debug_command!(key "debug.asm-line", "Mark the instruction", "The line of the machine code page that the keys act on.");
debug_command!(key "debug.asm-dot", "Breakpoint at the instruction", "Set or remove a breakpoint at this instruction.");
debug_command!(key "debug.asm-step-over", "Step over one instruction", "Run one instruction of the machine code page.");
debug_command!(key "debug.asm-step-in", "Step into one instruction", "Run one instruction, also into a call.");
debug_command!(key "debug.asm-step-out", "Step out one instruction", "Run to the end of the function, by instructions.");
debug_command!(
    "debug.console",
    "Debug: show the console",
    "Show the output of the program in a tile below the code, and give it the keys.",
    bod::Group::at(bod::Menu::Run, 1, 8).short("Debug Console")
);
debug_command!(
    "debug.console-times",
    "Debug: times in the console",
    "Show or hide the time of each line of the debug console."
);
debug_command!(key "debug.console-row", "Open the line", "Open or close the group, or go where a logpoint printed.");
debug_command!(key "debug.console-open", "Open the group", "Show the lines of the group.");
debug_command!(key "debug.console-close", "Close the group", "Hide the lines of the group.");
debug_command!(key "debug.console-place", "Go to the logpoint", "Open the line that printed this.");
debug_command!(key "debug.console-copy", "Copy the line", "Copy the words of the console line.");
debug_command!(
    "debug.filter",
    "Debug: filter the view",
    "Show a field that narrows Run and Debug to the rows that hold the typed word, or take it away."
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
debug_command!(key "debug.set-row", "Debug: change the value", "Type a new value for the variable of the row.");
debug_command!(key "debug.set-ok", "Set", "Take the typed text.");
debug_command!(key "debug.set-cancel", "Cancel", "Change nothing.");
debug_command!(key "debug.copy-row", "Debug: copy the value", "Copy the value of the row.");
debug_command!(key "debug.copy-expression-row", "Debug: copy as expression", "Copy the expression that gives this value.");
debug_command!(key "debug.watch-row", "Debug: watch this value", "Add the variable of the row to Watch.");
debug_command!(key "debug.write-row", "Debug: write memory", "Type bytes to write where the variable is.");
debug_command!(key "debug.edit-watch-row", "Debug: change the watch", "Type another expression for the watch of the row.");

#[cfg(test)]
mod tests {
    use super::hidden;

    // Catches: a password that a refused start writes back escaped or quoted, and that shows in the view
    #[test]
    fn a_password_is_hidden_in_every_spelling() {
        let secret = r#"pa"ss\w'o$d"#;
        for said in [
            secret.to_owned(),
            serde_json::json!({ "password": secret }).to_string(),
            format!("{secret:?}"),
            serde_json::json!({ "body": serde_json::json!(secret).to_string() }).to_string(),
            format!("login '{}'", secret.replace('\'', r"'\''")),
            format!("login '{}'", secret.replace('\'', r#"'"'"'"#)),
            r#"login "pa\"ss\\w'o\$d" failed"#.to_owned(),
            r#"login pa\"ss\\w\'o\$d failed"#.to_owned(),
        ] {
            let shown = hidden(&said, secret);
            assert!(
                shown.contains('\u{2022}') && !shown.contains("ss"),
                "{said} -> {shown}"
            );
        }
        assert_eq!(hidden("no such host", secret), "no such host");
        assert_eq!(hidden("no such host", ""), "no such host");
    }
}
debug_command!(key "debug.watch-up-row", "Debug: move the watch up", "Show the watch of the row earlier.");
debug_command!(key "debug.watch-down-row", "Debug: move the watch down", "Show the watch of the row later.");
debug_command!(
    "debug.show-value",
    "Debug: show the value at the cursor",
    "Evaluate the selection or the name at the cursor and show it there."
);
debug_command!(
    "debug.evaluate-selection",
    "Debug: evaluate the selection",
    "Evaluate the selected text; the console has the answer."
);
debug_command!(
    "debug.watch-selection",
    "Debug: watch the selection",
    "Add the selected text to Watch."
);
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
    bod::Group::at(bod::Menu::Run, 1, 3).short("Continue")
);
debug_command!(
    "debug.pause",
    "Debug: pause",
    "Stop the running program where it is.",
    bod::Group::at(bod::Menu::Run, 1, 4).short("Pause")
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
    bod::Group::at(bod::Menu::Run, 1, 5).short("Stop")
);
debug_command!(
    "debug.restart",
    "Debug: restart",
    "Start the session again.",
    bod::Group::at(bod::Menu::Run, 1, 6).short("Restart")
);
debug_command!(
    "debug.probe",
    "Debug: probe the name at the cursor",
    "Record the value of the name at the cursor each time the line runs, with no stop.",
    bod::Group::at(bod::Menu::Run, 3, 3).short("Probe the name at the cursor")
);
debug_command!(
    "debug.breakpoint-inline",
    "Debug: breakpoint at the cursor",
    "Set or remove a breakpoint at the part of the line where the cursor is.",
    bod::Group::at(bod::Menu::Run, 3, 2).short("Set or remove one at the cursor")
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
