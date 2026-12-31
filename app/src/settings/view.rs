//! The settings page (docs/guide/settings.md, "The page"): the state of each open page and what it asks the hub. The hub
//! is the one writer of the settings files; a page shows what the hub last answered and asks again after each change.
//! With no hub it shows the editor's own settings, from the registry in the program.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lykill::{KeyCode, KeyEvent, Named};
use mynd::{Chosen, Given};
use runstav::methods::settings::{
    Cannot, Choice, FileProblem, ListAnswer, Listed, ListedLayer, SetDone,
};
use serde_json::{Value, json};
use skipan::{Level, Scope};
use smidja::{How, OpenOpts, Ref, TabId};
use tafl::{AnyObj, Obj};

use super::find::{self, Query};
use super::page::{self, Control, Core, Group, Head, Row, Shape};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "settings";

/// The places a change can go to, in the order of the choice.
const PLACES: [(&str, &str); 4] = [
    ("user", "User"),
    ("machine", "Machine"),
    ("project-local", "Project"),
    ("project", "Shared"),
];
/// The groups in the order of the page; a group that is not here comes after them.
const GROUPS: [&str; 9] = [
    "Editor",
    "Files",
    "Agents",
    "Workbench",
    "Look",
    "Keys",
    "Extensions",
    "Runners",
    "Storage",
];
/// The start of the key of a setting of a kind of text.
const TEXT: &str = "font.";
/// The setting whose row also has the model of the AI text.
const AI: &str = "completion.ai";
/// The start of the id of the head of a kind of text.
const KIND: &str = "kind:";
/// The rows of one call of the list.
const ASKED: u32 = 256;

/// What a page shows, for a test: the chosen place, the strip, and each row's id and value.
pub type PageShows = (u64, String, Vec<(String, String)>);

/// What the hub answered to a call of a page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Got {
    List(Arc<villa::Result<(Vec<Listed>, Vec<FileProblem>)>>),
    /// The change of this key was written, or not.
    Wrote(String, Arc<villa::Result<SetDone>>),
}

/// A [`Got`] of the page in tab `tab`.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    tab: u64,
    got: Got,
}

struct View {
    os: u64,
    core: Core,
    /// The folder of the window's project; none: the window has none.
    folder: Option<PathBuf>,
    listed: Vec<Listed>,
    problems: Vec<FileProblem>,
    /// Why the rows are the editor's own: the hub is away.
    away: bool,
    place: usize,
    group: Option<String>,
    /// The kinds of text whose rows show.
    kinds: BTreeSet<String>,
    /// The hub's words about the last change of a key.
    refused: BTreeMap<String, String>,
    front: bool,
    head: Head,
    rows: Vec<Row>,
    own: Vec<(u64, Obj<Row>)>,
    groups: Vec<Group>,
    own_groups: Vec<(u64, Obj<Group>)>,
}

/// The pages of all windows, by their tab.
#[derive(Default)]
pub(crate) struct Pages {
    open: BTreeMap<u64, View>,
    slab: Option<tafl::SlabId>,
    spare: Vec<Core>,
    spare_rows: Vec<Obj<Row>>,
    spare_groups: Vec<Obj<Group>>,
    /// The changes made with no hub, for the next turn: the editor keeps them.
    offline: Vec<(u64, String, Value)>,
}

impl Pages {
    fn core(&mut self, e: &mut tafl::Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: "settings-pages".into(),
                path: std::sync::Arc::from(&[][..]),
            })
        });
        Core {
            head: e.write(tafl::Origin::Model, |w| w.insert(page::blank_head())),
            rows: e.list::<Row>(),
            groups: e.list::<Group>(),
            words: e.state(slab, String::new()),
        }
    }
}

/// The value of a row as words.
fn words_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "on".to_owned(),
        Value::Bool(false) => "off".to_owned(),
        Value::Array(a) => format!("{} entries", a.len()),
        Value::Object(o) => format!("{} entries", o.len()),
        other => other.to_string(),
    }
}

fn level_words(level: &str) -> &str {
    PLACES
        .iter()
        .find(|(l, _)| *l == level)
        .map_or(level, |(_, w)| *w)
}

fn control_of(row: &Listed) -> Control {
    match row.kind.as_str() {
        "bool" => Control::Switch,
        "int" => Control::Whole,
        "float" => Control::Number,
        "str" if row.choices.is_empty() => Control::Text,
        "str" => Control::Choice,
        _ => Control::File,
    }
}

/// The head of the kind of text that ROW is of, such as `code`.
fn kind_of(row: &Listed) -> Option<&str> {
    row.key.strip_prefix(TEXT)?.split('.').next()
}

