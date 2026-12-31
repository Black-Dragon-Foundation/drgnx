//! Extensions: a page in a tab that lists the languages, installed, with updates and available, and says what each
//! one has and can reach (docs/guide/extensions.md). This module holds what the hub said, one writer, and makes the
//! rows of it.

mod live;
mod made;
mod page;
mod rows;
mod sheet;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use smidja::{How, OpenOpts, Ref};
use tafl::{List, Obj, Origin};

use crate::frame::{App, Changed};

pub use live::ExtMsg;
pub(crate) use rows::Language;
use rows::{Line, Row, Stands, Tab};

pub(crate) const PAGE: &str = "extensions";

/// The view's state: one for the app, whichever window shows it.
#[derive(Default)]
pub(crate) struct Extensions {
    /// What the hub said of each language.
    all: Vec<Language>,
    /// Which list this is, in words.
    source: String,
    tab: Tab,
    picked: String,
    folded: BTreeSet<String>,
    error: String,
    /// The field for an address is there.
    adding: bool,
    /// The question over the page, if there is one.
    offer: Option<sheet::Offer>,
    items: Vec<(u64, Obj<sheet::Item>)>,
    /// The search field's words as the rows were last made with them.
    asked: String,
    core: Option<page::Core>,
    shown: Vec<(u64, Obj<Row>)>,
    /// The language or section of each row.
    keys: std::collections::HashMap<u64, String>,
    lines: Vec<(u64, Obj<Line>)>,
    /// The tabs that have the page, each with its window.
    open: BTreeMap<u64, u64>,
    /// For each line of the question: the language and its servers.
    offered: Vec<(String, Vec<String>)>,
    /// The languages that a question installs.
    installing: Vec<String>,
    /// The project that was asked about.
    asked_of: Option<std::path::PathBuf>,
    /// What the open project lacks, as the hub said.
    lacking: Option<runstav::methods::shelf::Missing>,
    /// The user said "Not now" over a file: no strip until the next start.
    later: bool,
}

fn head_of(x: &Extensions) -> page::Head {
    let count = |t: Tab| u32::try_from(x.all.iter().filter(|l| t.holds(l)).count()).unwrap_or(0);
    let mut head = page::Head {
        tab: match x.tab {
            Tab::Installed => 0,
            Tab::Updates => 1,
            Tab::Available => 2,
        },
        installed: count(Tab::Installed),
        updates: count(Tab::Updates),
        available: count(Tab::Available),
        source: x.source.clone(),
        adding: x.adding,
        error: x.error.clone(),
        ..page::Head::default()
    };
    let Some(l) = x.all.iter().find(|l| l.id == x.picked) else {
        return head;
    };
    head.picked = true;
    head.mark = rows::mark_of(&l.name);
    head.name = l.name.clone();
    head.version = if l.next.is_empty() {
        l.version.clone()
    } else {
        format!("{} runs \u{b7} {} waits", l.version, l.next)
    };
    head.about = l.about.clone();
    let files = (l.files > 0).then(|| format!("{} files here", l.files));
    let commit = (!l.commit.is_empty()).then(|| format!("commit {}", l.commit));
    head.meta = [Some(l.license.clone()), commit, files]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("   ");
    head.address = l.address.clone();
    if head.error.is_empty() {
        head.error.clone_from(&l.reason);
    }
    head.signed = l.signed;
    head.trust = if l.signed {
        "Signed by drgnx. It is exactly the file that drgnx checked and signed.".to_owned()
    } else {
        "We did not check this. It is not in the signed list of drgnx. It runs apart from the editor, in a sandbox."
            .to_owned()
    };
    head.stands = match l.stands {
        Stands::Available => "available",
        Stands::Installed => "installed",
        Stands::Update => "update",
        Stands::AsksMore => "asks-more",
        Stands::Working => "working",
        Stands::Failed if l.version.is_empty() => "failed-new",
        Stands::Failed => "failed",
        Stands::Withdrawn => "withdrawn",
    }
    .to_owned();
    head.on_here = l.on_here;
    head
}

/// LIST holds WANT, keeping the object of each id that it held.
fn put<T: tafl::Model + Clone>(
    w: &mut tafl::Wr,
    list: List<T>,
    held: &mut Vec<(u64, Obj<T>)>,
    want: Vec<(u64, T)>,
) {
    let old: std::collections::HashMap<u64, Obj<T>> = held.iter().copied().collect();
    let objs: Vec<(u64, Obj<T>)> = want
        .into_iter()
        .map(|(id, value)| match old.get(&id) {
            Some(o) => {
                o.update(w, |m| *m = value);
                (id, *o)
            }
            None => (id, w.insert(value)),
        })
        .collect();
    crate::models::order(w, list, held, &objs);
    *held = objs;
}

