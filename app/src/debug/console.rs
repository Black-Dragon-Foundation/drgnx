//! The debug console (docs/guide/debugging.md, "The debug console"): a tab in a tile below the code. It shows the output
//! of the session that Run and Debug shows, each session's apart from the others, and the field that evaluates.
//! The lines of a session are held here; which groups are closed and whether the times show are this view's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Ink, Pad};
use runstav::methods::debug::DebugLine;
use runstav::path_text;
use serde_json::Value;
use smidja::{FocusTarget, How, MoveTarget, OpenOpts, Ref, Region, Side, TabId};
use tafl::{List, Obj, Origin, State};

use super::suggest::{Suggest, SuggestRow};
use crate::frame::{App, Changed};

pub(crate) const PAGE: &str = "debug-console";
/// The lines of a session that stay.
pub(super) const LINES: usize = 200;
/// The sessions whose lines stay.
const SESSIONS: usize = 4;
/// Under this width the times have no milliseconds, logical px.
const NARROW: f32 = 520.0;

/// One line of a console, as the hub sent it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Said {
    pub text: String,
    pub category: String,
    /// How many equal lines in a row it stands for.
    pub count: u32,
    /// The colours of the program, as (from, to, face) in characters.
    pub runs: Vec<(usize, usize, String)>,
    pub depth: u32,
    /// The group that it opens, and whether that starts closed.
    pub group: Option<u64>,
    pub collapsed: bool,
    /// The groups around it.
    pub within: Vec<u64>,
    /// When it reached the hub, ms since the epoch; 0: not known.
    pub time: u64,
    /// The file and line of the logpoint that printed it.
    pub place: Option<(String, u32)>,
}

impl Said {
    /// A line that drgnx itself says.
    pub(super) fn own(text: String) -> Said {
        Said {
            text,
            category: "console".to_owned(),
            count: 1,
            ..Said::default()
        }
    }

    /// A line of a `debug-output` event.
    pub(super) fn of_event(v: &Value) -> Said {
        let words = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let number = |v: &Value| v.as_u64().unwrap_or(0);
        let run = |r: &Value| {
            let from = usize::try_from(number(&r[0])).ok()?;
            let to = usize::try_from(number(&r[1])).ok()?;
            Some((from, to, r[2].as_str()?.to_owned()))
        };
        let list = |k: &str| v[k].as_array().map_or(&[][..], Vec::as_slice);
        let place = v["source"]["path"].as_str().map(|path| {
            let line = u32::try_from(number(&v["source"]["line"])).unwrap_or(1);
            (path.to_owned(), line.max(1))
        });
        Said {
            text: words("text"),
            category: words("category"),
            count: u32::try_from(number(&v["count"])).unwrap_or(1).max(1),
            runs: list("runs").iter().filter_map(run).collect(),
            depth: u32::try_from(number(&v["depth"])).unwrap_or(0),
            group: v["group"].as_u64(),
            collapsed: v["collapsed"] == true,
            within: list("within").iter().filter_map(Value::as_u64).collect(),
            time: number(&v["time"]),
            place,
        }
    }

    /// A line that was printed before this editor looked.
    pub(super) fn of_past(l: &DebugLine) -> Said {
        let run = |(from, to, face): &(u32, u32, String)| {
            let from = usize::try_from(*from).ok()?;
            Some((from, usize::try_from(*to).ok()?, face.clone()))
        };
        Said {
            text: l.text.clone(),
            category: l.category.clone(),
            count: l.count.max(1),
            runs: l.runs.iter().filter_map(run).collect(),
            depth: l.depth,
            group: l.group,
            collapsed: l.collapsed,
            within: l.within.clone(),
            time: l.time,
            place: l.path.clone().map(|p| (p, l.line.unwrap_or(1).max(1))),
        }
    }
}

/// The lines of one session.
#[derive(Default)]
pub struct Log {
    pub lines: Vec<Said>,
    /// The groups that the user closed (true) or opened, against what the program asked.
    turned: BTreeMap<u64, bool>,
}

/// The lines of each session of a project, oldest session first. The empty name is what was said with no session.
#[derive(Default)]
pub struct Logs {
    by: Vec<(String, Log)>,
    /// The session that said something last.
    last: String,
}

impl Logs {
    fn at(&mut self, session: &str) -> &mut Log {
        let found = self.by.iter().position(|(s, _)| s == session);
        let at = found.unwrap_or_else(|| {
            if self.by.len() == SESSIONS {
                self.by.remove(0);
            }
            self.by.push((session.to_owned(), Log::default()));
            self.by.len() - 1
        });
        &mut self.by[at].1
    }