/// Where a row stands: its group, its kind of text (Code and Interface first), and its key.
fn order(row: &Listed) -> (usize, usize, String, String) {
    let group = GROUPS
        .iter()
        .position(|g| *g == row.group)
        .unwrap_or(GROUPS.len());
    let kind = kind_of(row);
    let first = match kind {
        None => 0,
        Some("code") => 1,
        Some("ui") => 2,
        Some(_) => 3,
    };
    (
        group,
        first,
        kind.unwrap_or_default().to_owned(),
        row.key.clone(),
    )
}

/// The row of LISTED on a page whose place is PLACE.
fn row_of(listed: &Listed, place: &str) -> Row {
    let cannot: Option<&Cannot> = listed.cannot.iter().find(|c| c.level == place);
    let changed: Vec<&str> = listed
        .layers
        .iter()
        .filter(|l| l.level != "default")
        .map(|l| level_words(&l.level))
        .collect();
    let wins: Option<&ListedLayer> = listed.layers.first();
    let effective = wins
        .filter(|l| l.level != place && l.level != "default")
        .map(|l| {
            let at = match (&l.file, l.line) {
                (Some(f), Some(n)) => format!(" ({f}:{n})"),
                (Some(f), None) => format!(" ({f})"),
                _ => String::new(),
            };
            format!(
                "Effective: {} from {}{at}",
                words_of(&l.value),
                level_words(&l.level)
            )
        });
    let bound = |b: Option<f64>| b.map_or_else(String::new, |b| b.to_string());
    Row {
        id: listed.key.clone(),
        doc: listed.doc.clone(),
        shape: Shape {
            control: if cannot.is_some() {
                Control::None
            } else {
                control_of(listed)
            },
            title: listed.title.clone(),
            unit: listed.unit.clone(),
            choices: listed
                .choices
                .iter()
                .map(|c| (c.value.clone(), c.words.clone()))
                .collect(),
            min: bound(listed.min),
            max: bound(listed.max),
        },
        value: words_of(&listed.value),
        number: listed.value.as_f64().unwrap_or_default(),
        on: listed.value.as_bool().unwrap_or_default(),
        changed: if changed.is_empty() {
            String::new()
        } else {
            format!("Modified in {}", changed.join(", "))
        },
        effective: effective.unwrap_or_default(),
        reset: listed.layers.iter().any(|l| l.level == place),
        cannot: cannot.map(|c| c.why.clone()).unwrap_or_default(),
        ..page::blank_row()
    }
}

/// The editor's own settings, from the registry in the program: what a page shows with no hub.
fn own_rows(settings: &skipan::Settings) -> Vec<Listed> {
    let snap = settings.snapshot();
    let scope = Scope::default();
    let mut out = Vec::new();
    for key in snap.keys() {
        let Some(facts) = settings.facts(key) else {
            continue;
        };
        let (Ok(value), Ok(levels)) = (snap.value_in(key, &scope), snap.levels_in(key, &scope))
        else {
            continue;
        };
        out.push(Listed {
            key: key.to_owned(),
            title: facts.title.clone(),
            group: facts.group.clone(),
            words: facts.words.clone(),
            unit: facts.unit.clone(),
            choices: facts
                .choices
                .iter()
                .map(|(value, words)| Choice {
                    value: value.clone(),
                    words: words.clone(),
                })
                .collect(),
            reach: facts.reach.name().to_owned(),
            kind: format!("{:?}", facts.kind).to_lowercase(),
            doc: facts.doc.clone(),
            min: facts.min,
            max: facts.max,
            value,
            layers: levels
                .into_iter()
                .map(|(value, from)| ListedLayer {
                    level: match from.level {
                        Level::BuiltIn => "default".to_owned(),
                        other => other.name().to_owned(),
                    },
                    value,
                    file: None,
                    line: None,
                })
                .collect(),
            cannot: Vec::new(),
        });
    }
    out
}

