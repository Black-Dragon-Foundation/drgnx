//! The page `Allowed in NAME` (docs/guide/agents-panel.md, "The list of a project"): what agents may do without a
//! question, a field that says what a command would do, and the user's changes. The hub is the one writer of the rules;
//! the page only shows what it last answered and asks again after each change.

mod page;

use std::collections::BTreeMap;
use std::sync::Arc;

use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::agents::{ProjectRule, RuleAgain, RuleList, RuleReading};
use serde_json::{Value, json};
use smidja::{How, OpenOpts, Ref, TabFields, TabId};
use tafl::{AnyObj, Engine, Obj};
use tidindi::{Action, DedupTag, Level, Notice};

use self::page::{Core, RulesPage};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::Msg;

pub(crate) use self::page::RuleRow;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "rules";
/// The start of the button of the notice of a new rule, and of the one of a removed rule; the rule's id follows.
pub(crate) const REMOVE: &str = "rules.remove-added:";
pub(crate) const RESTORE: &str = "rules.restore:";

/// What the editor has no words for yet goes into one field.
const SEP: char = '\u{1f}';
/// Between the parts of one entry of such a field.
const PART: char = '\u{1e}';

/// The last line under the list.
const ALWAYS: &str = "These always ask, whatever the list says: pushes, other computers, administrator rights, \
                      installs, commands that throw work away, private files, and files that start programs.";

/// The start of the id of a row of the group "again and again"; its command follows.
const AGAIN: &str = "again:";

/// What the hub answered to a call of the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Got {
    List(Arc<villa::Result<RuleList>>),
    Tried(String, Arc<villa::Result<RuleReading>>),
    /// A rule was made or changed: the new ids are in the list.
    Added(Arc<villa::Result<RuleList>>),
    Removed(String, Arc<villa::Result<bool>>),
    Restored(Arc<villa::Result<bool>>),
}

fn unread(e: serde_json::Error) -> villa::Error {
    villa::Error::internal("The hub's answer is not the list's.").with_source(e)
}

/// The hub's answer as the type that the method gives.
fn list_of(value: villa::Result<Value>) -> Arc<villa::Result<RuleList>> {
    Arc::new(value.and_then(|v| serde_json::from_value(v).map_err(unread)))
}

fn reading_of(value: villa::Result<Value>) -> Arc<villa::Result<RuleReading>> {
    Arc::new(value.and_then(|v| serde_json::from_value(v).map_err(unread)))
}

fn done_of(value: villa::Result<Value>) -> Arc<villa::Result<bool>> {
    Arc::new(value.and_then(|v| serde_json::from_value(v).map_err(unread)))
}

/// A [`Got`] of a call of window OS.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    os: u64,
    got: Got,
}

struct View {
    os: u64,
    core: Core,
    /// The folder of the project whose rules these are.
    folder: String,
    list: Option<Result<Vec<ProjectRule>, String>>,
    /// The commands that the user said yes to again and again, and how many answers the hub holds.
    again: Vec<RuleAgain>,
    answers: u32,
    days: u32,
    /// The command of the group "again and again" whose row is open.
    again_open: Option<String>,
    /// "Forget them…" was pressed: the page asks once.
    forgets: bool,
    /// The rule whose row is open, and the choice of "Change..." when it is open.
    open: Option<String>,
    choice: Option<usize>,
    /// The command that the hub was asked about, and its answer.
    asked: String,
    answer: Option<(String, Result<Box<RuleReading>, String>)>,
    waits: bool,
    front: bool,
    /// What its tab says now.
    title: String,
    drawn: RulesPage,
    rows: Vec<RuleRow>,
    own: Vec<(u64, Obj<RuleRow>)>,
}

/// The pages of all windows, by their tab.
#[derive(Default)]
pub(crate) struct Rules {
    open: BTreeMap<u64, View>,
    slab: Option<tafl::SlabId>,
    spare: Vec<Core>,
    spare_rows: Vec<Obj<RuleRow>>,
    /// The titles of the rules that a notice can name.
    titles: BTreeMap<String, String>,
}