    /// LINE of SESSION. MORE: it repeats the last line, whose count it adds to.
    pub(super) fn push(&mut self, session: &str, line: Said, more: bool) {
        session.clone_into(&mut self.last);
        let log = self.at(session);
        if more && let Some(last) = log.lines.last_mut() {
            last.count = last.count.saturating_add(line.count);
            return;
        }
        log.lines.push(line);
        let over = log.lines.len().saturating_sub(LINES);
        log.lines.drain(..over);
    }

    pub(super) fn clear(&mut self, session: &str) {
        self.by.retain(|(s, _)| s != session);
    }

    pub(super) fn of(&self, session: &str) -> Option<&Log> {
        self.by.iter().find(|(s, _)| s == session).map(|(_, l)| l)
    }

    /// The log that shows: that of the session SHOWN, else of the one that said something last.
    fn shown(&self, shown: Option<&str>) -> Option<&Log> {
        self.of(shown.unwrap_or(&self.last))
    }

    /// The group GROUP of the shown log closes, or opens; none of TO: the other way than it is.
    fn turn(&mut self, shown: Option<&str>, group: u64, to: Option<bool>) {
        let session = shown.map_or_else(|| self.last.clone(), str::to_owned);
        let log = self.at(&session);
        let asked = log.lines.iter().find(|l| l.group == Some(group));
        let closed = log.turned.get(&group).copied();
        let closed = closed.unwrap_or_else(|| asked.is_some_and(|l| l.collapsed));
        log.turned.insert(group, to.unwrap_or(!closed));
    }
}

/// The letter of the theme colour that stands for a program's face.
fn tone(face: &str) -> Option<char> {
    let colour = face.strip_prefix("drgnx-debug-console-")?;
    let colour = colour.strip_prefix("bright-").unwrap_or(colour);
    Some(match colour {
        "red" => 'e',
        "green" => 'o',
        "yellow" => 'w',
        "blue" | "magenta" | "cyan" => 'a',
        "black" => 's',
        "faint" => 'm',
        "white" => 'f',
        _ => return None,
    })
}

/// The words of a line cut into their looks. INKS is `from,to,tone;` for each coloured part, in characters.
fn looks(text: &str, inks: &str) -> Vec<(Ink, String)> {
    let mut colours: Vec<Option<char>> = vec![None; text.chars().count()];
    for run in inks.split(';') {
        let mut parts = run.split(',');
        let mut number = || parts.next().and_then(|n| n.parse::<usize>().ok());
        let (Some(from), Some(to)) = (number(), number()) else {
            continue;
        };
        let tone = parts.next().and_then(|t| t.chars().next());
        for c in colours.iter_mut().take(to).skip(from) {
            *c = tone;
        }
    }
    let mut out: Vec<(Ink, String)> = Vec::new();
    for (c, tone) in text.chars().zip(colours) {
        let ink = match tone {
            Some('e') => Ink::Tint(T::Error),
            Some('o') => Ink::Tint(T::Ok),
            Some('w') => Ink::Tint(T::Warn),
            Some('a') => Ink::Tint(T::Accent),
            Some('s') => Ink::Tint(T::Subtle),
            Some('m') => Ink::Tint(T::Muted),
            _ => Ink::Plain,
        };
        match out.last_mut() {
            Some((last, words)) if *last == ink => words.push(c),
            _ => out.push((ink, c.to_string())),
        }
    }
    out
}

/// `09:05:07` and `.042` of MS since the epoch, in the local time.
fn clock(ms: u64) -> (String, String) {
    let at = stund::local(ms / 1000);
    let (hour, minute) = (at.minute / 60, at.minute % 60);
    let second = ms / 1000 % 60;
    (
        format!("{hour:02}:{minute:02}:{second:02}"),
        format!(".{:03}", ms % 1000),
    )
}

tafl::model! {
    /// A line as it is drawn.
    #[derive(Default)]
    pub struct ConsoleRow {
        pub id: u64,
        pub text: String,
        /// The coloured parts (`looks`).
        pub inks: String,
        pub depth: u32,
        /// 0: it opens no group; 1: a closed one; 2: an open one.
        pub chevron: u32,
        /// `4 lines` of a closed group.
        pub held: String,
        /// `\u{d7}3` of a line that came three times.
        pub count: String,
        pub time: String,
        pub millis: String,
        /// `main.rs:12` of a logpoint.
        pub place: String,
    }
}