impl View {
    fn place_word(&self) -> &'static str {
        PLACES.get(self.place).map_or("user", |p| p.0)
    }

    /// The head, the rows and the groups that show now, for the search WORDS.
    fn show(&self, words: &str) -> (Head, Vec<Row>, Vec<Group>) {
        let query = Query::of(words);
        let place = self.place_word();
        let mut found: Vec<&Listed> = self
            .listed
            .iter()
            .filter(|r| query.shows(r, place))
            .collect();
        found.sort_by_cached_key(|r| order(r));
        let mut counts: Vec<(&str, u64)> = Vec::new();
        for r in &found {
            match counts.iter_mut().find(|(g, _)| *g == r.group) {
                Some((_, n)) => *n += 1,
                None => counts.push((&r.group, 1)),
            }
        }
        let chosen = self
            .group
            .as_deref()
            .filter(|g| counts.iter().any(|(c, _)| c == g));
        let groups = counts
            .iter()
            .map(|(name, count)| Group {
                name: (*name).to_owned(),
                count: *count,
                on: Some(*name) == chosen,
            })
            .collect();
        let mut rows = Vec::new();
        let mut last_group = "";
        let mut last_kind = "";
        for r in found.iter().filter(|r| chosen.is_none_or(|g| r.group == g)) {
            let heading = if r.group == last_group {
                String::new()
            } else {
                last_group = &r.group;
                r.group.clone()
            };
            // a search shows each row that it finds: no row is behind the head of its kind
            let kind = kind_of(r).filter(|_| query.is_empty());
            if let Some(kind) = kind {
                let open = self.kinds.contains(kind);
                if kind != last_kind {
                    last_kind = kind;
                    let title = r.title.split(':').next().unwrap_or(kind).to_owned();
                    rows.push(Row {
                        id: format!("{KIND}{kind}"),
                        heading: heading.clone(),
                        shape: Shape {
                            control: Control::Kind,
                            title,
                            ..Shape::default()
                        },
                        open,
                        ..page::blank_row()
                    });
                }
                if !open {
                    continue;
                }
            }
            let mut row = row_of(r, place);
            if kind.is_none() {
                row.heading = heading;
            }
            row.refused = self.refused.get(&r.key).cloned().unwrap_or_default();
            rows.push(row);
        }
        let mut strip = Vec::new();
        if self.away {
            strip.push("The hub is not running. Changes hold until you close drgnx.".to_owned());
        }
        for p in &self.problems {
            strip.push(format!("{} cannot be read: {}", p.file, p.why));
        }
        let none = if !rows.is_empty() || self.listed.is_empty() {
            String::new()
        } else if words.trim() == "@modified" {
            "You changed no setting.".to_owned()
        } else {
            "No setting matches.".to_owned()
        };
        let near = if none.is_empty() {
            String::new()
        } else {
            find::nearest(&self.listed, words)
                .unwrap_or_default()
                .to_owned()
        };
        let head = Head {
            place: self.place as u64,
            project: self.folder.is_some(),
            strip: strip.join(" "),
            none,
            near,
        };
        (head, rows, groups)
    }
}