impl Rules {
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: PAGE.into(),
                path: Arc::from(&[][..]),
            })
        });
        Core {
            rows: e.list::<RuleRow>(),
            page: e.write(tafl::Origin::Model, |w| w.insert(page::blank_page())),
            words: e.state(slab, String::new()),
        }
    }

    fn titles_of(&mut self, list: &RuleList) {
        for rule in &list.rules {
            self.titles.insert(rule.id.clone(), rule.title.clone());
        }
    }
}

/// The name of the project at FOLDER.
fn name_of(folder: &str) -> String {
    let name = std::path::Path::new(folder).file_name();
    name.map_or_else(|| folder.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// `today 14:32`, `28 Dec`; with WITH_TIME the time also of an earlier day.
fn when(at: f64, with_time: bool) -> String {
    let at = stund::local(at as u64);
    let now = stund::local(crate::edit::now_ms() / 1000);
    let words = crate::kept::when_words(at, now);
    if with_time && at.day != now.day {
        return format!("{words} {:02}:{:02}", at.minute / 60, at.minute % 60);
    }
    words
}

/// What a changed file is to the user: its name.
fn file_of(path: &str) -> &str {
    let path = path.split('#').next().unwrap_or(path);
    path.rsplit('/').next().unwrap_or(path)
}

impl View {
    fn rules(&self) -> &[ProjectRule] {
        match &self.list {
            Some(Ok(rules)) => rules,
            _ => &[],
        }
    }

    fn rule(&self, id: &str) -> Option<&ProjectRule> {
        self.rules().iter().find(|r| r.id == id)
    }

    fn row(&self, rule: &ProjectRule) -> RuleRow {
        let open = self.open.as_deref() == Some(rule.id.as_str());
        let choice = self.choice.filter(|_| open);
        let mut row = page::blank_row();
        row.id.clone_from(&rule.id);
        row.chips = rule.chips.join(&SEP.to_string());
        row.holes = rule.holes.join(&SEP.to_string());
        row.warn = rule.changed.first().map_or_else(String::new, |file| {
            format!("{} changed: asks again", file_of(file))
        });
        row.when = format!("made {}", when(rule.at, false));
        row.says = format!("{} {}", rule.title, rule.holes.join(", "));
        if !open {
            return row;
        }
        row.open = true;
        match choice {
            Some(chosen) => {
                row.changing = true;
                let labels: Vec<&str> = rule.changes.iter().map(|c| c.label.as_str()).collect();
                row.choices = labels.join(&SEP.to_string());
                row.chosen = u32::try_from(chosen).unwrap_or(0);
                let covers = rule.changes.get(chosen).map(|c| c.covers.join("\n"));
                row.covers = covers.unwrap_or_default();
            }
            None => {
                row.made = format!("by you, {}", when(rule.at, true));
                row.also = rule.also_runs.join(" \u{b7} ");
                row.still = rule.still_asks.join(" \u{b7} ");
                row.can = rule.can.join("\n");
                row.has_change = !rule.changes.is_empty();
            }
        }
        row
    }

    fn rows(&self) -> Vec<RuleRow> {
        let mut rows = Vec::new();
        for (files, heading) in [(false, "Commands"), (true, "File changes")] {
            let mut first = true;
            for rule in self.rules().iter().filter(|r| r.files == files) {
                let mut row = self.row(rule);
                if std::mem::take(&mut first) {
                    row.heading = heading.to_owned();
                    row.below = !rows.is_empty();
                }
                rows.push(row);
            }
        }
        let mut first = true;
        for again in &self.again {
            let mut row = page::blank_row();
            row.id = format!("{AGAIN}{}", again.command);
            row.chips = again.chips.join(&SEP.to_string());
            row.holes = again.holes.join(&SEP.to_string());
            row.again = format!("{} times yes, 0 times no, in 7 days", again.times);
            row.says = format!("{} {}", again.command, row.again);
            row.open = self.again_open.as_deref() == Some(again.command.as_str());
            if std::mem::take(&mut first) {
                row.heading = "You say yes to these again and again".to_owned();
                row.below = !rows.is_empty();
            }
            rows.push(row);
        }
        rows
    }

    /// What the box under the field says of the answer.
    fn answer(&self, reading: &RuleReading, out: &mut RulesPage) {
        if let Some(wide) = &reading.too_wide {
            out.icon = "triangle-alert";
            out.head = format!(
                "\u{201c}{}\u{201d} alone is too wide for a rule",
                wide.program
            );
            out.why = format!("{} Choose the kind that you mean:", wide.why);
            out.kinds = wide
                .kinds
                .iter()
                .map(|k| {
                    let chips = k.chips.join(&SEP.to_string());
                    let holes = k.holes.join(&SEP.to_string());
                    format!("{chips}{PART}{holes}")
                })
                .collect::<Vec<_>>()
                .join(&KIND.to_string());
            out.note =
                "An agent with its own copy of the project can also change files there.".into();
            return;
        }
        if !reading.readable || reading.parts.is_empty() {
            out.icon = "triangle-alert";
            out.head = "It asks".into();
            out.why = "drgnx cannot read all of it, so it asks each time.".into();
            return;
        }
        let runs = reading
            .parts
            .iter()
            .all(|p| p.free || p.covered_by.is_some());
        out.icon = if runs {
            "circle-check"
        } else {
            "triangle-alert"
        };
        out.head = if runs {
            "It runs without a question".into()
        } else {
            "It asks".into()
        };
        let lines = reading.parts.iter().map(|part| {
            let why = match &part.covered_by {
                Some(id) => {
                    let rule = self.rule(id);
                    let named = rule.map(|r| {
                        let mut named = r.title.clone();
                        for hole in &r.holes {
                            named.push_str(", ");
                            named.push_str(hole);
                        }
                        named
                    });
                    format!("your rule \u{201c}{}\u{201d}", named.unwrap_or_default())
                }
                None if part.free => "only reads".to_owned(),
                None => match &part.why {
                    Some(why) => format!("always asks: {why}"),
                    None => "no rule allows it yet".to_owned(),
                },
            };
            format!("{}{PART}{why}", part.words.join(" "))
        });
        out.lines = lines.collect::<Vec<_>>().join(&SEP.to_string());
    }

    fn page(&self) -> RulesPage {
        let name = name_of(&self.folder);
        let mut out = page::blank_page();
        out.sub = format!(
            "In {name}, for all chats and agents. A \u{201c}never\u{201d} in the permissions always wins. Only you \
             can change this list."
        );
        out.foot = ALWAYS.to_owned();
        if self.answers > 0 {
            (out.forget, out.asks) = match self.forgets {
                true => (
                    format!(
                        "Forget your answers in {name}? The counts start again. Your rules stay."
                    ),
                    true,
                ),
                false => (
                    format!(
                        "Your answers of the last {} days are on this computer, so that drgnx can count them.",
                        self.days.max(30)
                    ),
                    false,
                ),
            };
        }
        out.none = match &self.list {
            None => "drgnx reads the list.".to_owned(),
            Some(Err(why)) => format!("drgnx cannot show the list: {why}"),
            Some(Ok(rules)) if rules.is_empty() => {
                "No rule yet. \u{201c}Allow again\u{2026}\u{201d} on the card of a question makes one.".to_owned()
            }
            Some(Ok(_)) => String::new(),
        };
        match &self.answer {
            Some((_, Ok(reading))) if !self.asked.is_empty() => {
                out.answers = true;
                self.answer(reading, &mut out);
            }
            Some((_, Err(why))) if !self.asked.is_empty() => {
                out.answers = true;
                out.icon = "triangle-alert";
                out.head = "drgnx cannot say".into();
                out.why.clone_from(why);
            }
            _ => {}
        }
        out
    }
}

/// Between the kinds of the box of a program that is too wide.
const KIND: char = '\u{1d}';

impl App {
    /// Tab TAB of window OS has the page, in the document NAME.
    pub(crate) fn bind_rules(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(v) = self.rules.open.get_mut(&tab) {
            v.os = os;
            return;
        }
        let folder = self.agents_folder(os).unwrap_or_default();
        let core = self.rules.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, core);
        let view = View {
            os,
            core,
            folder,
            list: None,
            again: Vec::new(),
            answers: 0,
            days: 0,
            again_open: None,
            forgets: false,
            open: None,
            choice: None,
            asked: String::new(),
            answer: None,
            waits: false,
            front: false,
            title: String::new(),
            drawn: page::blank_page(),
            rows: Vec::new(),
            own: Vec::new(),
        };
        self.rules.open.insert(tab, view);
    }

    /// Tab TAB is gone, and its page with it.
    pub(crate) fn unbind_rules(&mut self, tab: u64) {
        let Some(v) = self.rules.open.remove(&tab) else {
            return;
        };
        let (core, own) = (v.core, v.own);
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, core.rows, &own, &[]);
            for (_, o) in &own {
                o.update(w, |m| *m = page::blank_row());
            }
            core.page.update(w, |m| *m = page::blank_page());
            core.words.set(w, String::new());
        });
        self.rules.spare_rows.extend(own.into_iter().map(|o| o.1));
        self.rules.spare.push(core);
    }

    /// The tabs that have the page.
    pub(crate) fn rules_tabs(&self) -> Vec<u64> {
        self.rules.open.keys().copied().collect()
    }

    /// Window OS closes: its page goes.
    pub(crate) fn close_rules(&mut self, os: u64) {
        let open = self.rules.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_rules(tab);
        }
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn rules_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &self.rules.open {
            page::install(self.docs.documents(), &name(*tab), *tab, v.core);
        }
    }

    /// The tab of the page of window OS that has the keys, or that the window works in while the focus is nowhere.
    pub(crate) fn rules_at(&self, os: u64) -> Option<u64> {
        let mut open = self.rules.open.iter().filter(|(_, v)| v.os == os);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, _)| self.has_rules_keys(os, **tab))
        };
        tab.map(|(tab, _)| *tab)
    }

    fn has_rules_keys(&self, os: u64, tab: u64) -> bool {
        let docs = self.docs.docs();
        let Some(b) = docs.focused(os) else {
            return false;
        };
        let mine = [page::group, page::list, page::button];
        docs.tag(b)
            .is_some_and(|t| mine.iter().any(|f| f(tab) == t))
            || docs
                .focus_press(os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("rules."))
    }

    /// The keys of window OS go to the field of the page in tab TAB.
    pub(crate) fn keys_to_rules(&mut self, os: u64, tab: TabId) {
        let docs = self.docs.documents();
        docs.focus_field(os, &page::group(tab.0));
    }

    /// `agent.rules`: the page of the rules of this window's project.
    pub(crate) fn open_rules(&mut self, os: u64) -> villa::Result<()> {
        if self.agents_folder(os).is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is no list.",
            ));
        }
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        self.read_rules(os);
        Ok(())
    }

    /// The hub is asked for METHOD; its answer comes to the page of window OS as WRAP says.
    fn rules_call(
        &mut self,
        os: u64,
        method: &'static str,
        params: Value,
        wrap: impl FnOnce(villa::Result<Value>) -> Got + Send + 'static,
    ) {
        let Some(link) = self.link.as_ref() else {
            let gone = villa::Error::unavailable("The editor has no hub link.");
            self.command_failed_in(os, "agent.rules", &gone);
            return;
        };
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:rules", async move {
            let got = wrap(call.await);
            link.tell(Msg::Rules(Box::new(Told { os, got })));
        })
        .detach("a call of the list of rules ends with the hub's answer");
    }

    /// The page of window OS reads the list again.
    fn read_rules(&mut self, os: u64) {
        let folder = self.rules.open.values().find(|v| v.os == os);
        let Some(folder) = folder
            .map(|v| v.folder.clone())
            .filter(|_| self.link.is_some())
        else {
            return;
        };
        let params = json!({ "folder": folder });
        self.rules_call(os, "agents/rules/list", params, |v| Got::List(list_of(v)));
    }

    /// What a call of the page told; whether something that shows changed.
    pub(crate) fn rules_told(&mut self, told: &Told) -> bool {
        let os = told.os;
        match &told.got {
            Got::List(result) => {
                let (list, again, answers, days) = match result.as_ref() {
                    Ok(list) => {
                        self.rules.titles_of(list);
                        (
                            Ok(list.rules.clone()),
                            list.again.clone(),
                            list.answers,
                            list.days,
                        )
                    }
                    Err(e) => (Err(e.to_string()), Vec::new(), 0, 0),
                };
                if let Some(v) = self.rules.open.values_mut().find(|v| v.os == os) {
                    v.list = Some(list);
                    (v.again, v.answers, v.days) = (again, answers, days);
                }
            }
            Got::Tried(words, result) => {
                if let Some(v) = self.rules.open.values_mut().find(|v| v.os == os) {
                    v.waits = false;
                    let result = match result.as_ref() {
                        Ok(reading) => Ok(Box::new(reading.clone())),
                        Err(e) => Err(e.to_string()),
                    };
                    v.answer = Some((words.clone(), result));
                }
            }
            Got::Added(result) => match result.as_ref() {
                Ok(list) => {
                    self.rules_added(list);
                    self.read_rules(os);
                }
                Err(e) => {
                    self.command_failed_in(os, "agent.rules", e);
                }
            },
            Got::Removed(id, result) => match result.as_ref() {
                Ok(true) => {
                    self.say_removed(id);
                    self.read_rules(os);
                }
                Ok(false) => self.read_rules(os),
                Err(e) => {
                    self.command_failed_in(os, "rules.remove", e);
                }
            },
            Got::Restored(result) => {
                if let Err(e) = result.as_ref() {
                    self.command_failed_in(os, "rules.restore", e);
                }
                self.read_rules(os);
            }
        }
        self.sync_rules()
    }

    /// One notice for each rule that was made, with a button that takes it back.
    pub(crate) fn rules_added(&mut self, list: &RuleList) {
        self.rules.titles_of(list);
        for rule in list.rules.iter().filter(|r| list.added.contains(&r.id)) {
            let name = name_of(&rule.path);
            let words = format!("Allowed in {name}: {}", rule.title);
            self.rules_notice_of(words, format!("{REMOVE}{}", rule.id), "Remove", &rule.id);
        }
    }

    fn say_removed(&mut self, id: &str) {
        let title = self.rules.titles.get(id).cloned().unwrap_or_default();
        let words = format!("Removed: {title}");
        self.rules_notice_of(words, format!("{RESTORE}{id}"), "Undo", id);
    }

    fn rules_notice_of(&mut self, words: String, action: String, label: &str, id: &str) {
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Info,
            title: words,
            actions: vec![Action {
                id: action,
                label: label.to_owned(),
            }],
            key: Some(DedupTag(format!("rules:{id}"))),
            ..Notice::default()
        });
    }

    /// The button ACTION of a notice of a rule, pressed in window OS.
    pub(crate) fn rules_notice(&mut self, os: u64, action: &str) -> Changed {
        if let Some(id) = action.strip_prefix(REMOVE) {
            self.remove_rule(os, id.to_owned());
        } else if let Some(id) = action.strip_prefix(RESTORE) {
            let params = json!({ "id": id });
            self.rules_call(os, "agents/rules/restore", params, |v| {
                Got::Restored(done_of(v))
            });
        }
        self.all_dirty()
    }

    fn remove_rule(&mut self, os: u64, id: String) {
        let params = json!({ "id": id });
        self.rules_call(os, "agents/rules/remove", params, move |v| {
            Got::Removed(id, done_of(v))
        });
    }

    /// The command ID on the row ARG was pressed in window OS.
    pub(crate) fn rules_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let done = self.rules_act(os, id, arg);
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The command ID of the page in window OS, on the row ARG or on the open one.
    pub(crate) fn rules_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let here = self.rules.open.iter().find(|(_, v)| v.os == os);
        let Some(tab) = self.rules_at(os).or(here.map(|(tab, _)| *tab)) else {
            return Err(villa::Error::invalid(
                "The list is not open in this window.",
            ));
        };
        let row = arg.or_else(|| {
            let docs = self.docs.docs();
            docs.chosen_item(&mut self.engine, os, &page::group(tab))
        });
        let Some(v) = self.rules.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        let at = row.and_then(|o| v.own.iter().position(|(_, mine)| mine.erase() == o));
        let pressed = at.and_then(|i| v.rows.get(i)).map(|r| r.id.clone());
        let open = v.open.clone();
        match id {
            "rules.choose" => {
                let next = pressed.filter(|id| open.as_ref() != Some(id));
                (v.open, v.choice) = (next, None);
            }
            "rules.close" if v.choice.take().is_some() => {}
            "rules.close" => {
                if v.open.take().is_none() {
                    self.close_now(os, TabId(tab))
                        .map_err(|r| villa::Error::refused(r.to_string()))?;
                }
            }
            "rules.change" => {
                let rule = open.as_deref().and_then(|id| v.rule(id));
                v.choice = rule.and_then(|r| r.changes.iter().position(|c| c.current));
            }
            "rules.choice-0" | "rules.choice-1" | "rules.choice-2" | "rules.choice-3" => {
                let n = id.rsplit('-').next().and_then(|n| n.parse().ok());
                if v.choice.is_some() {
                    v.choice = n;
                }
            }
            "rules.keep" => v.choice = None,
            "rules.save" => {
                let rule = open.as_deref().and_then(|id| v.rule(id));
                let change = rule.zip(v.choice).and_then(|(r, i)| r.changes.get(i));
                let Some((rule, change)) = rule.zip(change) else {
                    return Ok(Changed::Nothing);
                };
                if !change.current {
                    let mut params = json!({
                        "folder": v.folder,
                        "replace": rule.id,
                        "only_this": change.only_this,
                    });
                    if let Some(files) = &change.files {
                        params["files"] = json!(files);
                    }
                    (v.open, v.choice) = (None, None);
                    self.rules_call(os, "agents/rules/add", params, |v| Got::Added(list_of(v)));
                } else {
                    v.choice = None;
                }
            }
            "rules.remove" => {
                let Some(id) = open else {
                    return Ok(Changed::Nothing);
                };
                (v.open, v.choice) = (None, None);
                self.remove_rule(os, id);
            }
            "rules.again" => {
                let command = pressed.as_deref().and_then(|id| id.strip_prefix(AGAIN));
                v.again_open = command.map(str::to_owned);
            }
            "rules.again-close" => v.again_open = None,
            "rules.again-allow" => {
                let Some(command) = v.again_open.take() else {
                    return Ok(Changed::Nothing);
                };
                // the row says that an agent which writes its own copy is in the rule
                let params = json!({ "folder": v.folder, "command": command, "writes": true });
                self.rules_call(os, "agents/rules/add", params, |v| Got::Added(list_of(v)));
            }
            "rules.forget" => v.forgets = true,
            "rules.forget-no" => v.forgets = false,
            "rules.forget-yes" => {
                v.forgets = false;
                let params = json!({ "folder": v.folder });
                self.rules_call(os, "agents/rules/forget", params, |v| Got::List(list_of(v)));
            }
            "rules.allow-0" | "rules.allow-1" | "rules.allow-2" | "rules.allow-3" => {
                let n: usize = id
                    .rsplit('-')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let wide = v.answer.as_ref().and_then(|(_, r)| r.as_ref().ok());
                let kind = wide.and_then(|r| r.too_wide.as_ref()?.kinds.get(n).cloned());
                let Some(kind) = kind else {
                    return Ok(Changed::Nothing);
                };
                // the box says that an agent which writes its own copy is in the rule
                let params = json!({
                    "folder": v.folder,
                    "command": kind.command,
                    "writes": true,
                });
                let core = v.core;
                self.engine
                    .write(tafl::Origin::User, |w| core.words.set(w, String::new()));
                self.rules_call(os, "agents/rules/add", params, |v| Got::Added(list_of(v)));
            }
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        self.sync_rules();
        Ok(self.all_dirty())
    }

    /// The key EV in window OS, when its keys are in the page; none when the page does nothing of its own with it.
    pub(crate) fn rules_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let tab = self.rules_at(os)?;
        let plain = !ev.ctrl && !ev.alt && !ev.sup && !ev.shift;
        let named = match ev.key {
            KeyCode::Named(n) if plain => Some(n),
            _ => None,
        };
        let docs = self.docs.documents();
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        let list = at.is_some_and(|t| *t == page::list(tab));
        match named {
            Some(Named::Enter) if list => return Some(self.rules_press(os, "rules.choose", None)),
            Some(Named::Escape) => return Some(self.rules_press(os, "rules.close", None)),
            _ => {}
        }
        self.run_chord(b, os, ev)
    }

    /// Each page shows what is so now; whether one of them changed.
    pub(crate) fn sync_rules(&mut self) -> bool {
        let mut changed = false;
        let mut titles = Vec::new();
        for tab in self.rules_tabs() {
            let Some(mut v) = self.rules.open.remove(&tab) else {
                continue;
            };
            let os = v.os;
            let front = self.current_tab(os) == Some(TabId(tab));
            // the tab comes back: the list may have changed by a card
            let back = front && !v.front && v.list.is_some();
            v.front = front;
            let moves = !v.front && self.has_rules_keys(os, tab);
            v.front |= moves;
            let words = self.engine.peek(v.core.words).trim().to_owned();
            if words.is_empty() {
                (v.asked, v.answer) = (String::new(), None);
            } else if words != v.asked && !v.waits && self.link.is_some() {
                v.asked.clone_from(&words);
                v.waits = true;
                let params = json!({ "folder": v.folder, "command": words });
                self.rules_call(os, "agents/rules/try", params, move |v| {
                    Got::Tried(words, reading_of(v))
                });
            }
            changed |= moves | self.sync_rules_view(&mut v);
            let title = format!("Allowed in {}", name_of(&v.folder));
            if !v.folder.is_empty() && title != v.title {
                v.title.clone_from(&title);
                titles.push((os, tab, title));
            }
            self.rules.open.insert(tab, v);
            if moves {
                self.work_in_tab(os, TabId(tab));
            }
            if back {
                self.read_rules(os);
            }
        }
        // after the loop: a change of a tab binds the page again, which must find it
        for (os, tab, title) in titles {
            let fields = TabFields {
                title: Some(title),
                ..TabFields::default()
            };
            let named = self.intent(os, |d, _| d.update_tab(TabId(tab), fields).map(|_| ()));
            if let Err(why) = named {
                tracing::debug!("the tab of the rules has no name: {why}");
            }
        }
        changed
    }

    fn sync_rules_view(&mut self, v: &mut View) -> bool {
        let mut changed = false;
        let rows = v.rows();
        if rows != v.rows {
            v.rows.clone_from(&rows);
            self.write_rules_rows(v, rows);
            changed = true;
        }
        let page = v.page();
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        changed
    }

    fn write_rules_rows(&mut self, v: &mut View, rows: Vec<RuleRow>) {
        let (spare, list) = (&mut self.rules.spare_rows, v.core.rows);
        let old = std::mem::take(&mut v.own);
        v.own = self.engine.write(tafl::Origin::Model, |w| {
            let mut own = Vec::with_capacity(rows.len());
            for (i, row) in rows.into_iter().enumerate() {
                let held = old.get(i).map(|(_, o)| *o).or_else(|| spare.pop());
                let o = match held {
                    Some(o) => {
                        o.update(w, |m| *m = row);
                        o
                    }
                    None => w.insert(row),
                };
                own.push((i as u64, o));
            }
            crate::models::order(w, list, &old, &own);
            for (_, o) in old.iter().skip(own.len()) {
                o.update(w, |m| *m = page::blank_row());
                spare.push(*o);
            }
            own
        });
    }

    /// RULES are the list of window OS, the row OPEN of them is open, the field holds WORDS and the hub's answer to them
    /// is ANSWER: a picture's own (`drgnx scene`), with no hub.
    pub(crate) fn hold_made_rules(
        &mut self,
        os: u64,
        rules: Vec<ProjectRule>,
        open: Option<String>,
        asked: Option<(String, RuleReading)>,
    ) {
        let Some(v) = self.rules.open.values_mut().find(|v| v.os == os) else {
            return;
        };
        (v.list, v.open) = (Some(Ok(rules)), open);
        if let Some((words, reading)) = asked {
            let core = v.core;
            v.asked.clone_from(&words);
            v.answer = Some((words.clone(), Ok(Box::new(reading))));
            self.engine
                .write(tafl::Origin::User, |w| core.words.set(w, words));
        }
        self.sync_rules();
    }

    /// The group "again and again" of the list of window OS is AGAIN and the hub holds ANSWERS answers: a picture's own.
    pub(crate) fn hold_made_again(&mut self, os: u64, again: Vec<RuleAgain>, answers: u32) {
        let Some(v) = self.rules.open.values_mut().find(|v| v.os == os) else {
            return;
        };
        (v.again, v.answers) = (again, answers);
        self.sync_rules();
    }

    /// What the page of window OS shows, for a test and a picture: the head of the answer (empty without one) and each
    /// row.
    #[doc(hidden)]
    pub fn rules_rows(&self, os: u64) -> Option<(String, Vec<String>)> {
        let v = self.rules.open.values().find(|v| v.os == os)?;
        let rows = v.rows.iter().map(|r| {
            let chips = r.chips.replace(SEP, " ");
            let holes = r.holes.replace(SEP, ", ");
            format!("{chips} [{holes}]")
        });
        Some((v.drawn.head.clone(), rows.collect()))
    }
}