/// The rows of LOG; TIMES: with the time of each.
fn rows(log: &Log, times: bool) -> Vec<ConsoleRow> {
    let closed: HashSet<u64> = log
        .lines
        .iter()
        .filter_map(|l| {
            let group = l.group?;
            let turned = log.turned.get(&group).copied();
            turned.unwrap_or(l.collapsed).then_some(group)
        })
        .collect();
    let mut out = Vec::new();
    for (i, l) in log.lines.iter().enumerate() {
        if l.within.iter().any(|g| closed.contains(g)) {
            continue;
        }
        let whole = match l.category.as_str() {
            "stderr" => Some('e'),
            "important" => Some('w'),
            "console" => Some('m'),
            _ => None,
        };
        let end = l.text.chars().count();
        let under = whole.map(|tone| format!("0,{end},{tone};"));
        let runs = l.runs.iter().filter_map(|(from, to, face)| {
            let tone = tone(face)?;
            Some(format!("{from},{to},{tone};"))
        });
        let mut row = ConsoleRow {
            id: i as u64,
            text: l.text.clone(),
            inks: under.into_iter().chain(runs).collect(),
            depth: l.depth,
            ..ConsoleRow::default()
        };
        if let Some(group) = l.group {
            let shut = closed.contains(&group);
            row.chevron = if shut { 1 } else { 2 };
            if shut {
                let held = log.lines.iter().filter(|x| x.within.contains(&group));
                let n = held.count();
                row.held = format!("{n} line{}", if n == 1 { "" } else { "s" });
            }
        }
        if l.count > 1 {
            row.count = format!("\u{d7}{}", l.count);
        }
        if times && l.time > 0 {
            (row.time, row.millis) = clock(l.time);
        }
        if let Some((path, line)) = &l.place {
            row.place = format!("{}:{line}", super::rows::file_name(path));
        }
        out.push(row);
    }
    out
}