impl App {
    /// Tab TAB of window OS has the page, in the document NAME.
    pub(crate) fn bind_settings(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(v) = self.setpages.open.get_mut(&tab) {
            v.os = os;
            return;
        }
        let core = self.setpages.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, core);
        let view = View {
            os,
            core,
            folder: self.root_at(os).map(Path::to_path_buf),
            listed: Vec::new(),
            problems: Vec::new(),
            away: false,
            place: 0,
            group: None,
            kinds: BTreeSet::new(),
            refused: BTreeMap::new(),
            front: false,
            head: page::blank_head(),
            rows: Vec::new(),
            own: Vec::new(),
            groups: Vec::new(),
            own_groups: Vec::new(),
        };
        self.setpages.open.insert(tab, view);
        self.read_settings(tab);
        // the open command ran before the page was made: its search takes the keys now, when nothing else has them
        if self.current_tab(os) == Some(TabId(tab)) && self.keys_free(os, false) {
            self.keys_to_settings(os, TabId(tab));
        }
    }

    /// Tab TAB is gone, and its page with it.
    pub(crate) fn unbind_settings(&mut self, tab: u64) {
        let Some(v) = self.setpages.open.remove(&tab) else {
            return;
        };
        let (core, own, own_groups) = (v.core, v.own, v.own_groups);
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, core.rows, &own, &[]);
            crate::models::order(w, core.groups, &own_groups, &[]);
            for (_, o) in &own {
                o.update(w, |m| *m = page::blank_row());
            }
            for (_, o) in &own_groups {
                o.update(w, |m| *m = page::blank_group());
            }
            core.head.update(w, |m| *m = page::blank_head());
            core.words.set(w, String::new());
        });
        self.setpages
            .spare_rows
            .extend(own.into_iter().map(|o| o.1));
        self.setpages
            .spare_groups
            .extend(own_groups.into_iter().map(|o| o.1));
        self.setpages.spare.push(core);
    }

    /// The tabs that have the page.
    pub(crate) fn settings_tabs(&self) -> Vec<u64> {
        self.setpages.open.keys().copied().collect()
    }

    /// Window OS closes: its page goes.
    pub(crate) fn close_settings(&mut self, os: u64) {
        let open = self.setpages.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_settings(tab);
        }
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn settings_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &self.setpages.open {
            page::install(self.docs.documents(), &name(*tab), *tab, v.core);
        }
    }

    /// The tab of the page of window OS that has the keys, or that the window works in while the focus is nowhere.
    pub(crate) fn settings_at(&self, os: u64) -> Option<u64> {
        let mut open = self.setpages.open.iter().filter(|(_, v)| v.os == os);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, _)| self.has_settings_keys(os, **tab))
        };
        tab.map(|(tab, _)| *tab)
    }

    fn has_settings_keys(&self, os: u64, tab: u64) -> bool {
        let docs = self.docs.docs();
        let Some(b) = docs.focused(os) else {
            return false;
        };
        let mine = format!("settings:{tab}");
        docs.tag(b)
            .is_some_and(|t| t == mine || t.starts_with(&format!("{mine}:")))
            || docs
                .focus_press(os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("settings."))
    }

    /// The keys of window OS go to the search of the page in tab TAB.
    pub(crate) fn keys_to_settings(&mut self, os: u64, tab: TabId) {
        let docs = self.docs.documents();
        docs.focus_field(os, &page::group(tab.0));
    }

    /// `settings.open`: the settings, in a tab of window OS. A second use shows the tab that is open there.
    pub(crate) fn open_settings(&mut self, os: u64) -> villa::Result<()> {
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
        Ok(())
    }

    /// [`App::settings_changed`] for a test that changes a value with no file.
    #[doc(hidden)]
    pub fn settings_changed_for_test(&mut self) {
        self.settings_changed();
    }

    /// Each open page asks for its rows again: a settings file changed.
    pub(crate) fn settings_changed(&mut self) {
        for tab in self.settings_tabs() {
            self.read_settings(tab);
        }
    }

    /// The page in tab TAB reads the list: from the hub, else from the registry in the program.
    fn read_settings(&mut self, tab: u64) {
        let ready = self
            .link
            .as_ref()
            .filter(|l| l.hub().state().is_ready())
            .cloned();
        let Some(link) = ready else {
            let own = own_rows(self.settings.skipan());
            if let Some(v) = self.setpages.open.get_mut(&tab) {
                (v.listed, v.problems, v.away) = (own, Vec::new(), true);
            }
            return;
        };
        let Some(v) = self.setpages.open.get_mut(&tab) else {
            return;
        };
        v.away = false;
        let project = v.folder.clone();
        let pool = link.pool().clone();
        pool.spawn("app:settings-list", async move {
            let mut rows = Vec::new();
            let mut cursor = Value::Null;
            let got = loop {
                let mut params = json!({ "limit": ASKED });
                if let Some(p) = &project {
                    params["project"] = json!(p);
                }
                if !cursor.is_null() {
                    params["cursor"] = cursor.clone();
                }
                let call = link
                    .hub()
                    .call::<_, ListAnswer>("settings/list", &params, DEADLINE);
                match call.await {
                    Ok(answer) => {
                        rows.extend(answer.settings);
                        match answer.page.next {
                            Some(next) => cursor = json!(next),
                            None => break Ok((rows, answer.problems)),
                        }
                    }
                    Err(e) => break Err(e),
                }
            };
            let got = Got::List(Arc::new(got));
            link.tell(Msg::SettingsPage(Box::new(Told { tab, got })));
        })
        .detach("a read of the settings ends with the hub's answer");
    }

    /// What a call of a page told; whether something that shows changed.
    pub(crate) fn settings_told(&mut self, told: &Told) -> bool {
        let Some(v) = self.setpages.open.get_mut(&told.tab) else {
            return false;
        };
        match &told.got {
            Got::List(result) => match result.as_ref() {
                Ok((rows, problems)) => {
                    v.listed.clone_from(rows);
                    v.problems.clone_from(problems);
                    if rows.iter().any(|r| r.key == AI) {
                        self.ai_model_ask();
                    }
                }
                Err(e) => {
                    let os = v.os;
                    self.command_failed_in(os, "settings.open", e);
                }
            },
            Got::Wrote(key, result) => {
                match result.as_ref() {
                    Ok(_) => {
                        v.refused.remove(key);
                        // a value that an earlier failed save left in the editor's memory would hide this one
                        self.settings.skipan().clear_override(key);
                    }
                    Err(e) => {
                        v.refused.insert(key.clone(), e.to_string());
                    }
                }
                self.read_settings(told.tab);
            }
        }
        self.sync_settings()
    }

    /// Ask the hub to write METHOD with PARAMS for KEY of the page in tab TAB.
    fn write_setting(&mut self, tab: u64, method: &'static str, key: String, params: Value) {
        let Some(link) = self.link.clone().filter(|l| l.hub().state().is_ready()) else {
            if let Some(v) = self.setpages.open.get_mut(&tab) {
                v.refused
                    .insert(key, "The hub is away, so nothing was changed.".to_owned());
            }
            return;
        };
        let call = link.hub().call::<_, SetDone>(method, &params, DEADLINE);
        let pool = link.pool().clone();
        pool.spawn("app:settings-write", async move {
            let got = Got::Wrote(key, Arc::new(call.await));
            link.tell(Msg::SettingsPage(Box::new(Told { tab, got })));
        })
        .detach("a write ends with the hub's answer");
    }

    /// KEY of the page in tab TAB gets VALUE at the page's place. With no hub the editor keeps it until it ends.
    fn set_value(&mut self, tab: u64, key: &str, value: Value) {
        let Some(v) = self.setpages.open.get(&tab) else {
            return;
        };
        if v.away {
            self.setpages.offline.push((tab, key.to_owned(), value));
            return;
        }
        let mut params = json!({ "key": key, "value": value, "level": v.place_word() });
        if let Some(folder) = v.folder.as_ref().filter(|_| v.place >= 2) {
            params["project"] = json!(folder);
        }
        self.write_setting(tab, "settings/set", key.to_owned(), params);
    }

    fn reset_value(&mut self, tab: u64, key: &str) {
        let Some(v) = self.setpages.open.get(&tab) else {
            return;
        };
        let mut params = json!({ "key": key, "level": v.place_word() });
        if let Some(folder) = v.folder.as_ref().filter(|_| v.place >= 2) {
            params["project"] = json!(folder);
        }
        self.write_setting(tab, "settings/unset", key.to_owned(), params);
    }

    /// The choices and the numbers that the controls of the pages gave, and the changes made with no hub. Whether there
    /// was one.
    pub(crate) fn take_settings(&mut self, b: &saman::Blocking) -> bool {
        let windows: BTreeSet<u64> = self.setpages.open.values().map(|v| v.os).collect();
        let given: Vec<Given> = windows
            .into_iter()
            .flat_map(|os| self.docs.documents().take_given(os))
            .collect();
        let did = !given.is_empty() || !self.setpages.offline.is_empty();
        for g in given {
            let found = self.setpages.open.iter().find_map(|(tab, v)| {
                let at = v
                    .own
                    .iter()
                    .position(|(_, o)| Some(o.erase()) == g.argument)?;
                let id = v.rows.get(at)?.id.clone();
                let kind = v.listed.iter().find(|r| r.key == id)?.kind.clone();
                Some((*tab, id, kind))
            });
            let Some((tab, key, kind)) = found else {
                continue;
            };
            let value = match g.value {
                Chosen::Choice(c) => json!(c),
                // a whole number is written with no part after the point
                Chosen::Number(n) if kind == "int" => {
                    format!("{n}").parse::<Value>().unwrap_or_else(|_| json!(n))
                }
                Chosen::Number(n) => json!(n),
            };
            self.set_value(tab, &key, value);
        }
        for (tab, key, value) in std::mem::take(&mut self.setpages.offline) {
            let os = self.setpages.open.get(&tab).map(|v| v.os);
            if let (Some(os), Err(e)) = (os, self.settings.change(b, &key, value)) {
                self.command_failed_in(os, "settings.open", &e);
            }
            self.read_settings(tab);
        }
        did
    }

    /// The command ID was run in window OS, on the row ARG.
    pub(crate) fn settings_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let done = if id == "settings.open" {
            self.open_settings(os).map(|()| self.all_dirty())
        } else {
            self.settings_act(os, id, arg)
        };
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The file of the page's place, or of the level that the row ROW's value comes from.
    fn settings_file(&self, tab: u64, key: Option<&str>) -> Option<(PathBuf, u32)> {
        let v = self.setpages.open.get(&tab)?;
        let row = key.and_then(|k| v.listed.iter().find(|r| r.key == k));
        let layer = row.and_then(|r| r.layers.first().filter(|l| l.file.is_some()));
        if let Some(l) = layer {
            return Some((PathBuf::from(l.file.as_ref()?), l.line.unwrap_or(1)));
        }
        let path = match v.place_word() {
            "user" => stig::config().join(skipan::USER_FILE),
            "machine" => stig::config().join(skipan::MACHINE_FILE),
            "project" => v.folder.as_ref()?.join(".drgnx").join("settings.toml"),
            _ => return None,
        };
        Some((path, 1))
    }

    fn open_settings_file(&mut self, os: u64, tab: u64, key: Option<&str>) -> villa::Result<()> {
        let Some((path, line)) = self.settings_file(tab, key) else {
            return Err(villa::Error::invalid(
                "This place has no file yet: change a setting there first.",
            ));
        };
        self.open_at_line(os, &path, line)
    }

    /// The command ID of the page in window OS, on the row ARG or on the chosen one.
    pub(crate) fn settings_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let here = self.setpages.open.iter().find(|(_, v)| v.os == os);
        let Some(tab) = self.settings_at(os).or(here.map(|(tab, _)| *tab)) else {
            return Err(villa::Error::invalid(
                "The settings are not open in this window.",
            ));
        };
        let row = arg.or_else(|| {
            let docs = self.docs.docs();
            docs.chosen_item(&mut self.engine, os, &page::group(tab))
        });
        let Some(v) = self.setpages.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        let at = row.and_then(|o| v.own.iter().position(|(_, mine)| mine.erase() == o));
        let at_row = at.and_then(|i| v.rows.get(i)).cloned();
        let group = row.and_then(|o| v.own_groups.iter().position(|(_, g)| g.erase() == o));
        let key = at_row.as_ref().map(|r| r.id.clone());
        match id {
            "settings.group" => {
                let name = group.and_then(|i| v.groups.get(i)).map(|g| g.name.clone());
                v.group = name.filter(|n| v.group.as_ref() != Some(n));
            }
            "settings.next-group" => {
                let at = v
                    .groups
                    .iter()
                    .position(|g| Some(&g.name) == v.group.as_ref());
                let next = at.map_or(0, |i| i + 1);
                v.group = v.groups.get(next).map(|g| g.name.clone());
            }
            "settings.place-user" => v.place = 0,
            "settings.place-machine" => v.place = 1,
            "settings.place-project" if v.folder.is_some() => v.place = 2,
            "settings.place-shared" if v.folder.is_some() => v.place = 3,
            "settings.next-place" => {
                let n = if v.folder.is_some() { PLACES.len() } else { 2 };
                v.place = (v.place + 1) % n;
            }
            "settings.kind" => {
                let kind = key.as_deref().and_then(|k| k.strip_prefix(KIND));
                if let Some(kind) = kind.map(str::to_owned)
                    && !v.kinds.remove(&kind)
                {
                    v.kinds.insert(kind);
                }
            }
            "settings.clear" => {
                let words = v.core.words;
                v.group = None;
                self.engine
                    .write(tafl::Origin::User, |w| words.set(w, String::new()));
            }
            "settings.ai-download" => {
                if let Some(r) = at_row.filter(|r| r.id == AI) {
                    self.ai_model_download();
                    self.set_value(tab, &r.id, json!(true));
                }
            }
            "settings.ai-stop" => {
                if let Some(r) = at_row.filter(|r| r.id == AI) {
                    self.ai_model_stop();
                    self.set_value(tab, &r.id, json!(false));
                }
            }
            "settings.flip" => {
                if let Some(r) = at_row {
                    match r.id == AI && r.ai_stops {
                        // off while the model comes: that is a stop
                        true => {
                            self.ai_model_stop();
                            self.set_value(tab, &r.id, json!(false));
                        }
                        // with no model the switch asks for nothing: the offer under it says the size
                        false if r.id == AI && !r.ai_button.is_empty() => {}
                        false => self.set_value(tab, &r.id, json!(!r.on)),
                    }
                }
            }
            "settings.reset" => {
                if let Some(r) = at_row.filter(|r| r.reset) {
                    self.reset_value(tab, &r.id);
                }
            }
            "settings.from" | "settings.edit" => {
                self.open_settings_file(os, tab, key.as_deref())?;
            }
            "settings.file" => self.open_settings_file(os, tab, None)?,
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        self.sync_settings();
        Ok(self.all_dirty())
    }

    /// The key EV in window OS, when its keys are in the page; none when the page does nothing of its own with it.
    pub(crate) fn settings_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let tab = self.settings_at(os)?;
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let docs = self.docs.docs();
        let typing = docs.text_focused(os);
        // Enter in a field of free text writes it
        let field = docs.focused(os).and_then(|b| docs.tag(b));
        let key = field
            .and_then(|t| t.strip_prefix(&page::text(tab)))
            .map(str::to_owned);
        if plain && ev.key == KeyCode::Named(Named::Enter) && key.is_some() {
            let typed = docs.focused_field(&self.engine, os).map(|(_, t)| t);
            if let (Some(key), Some(typed)) = (key, typed) {
                self.set_value(tab, &key, json!(typed));
                return Some(self.all_dirty());
            }
        }
        // the letters do nothing while a field has the keys
        let id = match ev.key {
            KeyCode::Char(c) if plain && !typing => match c.to_ascii_lowercase() {
                '/' => {
                    self.keys_to_settings(os, TabId(tab));
                    return Some(self.all_dirty());
                }
                't' => "settings.next-place",
                'g' => "settings.next-group",
                'r' => "settings.reset",
                _ => return self.run_chord(b, os, ev),
            },
            _ => return None,
        };
        Some(self.settings_press(os, id, None))
    }

    /// Each page shows what is so now; whether one of them changed.
    pub(crate) fn sync_settings(&mut self) -> bool {
        let mut changed = false;
        for tab in self.settings_tabs() {
            let Some(mut v) = self.setpages.open.remove(&tab) else {
                continue;
            };
            let os = v.os;
            let front = self.current_tab(os) == Some(TabId(tab));
            let back = front && !v.front && !v.listed.is_empty();
            v.front = front;
            let moves = !v.front && self.has_settings_keys(os, tab);
            v.front |= moves;
            let words = self.engine.peek(v.core.words);
            let (head, mut rows, groups) = v.show(&words);
            if let Some(row) = rows.iter_mut().find(|r| r.id == AI) {
                let block = self.ai_block();
                (row.ai_info, row.ai_words, row.ai_button) =
                    (block.info, block.words, block.button);
                (row.ai_error, row.ai_on_words) = (block.error, block.on_words);
                (row.ai_still, row.ai_stops) = (block.still, block.stops);
                row.on = block.on.unwrap_or(row.on);
                row.ai_comes = block.done.is_some();
                row.ai_done = block.done.unwrap_or_default().into();
            }
            self.keep_typed(os, tab, &v.rows, &mut rows);
            if head != v.head {
                v.head = head.clone();
                let obj = v.core.head;
                self.engine
                    .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = head));
                changed = true;
            }
            if rows != v.rows {
                v.rows.clone_from(&rows);
                let (spare, list) = (&mut self.setpages.spare_rows, v.core.rows);
                v.own = write_list(&mut self.engine, list, &v.own, rows, spare, page::blank_row);
                changed = true;
            }
            if groups != v.groups {
                v.groups.clone_from(&groups);
                let (spare, list) = (&mut self.setpages.spare_groups, v.core.groups);
                v.own_groups = write_list(
                    &mut self.engine,
                    list,
                    &v.own_groups,
                    groups,
                    spare,
                    page::blank_group,
                );
                changed = true;
            }
            changed |= moves;
            self.setpages.open.insert(tab, v);
            if moves {
                self.work_in_tab(os, TabId(tab));
            }
            if back {
                self.read_settings(tab);
            }
        }
        changed
    }

    /// Text that the user typed in a field and that is not written yet stays when the file changes: the row of the field
    /// with the keys keeps the value OLD that the field was made with. A written text is the new value, and takes over.
    fn keep_typed(&mut self, os: u64, tab: u64, old: &[Row], rows: &mut [Row]) {
        let docs = self.docs.docs();
        let field = docs.focused(os).and_then(|b| docs.tag(b));
        let Some(key) = field.and_then(|t| t.strip_prefix(&page::text(tab))) else {
            return;
        };
        let was = old.iter().find(|r| r.id == key);
        let Some((was, now)) = was.zip(rows.iter_mut().find(|r| r.id == key)) else {
            return;
        };
        let typed = docs.focused_field(&self.engine, os).map(|(_, t)| t);
        if typed.is_some_and(|t| *t != was.value && *t != now.value) {
            now.value.clone_from(&was.value);
        }
    }

    /// The pages show what a hub would say: CHANGED is set at its level, and WORDS is the search. AWAY: there is no hub.
    pub(crate) fn scene_settings(
        &mut self,
        away: bool,
        changed: &[(&str, Value, &str)],
        words: &str,
    ) {
        for v in self.setpages.open.values_mut() {
            v.away = away;
            for (key, value, level) in changed {
                if let Some(r) = v.listed.iter_mut().find(|r| r.key == *key) {
                    r.value = value.clone();
                    let layer = ListedLayer {
                        level: (*level).to_owned(),
                        value: value.clone(),
                        file: None,
                        line: None,
                    };
                    r.layers.insert(0, layer);
                }
            }
            let field = v.core.words;
            let words = words.to_owned();
            self.engine
                .write(tafl::Origin::User, |w| field.set(w, words));
        }
        self.sync_settings();
    }

    /// The command ID of the page of window OS on the row of KEY, as a click on the row's button runs it, for a test.
    #[doc(hidden)]
    pub fn settings_row_press(&mut self, os: u64, id: &str, key: &str) -> Changed {
        let arg = self
            .setpages
            .open
            .values()
            .find(|v| v.os == os)
            .and_then(|v| {
                let at = v.rows.iter().position(|r| r.id == key)?;
                v.own.get(at).map(|(_, o)| o.erase())
            });
        self.settings_press(os, id, arg)
    }

    /// Where the keys of window OS are and what its settings page holds, for the words of a test that fails.
    #[doc(hidden)]
    pub fn settings_says(&self, os: u64) -> String {
        let docs = self.docs.docs();
        let at = docs.focused(os).map(|b| (b, docs.tag(b)));
        let field = docs.focused_field(&self.engine, os);
        let press = docs.focus_press(os).map(|(c, _)| c.0.to_string());
        let mut said = format!("keys at {at:?}; typing goes to {field:?}; press {press:?}");
        for v in self.setpages.open.values().filter(|v| v.os == os) {
            let listed: Vec<_> = v.listed.iter().map(|r| (&r.key, &r.value)).collect();
            let rows: Vec<_> = v.rows.iter().map(|r| (&r.id, &r.value)).collect();
            let words = self.engine.peek(v.core.words);
            said.push_str(&format!(
                "; page: front {}, away {}, search {words:?}, hub said {listed:?}, rows {rows:?}",
                v.front, v.away
            ));
        }
        said
    }

    /// What the page of window OS shows, for a test and a picture: the chosen place, the strip and each row's id and
    /// value.
    #[doc(hidden)]
    pub fn settings_rows(&self, os: u64) -> Option<PageShows> {
        let v = self.setpages.open.values().find(|v| v.os == os)?;
        let rows = v.rows.iter().map(|r| (r.id.clone(), r.value.clone()));
        Some((v.head.place, v.head.strip.clone(), rows.collect()))
    }
}