impl App {
    /// `extensions.open`: the page in a tab of window OS.
    pub(crate) fn open_extensions(&mut self, os: u64) -> villa::Result<()> {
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

    /// Tab TAB of window OS has the page, in the document NAME.
    pub(crate) fn bind_extensions(&mut self, tab: u64, os: u64, name: &str) {
        if self.extensions.open.insert(tab, os).is_some() {
            return;
        }
        let core = match self.extensions.core {
            Some(core) => core,
            None => {
                let e = &mut self.engine;
                let slab = e.slab(tafl::InstanceKey {
                    doc: PAGE.into(),
                    path: std::sync::Arc::from(&[][..]),
                });
                let core = page::Core {
                    query: e.durable(slab, String::new()),
                    rows: e.list::<Row>(),
                    lines: e.list::<Line>(),
                    head: e.write(Origin::Model, |w| w.insert(page::Head::default())),
                    address: e.durable(slab, String::new()),
                    sheet: e.write(Origin::Model, |w| w.insert(sheet::Sheet::default())),
                    items: e.list::<sheet::Item>(),
                };
                self.extensions.core = Some(core);
                core
            }
        };
        page::install(self.docs.documents(), name, core);
        self.draw_extensions();
        self.read_shelf();
        self.ask_missing();
    }

    /// What the hub told of the extensions. True when the view changed.
    pub(crate) fn extensions_told(&mut self, told: &ExtMsg) -> bool {
        let x = &mut self.extensions;
        match told {
            ExtMsg::Shelf(Ok(shelf)) => {
                x.all = shelf.rows.iter().map(live::language).collect();
                x.source = match &shelf.list {
                    Some(l) if l.from_release => {
                        format!("List of {}, came with drgnx", l.date)
                    }
                    Some(l) => format!("List of {}, signed by drgnx", l.date),
                    None => "This drgnx has no list of extensions.".to_owned(),
                };
                // the question of an installation follows the states
                let asks = x
                    .offer
                    .as_ref()
                    .is_some_and(|o| ["progress", "offline"].contains(&o.kind));
                if asks {
                    x.offer = live::progress(&x.all, &x.installing);
                }
            }
            ExtMsg::Missing(Ok(missing)) => {
                if let Some((offer, ids)) = live::first_question(missing, &self.offers.refused) {
                    x.offer = Some(offer);
                    x.offered = ids;
                }
                x.lacking = Some(missing.clone());
            }
            ExtMsg::Shelf(Err(e)) | ExtMsg::Missing(Err(e)) => x.error.clone_from(&e.1),
        }
        // only the project's question knows how many files each language has
        if let Some(missing) = &x.lacking {
            for l in &mut x.all {
                let of = missing.languages.iter().find(|m| m.id == l.id);
                l.files = of.map_or(0, |m| u32::try_from(m.files).unwrap_or(u32::MAX));
            }
        }
        self.draw_extensions();
        self.sync_chrome();
        true
    }

    /// The button of the question that goes on.
    fn extensions_go(&mut self) -> villa::Result<()> {
        let x = &mut self.extensions;
        let Some(offer) = x.offer.as_ref() else {
            return Ok(());
        };
        let (mut ids, mut servers) = (Vec::new(), Vec::new());
        if offer.kind == "first" {
            for (line, (id, of)) in offer.lines.iter().zip(&x.offered) {
                if line.on == Some(true) {
                    ids.push(id.clone());
                    if line.server_on == Some(true) {
                        servers.extend(of.iter().cloned());
                    }
                }
            }
        } else {
            let failed = |id: &&String| {
                x.all
                    .iter()
                    .any(|l| l.id == **id && l.stands == Stands::Failed)
            };
            ids = x.installing.iter().filter(failed).cloned().collect();
        }
        if ids.is_empty() {
            x.offer = None;
            return Ok(());
        }
        x.installing.clone_from(&ids);
        // the answer makes the question of the progress from this one
        if let Some(o) = x.offer.as_mut() {
            o.kind = "progress";
            o.primary = String::new();
            o.close = "Stop".to_owned();
        }
        self.shelf_call(
            "extensions/install",
            json!({ "ids": ids, "servers": servers }),
        )
    }

    /// The strip over the text of the file PATH while its project lacks languages.
    pub(crate) fn languages_strip(&self, path: &std::path::Path) -> Option<crate::models::Strip> {
        let x = &self.extensions;
        let missing = x.lacking.as_ref().filter(|_| !x.later)?;
        let root = self.project.as_ref()?.root();
        let n = missing
            .languages
            .iter()
            .filter(|l| !self.offers.refused.contains(&l.id))
            .count();
        (n > 0 && path.starts_with(root)).then(|| crate::models::Strip {
            ask: "languages".to_owned(),
            name: n.to_string(),
            ..crate::models::Strip::default()
        })
    }

    /// The status bar's words of an installation; empty: none goes on.
    pub(crate) fn languages_words(&self) -> String {
        live::status_words(&self.extensions.all, &self.extensions.installing)
    }

    /// An installation of this editor's question is not at its end.
    pub(crate) fn languages_coming(&self) -> bool {
        !self.languages_words().is_empty()
    }

    pub(crate) fn unbind_extensions(&mut self, tab: u64) {
        self.extensions.open.remove(&tab);
    }

    pub(crate) fn extensions_tabs(&self) -> Vec<u64> {
        self.extensions.open.keys().copied().collect()
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn extensions_again(&mut self, name: impl Fn(u64) -> String) {
        let Some(core) = self.extensions.core else {
            return;
        };
        for tab in self.extensions.open.keys() {
            page::install(self.docs.documents(), &name(*tab), core);
        }
    }

    /// Write what the view shows: the head, the list and the picked one's lines.
    fn draw_extensions(&mut self) {
        let x = &mut self.extensions;
        let Some(core) = x.core else {
            return;
        };
        x.asked = self.engine.peek(core.query);
        let rows = rows::list(&x.all, x.tab, &x.asked, &x.picked, &x.folded);
        x.keys = rows.iter().map(|r| (r.id, r.key.clone())).collect();
        let rows: Vec<(u64, Row)> = rows.into_iter().map(|r| (r.id, r)).collect();
        let lines = x.all.iter().find(|l| l.id == x.picked).map(rows::lines);
        let lines: Vec<(u64, Line)> = (0u64..).zip(lines.unwrap_or_default()).collect();
        let head = head_of(x);
        let (asked, items) = sheet::parts(x.offer.as_ref());
        self.engine.write(Origin::Model, |w| {
            core.sheet.update(w, |m| *m = asked);
            put(w, core.items, &mut x.items, items);
            core.head.update(w, |m| *m = head);
            put(w, core.rows, &mut x.shown, rows);
            put(w, core.lines, &mut x.lines, lines);
        });
        self.all_dirty();
    }

    /// The turn's end: the typed letters of the search field reach the list. True when it changed.
    pub(crate) fn sync_extensions(&mut self) -> bool {
        let Some(core) = self.extensions.core else {
            return false;
        };
        if self.extensions.open.is_empty() || self.engine.peek(core.query) == self.extensions.asked
        {
            return false;
        }
        self.draw_extensions();
        true
    }

    /// A command of the view, from the palette, a key, a button or a row (ARG).
    pub(crate) fn extensions_press(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<tafl::AnyObj>,
    ) -> Changed {
        let done = self.extensions_run(os, id, arg);
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    fn extensions_run(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<tafl::AnyObj>,
    ) -> villa::Result<Changed> {
        if id == "extensions.open" {
            self.open_extensions(os)?;
            return Ok(self.all_dirty());
        }
        if id == "extensions.choose" {
            let x = &mut self.extensions;
            if x.offer.is_none()
                && let Some(missing) = &x.lacking
                && let Some((offer, ids)) = live::first_question(missing, &self.offers.refused)
            {
                x.offer = Some(offer);
                x.offered = ids;
            }
            self.open_extensions(os)?;
            self.draw_extensions();
            return Ok(self.all_dirty());
        }
        if id == "extensions.sheet-never" {
            let x = &mut self.extensions;
            x.offer = None;
            let names = x.offered.iter().map(|(id, _)| id.clone()).collect();
            self.refuse_languages(names)?;
            self.draw_extensions();
            self.sync_chrome();
            return Ok(self.all_dirty());
        }
        let x = &mut self.extensions;
        // the line of the question under the press
        let item = arg.and_then(|a| x.items.iter().find(|(_, o)| o.erase() == a));
        let item = item.map(|(id, _)| *id);
        // the row under the press: its language or section
        let row = arg.and_then(|a| x.shown.iter().find(|(_, o)| o.erase() == a));
        let key = row.and_then(|(id, _)| x.keys.get(id)).cloned();
        x.error = String::new();
        match id {
            "extensions.installed" => x.tab = Tab::Installed,
            "extensions.updates" => x.tab = Tab::Updates,
            "extensions.available" => x.tab = Tab::Available,
            "extensions.back" => x.picked = String::new(),
            "extensions.pick" => x.picked = key.unwrap_or_default(),
            "extensions.fold" => {
                if let Some(section) = key
                    && !x.folded.remove(&section)
                {
                    x.folded.insert(section);
                }
            }
            "extensions.add" => x.adding = !x.adding,
            "extensions.tick" | "extensions.tick-server" => {
                if let (Some(offer), Some(line)) = (x.offer.as_mut(), item) {
                    offer.tick(line, id == "extensions.tick-server");
                }
            }
            "extensions.sheet-close" => {
                if x.offer.take().is_some_and(|o| o.kind == "progress") {
                    self.shelf_call("extensions/stop", json!({}))?;
                }
            }
            "extensions.sheet-go" => self.extensions_go()?,
            "extensions.not-now" => {
                x.later = true;
                x.offer = None;
                self.sync_chrome();
            }
            "extensions.install" | "extensions.update" | "extensions.remove" => {
                let id_of = key.unwrap_or_else(|| x.picked.clone());
                if id_of.is_empty() {
                    return Err(villa::Error::invalid("Pick an extension first."));
                }
                match id {
                    "extensions.install" => {
                        self.shelf_call("extensions/install", json!({ "ids": [id_of] }))?;
                    }
                    "extensions.update" => {
                        self.shelf_call("extensions/update", json!({ "id": id_of }))?;
                    }
                    _ => self.shelf_call("extensions/remove", json!({ "id": id_of }))?,
                }
            }
            "extensions.stop" => self.shelf_call("extensions/stop", json!({}))?,
            "extensions.refresh" => self.shelf_call("extensions/refresh", json!({}))?,
            // the hub has no method for these two
            "extensions.add-go" | "extensions.turn-off-here" => {
                x.error = "The hub cannot do this yet.".to_owned();
            }
            _ => return Ok(Changed::Nothing),
        }
        self.draw_extensions();
        Ok(self.all_dirty())
    }
}

macro_rules! extensions_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            handler: |_cx, _args| Ok(json!({ "extensions": true })),
        }
    };
}