impl mynd::Present for ConsoleRow {
    fn present(ui: &mut mynd::Ui, row: Obj<Self>) {
        ui.switch(
            move |r| {
                let x = row.get(r);
                (x.text.clone(), x.inks.clone(), x.depth, x.chevron)
            },
            move |ui, (text, inks, depth, chevron)| {
                let runs = looks(text, inks);
                let (depth, chevron) = (*depth, *chevron);
                ui.row(move |ui| {
                    ui.tree_lead(move |_| depth, move |_| chevron);
                    ui.rich(&runs)
                        .style(mynd::Style::SmallCode)
                        .width(mynd::Size::Fill(1.0));
                    ui.text(move |r| row.get(r).held)
                        .style(mynd::Style::Small)
                        .colour(T::Subtle);
                    ui.text(move |r| row.get(r).count)
                        .style(mynd::Style::Small)
                        .colour(T::Subtle);
                    ui.text(move |r| {
                        let x = row.get(r);
                        format!("{}{}", x.time, x.millis)
                    })
                    .style(mynd::Style::Time);
                    ui.switch(
                        move |r| row.get(r).place,
                        move |ui, place| {
                            if !place.is_empty() {
                                ui.row(|ui| {
                                    ui.label(place).style(mynd::Style::LinkSmall);
                                })
                                .label(&format!("Open {place}"))
                                .press("debug.console-place", Some(row.erase()));
                            }
                        },
                    );
                })
                .gap(Lp(size::TREE_GAP))
                .pad(Pad::xy(size::TREE_PAD, 2.0))
                .press("debug.console-row", Some(row.erase()));
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("debug.console-row")
            .add("debug.console-place")
            .add("debug.console-copy");
    }
}

tafl::model! {
    /// What stands over and under the lines.
    #[derive(Default)]
    pub struct ConsoleHead {
        pub times: bool,
        pub stopped: bool,
    }
}

/// What a window's console draws from.
#[derive(Clone)]
struct View {
    head: Obj<ConsoleHead>,
    /// The rows for a wide tile, and the same with no milliseconds for a narrow one.
    wide: List<ConsoleRow>,
    narrow: List<ConsoleRow>,
    shown: [Vec<(u64, Obj<ConsoleRow>)>; 2],
    times: bool,
    /// The project whose lines and field it has.
    root: Option<PathBuf>,
    /// The suggestions of "Evaluate" (`suggest.rs`).
    suggestions: List<SuggestRow>,
    suggest: Suggest,
}

/// The consoles of the windows.
#[derive(Default)]
pub(crate) struct Consoles {
    views: BTreeMap<u64, View>,
    /// Each open tab with its window.
    open: BTreeMap<u64, u64>,
}

impl Consoles {
    pub(super) fn suggest(&mut self, os: u64) -> Option<&mut Suggest> {
        self.views.get_mut(&os).map(|v| &mut v.suggest)
    }

    pub(super) fn suggest_list(&mut self, os: u64) -> Option<(List<SuggestRow>, &mut Suggest)> {
        let view = self.views.get_mut(&os)?;
        Some((view.suggestions, &mut view.suggest))
    }
}

fn install(docs: &mut mynd::Documents, name: &str, view: &View, eval: Option<State<String>>) {
    let (h, wide, narrow) = (view.head, view.wide, view.narrow);
    let suggestions = view.suggestions;
    docs.present::<ConsoleRow>();
    docs.present::<SuggestRow>();
    docs.register(name, move |ui, _| {
        ui.room(&[NARROW], &[], move |ui, now| {
            ui.pane_head(move |ui| {
                ui.spacer();
                ui.icon_button(
                    mynd::Icon("clock"),
                    "Show or hide the time of each line",
                    "debug.console-times",
                );
            });
            ui.column(move |ui| {
                ui.switch(
                    move |r| now.get(r).0 > 0,
                    move |ui, is_wide| {
                        let lines = if *is_wide { wide } else { narrow };
                        ui.list(lines, |ui, row| {
                            ui.show(row);
                        })
                        .group(PAGE)
                        .label("Output of the program")
                        .height(mynd::Size::Fill(1.0));
                    },
                );
            })
            .height(mynd::Size::Fill(1.0));
            if let Some(eval) = eval {
                ui.when(
                    move |r| h.get(r).stopped,
                    move |ui| {
                        super::suggest::list(ui, suggestions);
                        super::page::field(ui, eval, "Evaluate", "debug-eval");
                    },
                );
            }
        })
        .tag(PAGE)
        .fill(T::Editor)
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}

impl App {
    /// The console of window OS shows, in the tile that has it or a terminal, else in a new tile below. KEYS: it gets
    /// the keyboard; else the keys and the tab that has them stay.
    pub(crate) fn open_console(&mut self, os: u64, keys: bool) -> villa::Result<()> {
        let mine = self.debug_consoles.open.iter().find(|(_, o)| **o == os);
        let beside = mine.map(|(t, _)| TabId(*t));
        let terminal = self.terms.tab_in(os).map(TabId);
        let front = self.current_tab(os);
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let before = d.focus_of(w).map(|f| f.base().clone());
            let held = beside.or(terminal).and_then(|t| {
                let mut groups = d.groups(w).into_iter();
                groups.find(|g| d.tabs_of(*g).contains(&t))
            });
            let opts = OpenOpts {
                group: held,
                focus: Some(keys),
                ..OpenOpts::default()
            };
            let (_, tab) = d.open(w, page, How::Pin, opts, smidja::Origin::User)?;
            if held.is_none()
                && let Some(tab) = tab
                && let Some(g) = d.window(w).map(|x| x.center.active_group)
                // alone in its tile it stays: a move to its own edge would leave that tile empty above it
                && d.tabs_of(g).len() > 1
            {
                let below = MoveTarget::NewGroup(g, Side::Down);
                if let Err(why) = d.move_tab(tab, below, smidja::Origin::User) {
                    tracing::debug!("the console has no tile of its own: {why}");
                }
            }
            if keys {
                return Ok(());
            }
            // the keys stay where they are, and so does the tab that has them
            let back = match before {
                Some(smidja::Focus::Left) => FocusTarget::Region(Region::Left),
                Some(smidja::Focus::Right) => FocusTarget::Region(Region::Right),
                Some(smidja::Focus::Bottom) => FocusTarget::Region(Region::Bottom),
                Some(smidja::Focus::Center(g)) => match front {
                    Some(t) if d.tabs_of(g).contains(&t) => FocusTarget::Tab(t),
                    _ => FocusTarget::Group(g),
                },
                _ => return Ok(()),
            };
            if let Err(why) = d.focus(w, back, smidja::Origin::User) {
                tracing::debug!("the keys did not go back: {why}");
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        if keys {
            let tab = self.current_tab(os);
            self.keys_to(os, tab);
            self.docs.documents().want_list(os, PAGE);
        }
        Ok(())
    }

    /// Tab TAB of window OS has the console, in the document NAME.
    pub(crate) fn bind_console(&mut self, tab: u64, os: u64, name: &str) {
        if self.debug_consoles.open.insert(tab, os).is_some() {
            return;
        }
        if !self.debug_consoles.views.contains_key(&os) {
            let e = &mut self.engine;
            let view = View {
                wide: e.list::<ConsoleRow>(),
                narrow: e.list::<ConsoleRow>(),
                head: e.write(Origin::Model, |w| w.insert(ConsoleHead::default())),
                shown: [Vec::new(), Vec::new()],
                times: false,
                root: None,
                suggestions: e.list::<SuggestRow>(),
                suggest: Suggest::default(),
            };
            self.debug_consoles.views.insert(os, view);
        }
        self.install_console(os, name);
        self.sync_console(os);
    }

    fn install_console(&mut self, os: u64, name: &str) {
        let root = self.debug_root(os);
        let eval = root
            .as_ref()
            .and_then(|r| self.debugger.get(r))
            .map(|d| d.eval);
        let Some(view) = self.debug_consoles.views.get_mut(&os) else {
            return;
        };
        view.root = root;
        install(self.docs.documents(), name, view, eval);
    }

    /// The windows that show a console.
    pub(super) fn console_windows(&self) -> HashSet<u64> {
        self.debug_consoles.open.values().copied().collect()
    }

    /// The project of the console of window OS and its field "Evaluate".
    pub(super) fn console_eval(&self, os: u64) -> Option<(PathBuf, State<String>)> {
        let root = self.debug_consoles.views.get(&os)?.root.clone()?;
        let eval = self.debugger.get(&root)?.eval;
        Some((root, eval))
    }

    pub(crate) fn unbind_console(&mut self, tab: u64) {
        self.debug_consoles.open.remove(&tab);
    }

    pub(crate) fn console_tabs(&self) -> Vec<u64> {
        self.debug_consoles.open.keys().copied().collect()
    }

    /// The documents were made again: each console is installed in the new ones.
    pub(crate) fn console_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, os) in self.debug_consoles.open.clone() {
            self.install_console(os, &name(tab));
        }
    }

    /// The consoles of the windows that show the project at ROOT have what it says now.
    pub(super) fn sync_consoles(&mut self, root: &Path) {
        let open: HashSet<u64> = self.debug_consoles.open.values().copied().collect();
        for os in open {
            if self.debug_root(os).as_deref() == Some(root) {
                self.sync_console(os);
            }
        }
    }

    fn sync_console(&mut self, os: u64) {
        let root = self.debug_root(os);
        let held = self.debug_consoles.views.get(&os);
        if held.is_some_and(|v| v.root != root) {
            let tabs = self.debug_consoles.open.iter().filter(|(_, o)| **o == os);
            let tabs: Vec<u64> = tabs.map(|(t, _)| *t).collect();
            for tab in tabs {
                self.install_console(os, &crate::pane::source_name(tab));
            }
        }
        let d = root.as_ref().and_then(|r| self.debugger.get(r));
        let session = d.and_then(|d| d.data.session());
        let stopped = session.is_some_and(|s| s.state == "stopped");
        let log = d.and_then(|d| d.data.logs.shown(session.map(|s| s.id.as_str())));
        let Some(view) = self.debug_consoles.views.get_mut(&os) else {
            return;
        };
        let times = view.times;
        let wide = log.map(|l| rows(l, times)).unwrap_or_default();
        let narrow: Vec<ConsoleRow> = wide
            .iter()
            .map(|r| ConsoleRow {
                millis: String::new(),
                ..r.clone()
            })
            .collect();
        let (head, lists) = (view.head, [view.wide, view.narrow]);
        let shown = &mut view.shown;
        self.engine.write(Origin::Model, |w| {
            head.update(w, |m| *m = ConsoleHead { times, stopped });
            for ((want, list), shown) in [wide, narrow].into_iter().zip(lists).zip(shown) {
                let held: HashMap<u64, Obj<ConsoleRow>> = shown.iter().copied().collect();
                let objs: Vec<(u64, Obj<ConsoleRow>)> = want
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
                crate::models::order(w, list, shown, &objs);
                *shown = objs;
            }
        });
        self.all_dirty();
    }

    /// A command of the console, run in window OS on the row of ARG.
    pub(super) fn console_command(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<tafl::AnyObj>,
    ) -> villa::Result<Changed> {
        if id == "debug.console" {
            self.open_console(os, true)?;
            return Ok(self.all_dirty());
        }
        if id == "debug.suggest-take" {
            let at = arg.and_then(|a| {
                let s = self.debug_consoles.suggest(os)?;
                s.shown.iter().position(|(_, o)| o.erase() == a)
            });
            self.take_suggestion(os, at);
            return Ok(self.all_dirty());
        }
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        // the keys act on the row that the list has
        let arg = arg.or_else(|| {
            let docs = self.docs.docs();
            let (cmd, arg) = docs.focus_press(os)?;
            cmd.0.starts_with("debug.console").then_some(arg).flatten()
        });
        let line = arg.and_then(|a| {
            let view = self.debug_consoles.views.get(&os)?;
            let mut all = view.shown.iter().flatten();
            let at = usize::try_from(all.find(|(_, o)| o.erase() == a)?.0).ok()?;
            let d = self.debugger.get(&root)?;
            let shown = d.data.session().map(|s| s.id.as_str());
            d.data.logs.shown(shown)?.lines.get(at).cloned()
        });
        match (id, line) {
            ("debug.console-times", _) => {
                if let Some(view) = self.debug_consoles.views.get_mut(&os) {
                    view.times = !view.times;
                }
            }
            ("debug.console-copy", Some(line)) => {
                return Ok(self.value_copy(os, &root, &line.text));
            }
            ("debug.console-place", Some(line)) => return self.console_go(os, line),
            ("debug.console-row" | "debug.console-open" | "debug.console-close", Some(line)) => {
                let to = match id {
                    "debug.console-open" => Some(false),
                    "debug.console-close" => Some(true),
                    _ => None,
                };
                if let Some(group) = line.group
                    && let Some(d) = self.debugger.get_mut(&root)
                {
                    let shown = d.data.session().map(|s| s.id.clone());
                    d.data.logs.turn(shown.as_deref(), group, to);
                } else if id == "debug.console-row" {
                    return self.console_go(os, line);
                }
            }
            _ => return Ok(Changed::Nothing),
        }
        self.sync_consoles(&root);
        Ok(self.all_dirty())
    }

    /// The line of the logpoint that printed LINE opens.
    fn console_go(&mut self, os: u64, line: Said) -> villa::Result<Changed> {
        match line.place {
            Some((path, at)) => {
                let file = PathBuf::from(path_text::decode(&path));
                self.debug_go(os, &file, at)
            }
            None => Ok(Changed::Nothing),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, group: Option<u64>, within: &[u64]) -> Said {
        Said {
            group,
            within: within.to_vec(),
            ..Said::own(text.to_owned())
        }
    }

    fn words(log: &Log) -> Vec<String> {
        rows(log, false).into_iter().map(|r| r.text).collect()
    }

    // Catches: a closed group that shows the lines that come later, or a session that shows the lines of another
    #[test]
    fn a_closed_group_hides_what_comes_later_and_a_session_has_its_own_lines() {
        let mut logs = Logs::default();
        logs.push("a", line("load", Some(1), &[]), false);
        logs.turn(Some("a"), 1, None);
        logs.push("a", line("inside", None, &[1]), false);
        logs.push("b", line("other", None, &[]), false);
        logs.push("a", line("after", None, &[]), false);
        let a = logs.of("a").unwrap();
        assert_eq!(words(a), ["load", "after"]);
        assert_eq!(rows(a, false)[0].held, "1 line");
        assert_eq!(words(logs.of("b").unwrap()), ["other"]);
        logs.turn(Some("a"), 1, Some(false));
        assert_eq!(words(logs.of("a").unwrap()), ["load", "inside", "after"]);
    }

    // Catches: a colour that moves from its characters, or a program's own colour number
    #[test]
    fn a_colour_run_stays_at_its_characters() {
        let found = looks("ok fail", "3,7,e;");
        assert_eq!(
            found,
            [
                (Ink::Plain, "ok ".to_owned()),
                (Ink::Tint(T::Error), "fail".to_owned())
            ]
        );
        assert_eq!(tone("drgnx-debug-console-bright-green"), Some('o'));
        assert_eq!(tone("color-196"), None);
    }

    // Catches: a repeat that becomes a line of its own, or a console that grows without end
    #[test]
    fn the_console_keeps_its_last_lines_and_counts_a_repeat() {
        let mut logs = Logs::default();
        for i in 0..100_000 {
            logs.push("a", Said::own(i.to_string()), false);
        }
        logs.push("a", Said::own("99999".to_owned()), true);
        let log = logs.of("a").unwrap();
        assert_eq!(log.lines.len(), LINES);
        assert_eq!(rows(log, false)[LINES - 1].count, "\u{d7}2");
    }
}