macro_rules! rules_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({ "rules": $id })),
        }
    };
}

rules_command!(
    "rules.choose",
    "Open the rule",
    "Show all of the rule that was clicked, or close it."
);
rules_command!(
    "rules.change",
    "Change the rule",
    "Show the other widths of the rule."
);
rules_command!(
    "rules.choice-0",
    "The first choice",
    "Choose the first width of the rule."
);
rules_command!(
    "rules.choice-1",
    "The second choice",
    "Choose the second width of the rule."
);
rules_command!(
    "rules.choice-2",
    "The third choice",
    "Choose the third width of the rule."
);
rules_command!(
    "rules.choice-3",
    "The fourth choice",
    "Choose the fourth width of the rule."
);
rules_command!(
    "rules.save",
    "Save the change",
    "The new rule takes the place of the old one."
);
rules_command!("rules.keep", "Keep the rule", "Leave the rule as it is.");
rules_command!(
    "rules.again",
    "Allow in this project",
    "Show what a rule for this command would give."
);
rules_command!(
    "rules.again-allow",
    "Allow the command",
    "Make the rule of the project for this command."
);
rules_command!(
    "rules.again-close",
    "Not now",
    "Close the row of the command."
);
rules_command!(
    "rules.forget",
    "Forget the answers",
    "Ask once, and then remove the commands of your answers in this project."
);
rules_command!(
    "rules.forget-yes",
    "Forget them",
    "Remove the commands of your answers in this project. The rules stay."
);
rules_command!("rules.forget-no", "Keep them", "Keep your answers.");
rules_command!(
    "rules.remove",
    "Remove the rule",
    "Take the rule back. It can be undone."
);
rules_command!(
    "rules.allow-0",
    "Allow the first kind",
    "Allow this kind of command in this project."
);
rules_command!(
    "rules.allow-1",
    "Allow the second kind",
    "Allow this kind of command in this project."
);
rules_command!(
    "rules.allow-2",
    "Allow the third kind",
    "Allow this kind of command in this project."
);
rules_command!(
    "rules.allow-3",
    "Allow the fourth kind",
    "Allow this kind of command in this project."
);
rules_command!(
    "rules.close",
    "Leave the list",
    "Close the open rule, or the list."
);