extensions_command!(
    "extensions.add",
    "Add by address…",
    "Add an extension from the address of its repository.",
    KeyOnly
);
extensions_command!(
    "extensions.add-go",
    "Add",
    "Get the extension at the typed address.",
    KeyOnly
);
extensions_command!(
    "extensions.tick",
    "Choose the language",
    "Choose the language of the line, or leave it.",
    KeyOnly
);
extensions_command!(
    "extensions.tick-server",
    "Choose the server",
    "Choose the language server of the line, or leave it.",
    KeyOnly
);
extensions_command!(
    "extensions.sheet-go",
    "Go on",
    "Install what is chosen, or try again.",
    KeyOnly
);
extensions_command!(
    "extensions.choose",
    "Choose the languages…",
    "Show what the project lacks and choose what to install.",
    KeyOnly
);
extensions_command!(
    "extensions.not-now",
    "Not now",
    "Ask about the languages of the project again at the next start.",
    KeyOnly
);
extensions_command!(
    "extensions.sheet-never",
    "Do not ask for these again",
    "Do not ask about these languages in this project.",
    KeyOnly
);
extensions_command!(
    "extensions.sheet-close",
    "Close the question",
    "Close the question and install nothing.",
    KeyOnly
);
extensions_command!(
    "extensions.open",
    "Extensions",
    "Show the languages that are installed and those that can be.",
    Palette
);
extensions_command!(
    "extensions.installed",
    "Extensions: installed",
    "Show the installed extensions.",
    KeyOnly
);
extensions_command!(
    "extensions.updates",
    "Extensions: updates",
    "Show the extensions with an update.",
    KeyOnly
);
extensions_command!(
    "extensions.available",
    "Extensions: available",
    "Show what can be installed.",
    KeyOnly
);
extensions_command!(
    "extensions.back",
    "Back to the list",
    "Show the list in place of one extension.",
    KeyOnly
);
extensions_command!(
    "extensions.pick",
    "Show the extension",
    "Show what the extension has and can reach.",
    KeyOnly
);
extensions_command!(
    "extensions.fold",
    "Fold the section",
    "Open or close the section.",
    KeyOnly
);
extensions_command!(
    "extensions.install",
    "Install",
    "Install the extension.",
    KeyOnly
);
extensions_command!(
    "extensions.update",
    "Update",
    "Get the newer version of the extension.",
    KeyOnly
);
extensions_command!(
    "extensions.remove",
    "Remove",
    "Remove the extension from this machine.",
    KeyOnly
);
extensions_command!(
    "extensions.turn-off-here",
    "Turn off in this project",
    "Turn the extension off or on for this project.",
    KeyOnly
);
extensions_command!(
    "extensions.stop",
    "Stop the downloads",
    "Stop the downloads under way; what is ready stays.",
    KeyOnly
);
extensions_command!(
    "extensions.refresh",
    "Get the list again",
    "Ask for the newest list of extensions.",
    KeyOnly
);