/// LIST holds ROWS, in the objects of OLD where they are and else in spare ones.
fn write_list<T: tafl::Model>(
    e: &mut tafl::Engine,
    list: tafl::List<T>,
    old: &[(u64, Obj<T>)],
    rows: Vec<T>,
    spare: &mut Vec<Obj<T>>,
    blank: fn() -> T,
) -> Vec<(u64, Obj<T>)> {
    e.write(tafl::Origin::Model, |w| {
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
        crate::models::order(w, list, old, &own);
        for (_, o) in old.iter().skip(own.len()) {
            o.update(w, |m| *m = blank());
            spare.push(*o);
        }
        own
    })
}

macro_rules! settings_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({ "settings": $id })),
        }
    };
}

bod::command! {
    id: "settings.open",
    title: "Settings",
    doc: "Open the settings in a tab. A second use shows the tab that is open in the window.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 3, 9).short("Settings"),
    handler: |_cx, _args| Ok(json!({ "settings": "open" })),
}

settings_command!(
    "settings.ai-download",
    "Download the model of the AI text",
    "Download what the row of the AI text names, then turn it on."
);
settings_command!(
    "settings.ai-stop",
    "Stop the download of the model",
    "Stop the download of the model of the AI text. What came stays."
);
settings_command!(
    "settings.group",
    "Show a group of settings",
    "Show only the group that was clicked, or all groups again."
);
settings_command!(
    "settings.next-group",
    "Next group of settings",
    "Show the next group of settings."
);
settings_command!(
    "settings.place-user",
    "Change for the user",
    "A change goes to your own file."
);
settings_command!(
    "settings.place-machine",
    "Change for this computer",
    "A change goes to the file of this computer."
);
settings_command!(
    "settings.place-project",
    "Change for this project",
    "A change goes to your own file for this project."
);
settings_command!(
    "settings.place-shared",
    "Change the project's shared file",
    "A change goes to the file in the repository."
);
settings_command!(
    "settings.next-place",
    "Next place for a change",
    "A change goes to the next place."
);
settings_command!(
    "settings.kind",
    "Open a kind of text",
    "Show or hide the settings of this kind of text."
);
settings_command!(
    "settings.clear",
    "Clear the search",
    "Show all settings again."
);
settings_command!(
    "settings.flip",
    "Turn a switch",
    "Turn the switch of a setting."
);
settings_command!(
    "settings.reset",
    "Reset a setting",
    "Take the setting out of the chosen place."
);
settings_command!(
    "settings.from",
    "Open where the value comes from",
    "Open the file that sets the value."
);
settings_command!(
    "settings.edit",
    "Edit in settings.toml",
    "Open the file of this setting."
);
settings_command!(
    "settings.file",
    "Open settings.toml",
    "Open the file of the chosen place."
);
