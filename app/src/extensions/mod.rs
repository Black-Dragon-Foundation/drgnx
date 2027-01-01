//! Extensions: a page in a tab that lists the languages, installed, with updates and available, and says what each
//! one has and can reach (docs/guide/extensions.md). This module holds what the hub said, one writer, and makes the
//! rows of it.

mod card;
mod live;
mod made;
mod page;
mod rows;
mod sheet;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use lykill::{KeyCode, KeyEvent, Named};
use serde_json::json;
use smidja::{How, OpenOpts, Ref};
use tafl::{List, Obj, Origin};

use crate::frame::{App, Changed};

pub use live::ExtMsg;
pub(crate) use rows::Language;
use rows::{ExtensionLine, ExtensionRow, Stands, Tab};

pub(crate) const PAGE: &str = "extensions";

/// The view's state: one for the app, whichever window shows it.
#[derive(Default)]
pub(crate) struct Extensions {
    /// What the hub said of each language.
    all: Vec<Language>,
    /// Which list this is, in words.
    source: String,
    /// The hub said that the newer list is gone from this computer.
    gone: bool,
    /// The list is being fetched.
    getting: bool,
    tab: Tab,
    picked: String,
    folded: BTreeSet<String>,
    error: String,
    /// The question over the page, if there is one.
    offer: Option<sheet::Offer>,
    items: Vec<(u64, Obj<sheet::Item>)>,
    /// The search field's words as the rows were last made with them.
    asked: String,
    shared: Option<page::Shared>,
    /// The language or section of each row.
    keys: std::collections::HashMap<u64, String>,
    /// The tabs that have the page.
    pages: BTreeMap<u64, TabPage>,
    /// For each line of the question: the language and its servers.
    offered: Vec<String>,
    /// The languages that a question installs.
    installing: Vec<String>,
    /// The projects that were asked about, each with the number of its newest question: an older answer is dropped.
    asked_of: BTreeMap<std::path::PathBuf, u64>,
    /// The number of the newest question.
    asks: u64,
    /// The installed ones, as the newest shelf said.
    installed: Option<std::collections::BTreeSet<String>>,
    /// The project whose lack the question is of.
    offered_of: Option<std::path::PathBuf>,
    /// The card that a yes is asked with, over the page.
    card: Option<card::Card>,
    /// The picked one's page: the id and what the hub said of it.
    page: Option<(String, card::PageOf)>,
    /// What is turned off in each project, by its root; no entry: the hub has no such setting.
    off: BTreeMap<std::path::PathBuf, Vec<String>>,
    /// The field for an address is there.
    adding: bool,
    /// The extension whose removal is asked about, over the page: its id and its name.
    ask: Option<(String, String)>,
    /// The extension whose removal waits for its page, read at the press, and the window of the press.
    removing: Option<(String, u64)>,
    /// What each project lacks, as the hub said, by its root.
    lacking: BTreeMap<std::path::PathBuf, runstav::methods::shelf::Missing>,
    /// The projects where the user said "Not now" over a file: no strip until the next start.
    later: std::collections::BTreeSet<std::path::PathBuf>,
}

impl Extensions {
    /// The number that an answer about ROOT must carry, for a made answer of a scene or a test.
    pub(crate) fn made_ask(&mut self, root: &std::path::Path) -> u64 {
        *self.asked_of.entry(root.to_path_buf()).or_default()
    }

    /// What the project at ROOT lacks: the hub's last answer, without what the shelf says is installed.
    fn still(&self, root: &std::path::Path) -> Option<runstav::methods::shelf::Missing> {
        let mut missing = self.lacking.get(root)?.clone();
        if let Some(installed) = &self.installed {
            missing.languages.retain(|l| !installed.contains(&l.id));
        }
        Some(missing)
    }
}

/// The page of one tab, as it was last drawn.
struct TabPage {
    /// The window of the tab.
    os: u64,
    /// The project that the page was drawn for.
    root: Option<std::path::PathBuf>,
    head: Obj<page::Head>,
    rows: List<ExtensionRow>,
    shown: Vec<(u64, Obj<ExtensionRow>)>,
    lines: List<ExtensionLine>,
    held: Vec<(u64, Obj<ExtensionLine>)>,
}

impl TabPage {
    fn core(&self, shared: page::Shared) -> page::Core {
        page::Core {
            head: self.head,
            rows: self.rows,
            lines: self.lines,
            query: shared.query,
            sheet: shared.sheet,
            items: shared.items,
            address: shared.address,
        }
    }
}

/// The head of the page over ALL, the languages with the files of the page's project, and OFF, what that project turns
/// off.
fn head_of(x: &Extensions, all: &[Language], off: Option<&Vec<String>>) -> page::Head {
    let count = |t: Tab| u32::try_from(all.iter().filter(|l| t.holds(l)).count()).unwrap_or(0);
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
        error: x.error.clone(),
        adding: x.adding,
        ask: x
            .ask
            .as_ref()
            .map_or_else(String::new, |(_, name)| name.clone()),
        ..page::Head::default()
    };
    if let Some(c) = &x.card {
        head_of_card(&mut head, c);
        return head;
    }
    let Some(l) = all.iter().find(|l| l.id == x.picked) else {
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
    head.meta = meta_of("", "", l.files);
    head.address = l.address.clone();
    if let Some((_, page)) = x.page.as_ref().filter(|(id, _)| *id == l.id)
        && let Some(c) = &page.card
    {
        head.about.clone_from(&c.summary);
        head.meta = meta_of(&c.license, &c.commit, l.files);
    }
    // what the hub found when it compiled the language's queries
    if head.error.is_empty()
        && let Some((_, page)) = x.page.as_ref().filter(|(id, _)| *id == l.id)
    {
        head.error.clone_from(&page.reason);
    }
    if head.error.is_empty() {
        head.error.clone_from(&l.reason);
    }
    head.signed = l.signed;
    head.updates_run = l.asks == Some(false);
    // only what is here can be turned off, and only where the hub has the setting
    let here = !matches!(l.stands, Stands::Available) && !l.version.is_empty();
    head.off_words = match off {
        Some(off) if here && off.contains(&l.id) => "Turn on in this project".to_owned(),
        Some(_) if here => "Turn off in this project".to_owned(),
        _ => String::new(),
    };
    head.trust = trust_words(l.signed);
    if l.announced {
        head.meta.clone_from(&l.gives);
        "Not checked by drgnx. The list only names it. Nothing is fetched before you press Add."
            .clone_into(&mut head.trust);
        "announced".clone_into(&mut head.stands);
        return head;
    }
    head.stands = match l.stands {
        // no state that has a button
        Stands::Available | Stands::Failed if l.not_here => "",
        Stands::Available => "available",
        Stands::Installed if l.no_parser && !l.not_here && l.signed => "no-parser",
        Stands::Installed => "installed",
        Stands::Update => "update",
        Stands::AsksMore => "asks-more",
        Stands::Working => "working",
        Stands::Failed if l.version.is_empty() => "failed-new",
        Stands::Failed => "failed",
        Stands::Unbuilt => "unbuilt",
        Stands::Withdrawn => "withdrawn",
    }
    .to_owned();
    head
}

/// The head while card C is asked.
fn head_of_card(head: &mut page::Head, c: &card::Card) {
    head.picked = true;
    head.mark = rows::mark_of(&c.name);
    head.name.clone_from(&c.name);
    head.version = match &c.installed {
        Some(here) => format!("{here} \u{2192} {}", c.version),
        None => c.version.clone(),
    };
    head.about.clone_from(&c.summary);
    head.meta = meta_of(&c.license, &c.commit, 0);
    head.address.clone_from(&c.address);
    head.signed = c.ours;
    head.trust = trust_words(c.ours);
    head.stands = "card".to_owned();
    if let Some(why) = &c.refused {
        head.error.clone_from(why);
    }
    head.primary = match (&c.refused, &c.installed) {
        (Some(_), _) => "",
        (None, None) => "Add",
        (None, Some(_)) if c.added.is_empty() => "Update",
        (None, Some(_)) => "Allow and update",
    }
    .to_owned();
    head.other = match &c.installed {
        Some(here) => format!("Keep {here}"),
        None => "Cancel".to_owned(),
    };
}

fn trust_words(signed: bool) -> String {
    if signed {
        "Signed by drgnx. It is exactly the file that drgnx checked and signed.".to_owned()
    } else {
        "We did not check this. It is not in the signed list of drgnx. It runs apart from the editor, in a sandbox."
            .to_owned()
    }
}

fn meta_of(license: &str, commit: &str, files: u32) -> String {
    let commit = (!commit.is_empty()).then(|| format!("commit {commit}"));
    let files = (files > 0).then(|| format!("{files} files here"));
    [Some(license.to_owned()), commit, files]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("   ")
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
        if let Some(page) = self.extensions.pages.get_mut(&tab) {
            // the tab can go to another window
            page.os = os;
            return;
        }
        let shared = match self.extensions.shared {
            Some(shared) => shared,
            None => {
                let e = &mut self.engine;
                let slab = e.slab(tafl::InstanceKey {
                    doc: PAGE.into(),
                    path: std::sync::Arc::from(&[][..]),
                });
                let shared = page::Shared {
                    query: e.durable(slab, String::new()),
                    sheet: e.write(Origin::Model, |w| w.insert(sheet::Sheet::default())),
                    items: e.list::<sheet::Item>(),
                    address: e.durable(slab, String::new()),
                };
                self.extensions.shared = Some(shared);
                shared
            }
        };
        let e = &mut self.engine;
        let page = TabPage {
            os,
            root: None,
            head: e.write(Origin::Model, |w| w.insert(page::Head::default())),
            rows: e.list::<ExtensionRow>(),
            shown: Vec::new(),
            lines: e.list::<ExtensionLine>(),
            held: Vec::new(),
        };
        page::install(self.docs.documents(), name, page.core(shared));
        self.extensions.pages.insert(tab, page);
        self.draw_extensions();
        self.read_shelf();
        self.ask_missing();
    }

    /// What the hub told of the extensions. True when the view changed.
    pub(crate) fn extensions_told(&mut self, told: &ExtMsg) -> bool {
        let x = &mut self.extensions;
        // what a project lacked, from before a newer question
        if let ExtMsg::Missing(root, number, _) = told
            && x.asked_of.get(root) != Some(number)
        {
            return false;
        }
        // the installed set is another one: what each project lacks is the hub's to say again
        let mut ask_again = false;
        // a removal that waited for this page
        let removal = match told {
            ExtMsg::Page(id, _) if x.removing.as_ref().is_some_and(|(of, _)| of == id) => {
                x.removing.take()
            }
            _ => None,
        };
        match told {
            ExtMsg::Shelf(Ok((shelf, said))) => {
                x.all = shelf.rows.iter().map(live::language).collect();
                x.all.extend(shelf.other.iter().map(live::announced));
                for l in &mut x.all {
                    let Some((asks, got)) = said.get(&l.id) else {
                        continue;
                    };
                    (l.asks, l.got) = (*asks, *got);
                    if l.stands == Stands::Update && l.asks == Some(true) {
                        l.stands = Stands::AsksMore;
                    }
                }
                // by name, as the user reads them; the hub's order is by id
                x.all
                    .sort_by_cached_key(|l| (l.name.to_lowercase(), l.id.clone()));
                x.gone = shelf.gone;
                x.getting = false;
                x.source = match &shelf.list {
                    None if shelf.gone => "No list here".to_owned(),
                    Some(l) if l.from_release => {
                        let day = live::list_day(&l.date, crate::edit::now_ms());
                        format!("List of {day}, came with drgnx")
                    }
                    Some(l) => {
                        let day = live::list_day(&l.date, crate::edit::now_ms());
                        format!("List of {day}, signed by drgnx")
                    }
                    None => "This drgnx has no list of extensions.".to_owned(),
                };
                let installed: std::collections::BTreeSet<String> = (x.all.iter())
                    // there as `extensions/missing` counts it: one with no parser is still lacking
                    .filter(|l| {
                        !l.no_parser
                            && !matches!(
                                l.stands,
                                Stands::Available
                                    | Stands::Working
                                    | Stands::Failed
                                    | Stands::Unbuilt
                            )
                    })
                    .map(|l| l.id.clone())
                    .collect();
                ask_again = match &x.installed {
                    Some(before) => *before != installed,
                    None => (x.lacking.values())
                        .flat_map(|m| &m.languages)
                        .any(|l| installed.contains(&l.id)),
                };
                x.installed = Some(installed);
                // the question of an installation follows the states
                let asks = x
                    .offer
                    .as_ref()
                    .is_some_and(|o| ["progress", "offline"].contains(&o.kind));
                if asks {
                    x.offer = live::progress(&x.all, &x.installing, x.offered_of.as_deref());
                }
            }
            ExtMsg::Missing(root, _, Ok(missing)) => {
                let refused = self.offers.refused.get(root).cloned().unwrap_or_default();
                let first = !x.lacking.contains_key(root);
                x.lacking.insert(root.clone(), missing.clone());
                // a page that opens while these are installed does not ask for them again
                let coming = !live::status_words(&x.all, &x.installing).is_empty()
                    && missing
                        .languages
                        .iter()
                        .all(|l| x.installing.contains(&l.id));
                // a later answer raises no question: it only changes or ends the first one that is up
                let up = x.offer.as_ref().is_some_and(|o| o.kind == "first")
                    && x.offered_of.as_ref() == Some(root);
                if !coming && (first || up) {
                    let still = x.still(root);
                    let question = still.and_then(|s| live::first_question(&s, &refused));
                    if let Some((offer, ids)) = question {
                        x.offer = Some(offer);
                        x.offered = ids;
                        x.offered_of = Some(root.clone());
                    } else if up {
                        x.offer = None;
                    }
                }
            }
            ExtMsg::Card(Ok(said)) => {
                x.card = card::card(said);
                if x.card.is_none() {
                    "The hub gave no card.".clone_into(&mut x.error);
                }
            }
            ExtMsg::Page(id, Ok(said)) => x.page = Some((id.clone(), card::page(said))),
            // a hub with no such method shows the page without these
            ExtMsg::Page(_, Err(e)) => tracing::debug!("extensions/page: {}", e.1),
            ExtMsg::Off(root, Some(off)) => {
                x.off.insert(root.clone(), off.clone());
            }
            ExtMsg::Off(root, None) => {
                x.off.remove(root);
            }
            ExtMsg::OffSet(Ok(_)) => self.read_off(),
            ExtMsg::Shelf(Err(e)) => {
                x.getting = false;
                x.error.clone_from(&e.1);
            }
            ExtMsg::Missing(_, _, Err(e)) | ExtMsg::Card(Err(e)) | ExtMsg::OffSet(Err(e)) => {
                x.error.clone_from(&e.1);
            }
        }
        let x = &self.extensions;
        if matches!(told, ExtMsg::Shelf(Ok(_))) && !x.picked.is_empty() && !x.pages.is_empty() {
            let id = x.picked.clone();
            self.read_page(id);
        }
        if let Some((id, os)) = removal {
            self.go_remove(os, id);
        }
        if ask_again {
            self.extensions.asked_of.clear();
            self.ask_missing();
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
        let mut ids = Vec::new();
        if offer.kind == "first" {
            for (line, id) in offer.lines.iter().zip(&x.offered) {
                if line.on == Some(true) {
                    ids.push(id.clone());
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
        self.shelf_call("extensions/install", json!({ "ids": ids }))
    }

    /// The strip over the text of the file PATH while its project lacks languages.
    pub(crate) fn languages_strip(
        &self,
        path: &std::path::Path,
    ) -> Option<crate::models::chrome::Strip> {
        let x = &self.extensions;
        let root = self.open_projects.holding(path)?.root();
        let missing = x.still(root).filter(|_| !x.later.contains(root))?;
        let refused = self.refused_of(Some(root));
        let n = missing
            .languages
            .iter()
            .filter(|l| !refused.contains(&l.id))
            .count();
        (n > 0).then(|| crate::models::chrome::Strip {
            ask: "languages".to_owned(),
            name: n.to_string(),
            ..crate::models::chrome::Strip::default()
        })
    }

    /// No window shows the project at ROOT any more: what it lacks and what was said of it are not held.
    pub(crate) fn forget_offers_of(&mut self, root: &std::path::Path) {
        self.offers.refused.remove(root);
        self.extensions.lacking.remove(root);
        self.extensions.asked_of.remove(root);
        self.extensions.later.remove(root);
        self.extensions.off.remove(root);
    }

    /// The status bar's words of an installation; empty: none goes on.
    pub(crate) fn languages_words(&self) -> String {
        live::status_words(&self.extensions.all, &self.extensions.installing)
    }

    /// A project was asked what it lacks: a change of the packs can change the answer.
    pub(crate) fn languages_asked(&self) -> bool {
        !self.extensions.asked_of.is_empty()
    }

    /// An installation of this editor's question is not at its end.
    pub(crate) fn languages_coming(&self) -> bool {
        !self.languages_words().is_empty()
    }

    pub(crate) fn unbind_extensions(&mut self, tab: u64) {
        let x = &mut self.extensions;
        if let Some(mut page) = x.pages.remove(&tab) {
            self.engine.write(Origin::Model, |w| {
                put(w, page.rows, &mut page.shown, Vec::new());
                put(w, page.lines, &mut page.held, Vec::new());
            });
        }
    }

    /// Window OS shows a page with a question over it.
    pub(crate) fn extensions_asks(&mut self, os: u64) -> bool {
        if self.extensions.offer.is_none() {
            return false;
        }
        let tab = self.current_tab(os);
        tab.is_some_and(|t| self.extensions.pages.contains_key(&t.0))
    }

    pub(crate) fn extensions_tabs(&self) -> Vec<u64> {
        self.extensions.pages.keys().copied().collect()
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn extensions_again(&mut self, name: impl Fn(u64) -> String) {
        let Some(shared) = self.extensions.shared else {
            return;
        };
        for (tab, page) in &self.extensions.pages {
            page::install(self.docs.documents(), &name(*tab), page.core(shared));
        }
    }

    /// Write what the views show: the question, and in each tab the head, the list and the picked one's lines, over the
    /// project of the tab's window.
    fn draw_extensions(&mut self) {
        let Some(shared) = self.extensions.shared else {
            return;
        };
        let tabs: Vec<(u64, u64)> = (self.extensions.pages.iter())
            .map(|(tab, page)| (*tab, page.os))
            .collect();
        let tabs: Vec<(u64, Option<std::path::PathBuf>)> = tabs
            .into_iter()
            .map(|(tab, os)| (tab, self.root_at(os).map(std::path::Path::to_path_buf)))
            .collect();
        let x = &mut self.extensions;
        x.asked = self.engine.peek(shared.query);
        x.keys.clear();
        for (tab, root) in tabs {
            let key = root.clone().unwrap_or_default();
            let mut all = x.all.clone();
            // only the project's question knows how many files each language has
            if let Some(missing) = x.lacking.get(&key) {
                for l in &mut all {
                    let of = missing.languages.iter().find(|m| m.id == l.id);
                    l.files = of.map_or(0, |m| m.files);
                }
            }
            // with no project there is nothing to turn off
            let off = root.as_ref().and_then(|_| x.off.get(&key));
            let mut rows = rows::list(&all, x.tab, &x.asked, &x.picked, &x.folded);
            // one whose card says that it cannot be added offers no button in the list either
            if let Some(c) = x.card.as_ref().filter(|c| c.refused.is_some()) {
                for row in rows.iter_mut().filter(|r| r.key == c.id) {
                    row.button.clear();
                }
            }
            // with the list gone, "all are installed" would be false
            if x.gone && x.asked.is_empty() {
                for row in rows.iter_mut().filter(|r| r.kind == "none") {
                    "The list is gone: get it again.".clone_into(&mut row.name);
                }
                if rows.iter().any(|r| r.kind == "none") {
                    rows.push(rows::get_row(x.getting, &x.error));
                }
            }
            x.keys.extend(rows.iter().map(|r| (r.id, r.key.clone())));
            let rows: Vec<(u64, ExtensionRow)> = rows.into_iter().map(|r| (r.id, r)).collect();
            let lines = match &x.card {
                Some(c) => Some(card::card_lines(c)),
                None => x
                    .page
                    .as_ref()
                    .filter(|(id, _)| *id == x.picked)
                    .map(|(id, page)| {
                        card::page_lines(page, !off.is_some_and(|off| off.contains(id)))
                    }),
            };
            let lines: Vec<(u64, ExtensionLine)> =
                (0u64..).zip(lines.unwrap_or_default()).collect();
            let head = head_of(x, &all, off);
            let Some(page) = x.pages.get_mut(&tab) else {
                continue;
            };
            page.root = root;
            self.engine.write(Origin::Model, |w| {
                page.head.update(w, |m| *m = head);
                put(w, page.rows, &mut page.shown, rows);
                put(w, page.lines, &mut page.held, lines);
            });
        }
        let (asked, items) = sheet::parts(x.offer.as_ref());
        self.engine.write(Origin::Model, |w| {
            shared.sheet.update(w, |m| *m = asked);
            put(w, shared.items, &mut x.items, items);
        });
        self.all_dirty();
    }

    /// The turn's end: the typed letters of the search field reach the list. True when it changed.
    pub(crate) fn sync_extensions(&mut self) -> bool {
        let Some(shared) = self.extensions.shared else {
            return false;
        };
        let pages = &self.extensions.pages;
        if pages.is_empty() {
            return false;
        }
        // a window that shows another project now draws its page again
        let moved = pages
            .values()
            .any(|p| self.root_at(p.os) != p.root.as_deref());
        if !moved && self.engine.peek(shared.query) == self.extensions.asked {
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
            let root = self.root_at(os).map(std::path::Path::to_path_buf);
            let refused = self.refused_of(root.as_deref());
            let x = &mut self.extensions;
            // a question that was taken away while an installation runs comes back as it stands now
            if x.offer.is_none() {
                x.offer = live::progress(&x.all, &x.installing, x.offered_of.as_deref());
            }
            if x.offer.is_none()
                && let Some(root) = root
                && let Some(missing) = x.still(&root)
                && let Some((offer, ids)) = live::first_question(&missing, &refused)
            {
                x.offer = Some(offer);
                x.offered = ids;
                x.offered_of = Some(root);
            }
            self.open_extensions(os)?;
            self.draw_extensions();
            return Ok(self.all_dirty());
        }
        if id == "extensions.sheet-never" {
            let x = &mut self.extensions;
            x.offer = None;
            let names = x.offered.iter().cloned().collect();
            let root = x.offered_of.clone();
            self.refuse_languages(root.as_deref(), names)?;
            self.draw_extensions();
            self.sync_chrome();
            return Ok(self.all_dirty());
        }
        let x = &mut self.extensions;
        // the line of the question under the press
        let item = arg.and_then(|a| x.items.iter().find(|(_, o)| o.erase() == a));
        let item = item.map(|(id, _)| *id);
        // the row under the press: its language or section
        let mut shown = x.pages.values().flat_map(|p| p.shown.iter());
        let row = arg.and_then(|a| shown.find(|(_, o)| o.erase() == a));
        let key = row.and_then(|(id, _)| x.keys.get(id)).cloned();
        x.error = String::new();
        // the row under the press, else the picked one: a kept version's line is of that one
        let id_of = key.clone().unwrap_or_else(|| x.picked.clone());
        match id {
            "extensions.installed" => x.tab = Tab::Installed,
            "extensions.updates" => x.tab = Tab::Updates,
            "extensions.available" => x.tab = Tab::Available,
            "extensions.back" => {
                x.picked = String::new();
                x.card = None;
            }
            "extensions.pick" => {
                x.picked = key.unwrap_or_default();
                x.card = None;
                let id = x.picked.clone();
                if !id.is_empty() {
                    self.read_page(id);
                }
            }
            "extensions.review" => {
                x.picked.clone_from(&id_of);
                x.card = None;
                self.inspect(json!({ "id": id_of }))?;
            }
            "extensions.add" => x.adding = !x.adding,
            "extensions.add-go" => {
                // only the press looks at the address
                let typed = x.shared.map(|c| self.engine.peek(c.address));
                let address = typed.unwrap_or_default().trim().to_owned();
                if !address.starts_with("https://") {
                    return Err(villa::Error::invalid(
                        "Type the address of a repository: it starts with https://.",
                    ));
                }
                self.inspect(json!({ "address": address }))?;
            }
            "extensions.card-close" => x.card = None,
            "extensions.card-go" => {
                let Some(c) = x.card.take().filter(|c| c.refused.is_none()) else {
                    return Ok(Changed::Nothing);
                };
                x.adding = false;
                if c.installed.is_some() {
                    self.shelf_call("extensions/update", json!({ "id": c.id, "hash": c.hash }))?;
                } else {
                    self.shelf_call(
                        "extensions/add",
                        json!({
                            "address": c.address,
                            "commit": c.commit,
                            "hash": c.hash,
                            "endings": c.endings,
                        }),
                    )?;
                }
            }
            "extensions.go-back" => {
                self.shelf_call("extensions/back", json!({ "id": id_of }))?;
            }
            "extensions.turn-off-here" => self.turn_off_here(os, &id_of)?,
            "extensions.fold" => {
                if let Some(section) = key
                    && !x.folded.remove(&section)
                {
                    x.folded.insert(section);
                }
            }
            "extensions.tick" => {
                if let (Some(offer), Some(line)) = (x.offer.as_mut(), item) {
                    offer.tick(line);
                }
            }
            "extensions.sheet-close" => {
                if x.offer.take().is_some_and(|o| o.kind == "progress") {
                    self.shelf_call("extensions/stop", json!({}))?;
                }
            }
            // an installation goes on: only its button stops it
            "extensions.sheet-hide" => x.offer = None,
            "extensions.sheet-go" => self.extensions_go()?,
            "extensions.not-now" => {
                x.offer = None;
                if let Some(root) = self.root_at(os).map(std::path::Path::to_path_buf) {
                    self.extensions.later.insert(root);
                }
                self.sync_chrome();
            }
            "extensions.install" | "extensions.update" | "extensions.remove" => {
                if id_of.is_empty() {
                    return Err(villa::Error::invalid("Pick an extension first."));
                }
                // an announced one is added as Add by address does it: the press fetches its card, then the yes
                if let Some(l) = x.all.iter().find(|l| l.id == id_of && l.announced) {
                    let address = l.address.clone();
                    if id == "extensions.install" {
                        x.picked = id_of;
                        x.card = None;
                        self.inspect(json!({ "address": address }))?;
                        self.draw_extensions();
                    }
                    return Ok(self.all_dirty());
                }
                match id {
                    "extensions.install" => {
                        self.shelf_call("extensions/install", json!({ "ids": [id_of] }))?;
                    }
                    // an update that may ask for more goes by its card
                    "extensions.update" => {
                        if x.all.iter().any(|l| l.id == id_of && l.asks == Some(false)) {
                            self.shelf_call("extensions/update", json!({ "id": id_of }))?;
                        } else {
                            self.inspect(json!({ "id": id_of }))?;
                        }
                    }
                    _ => {
                        // the page says whether something is lost with it: read at the press, as the agent may
                        // have made its folder since the page was read
                        x.removing = Some((id_of.clone(), os));
                        self.hub_runs()?;
                        self.read_page(id_of);
                    }
                }
            }
            "extensions.keep" => x.ask = None,
            "extensions.remove-yes" => {
                let Some((id, _)) = x.ask.take() else {
                    return Ok(Changed::Nothing);
                };
                self.shelf_call("extensions/remove", json!({ "id": id, "confirmed": true }))?;
            }
            "extensions.stop" => self.shelf_call("extensions/stop", json!({}))?,
            "extensions.refresh" => {
                self.shelf_call("extensions/refresh", json!({}))?;
                self.extensions.getting = true;
            }
            _ => return Ok(Changed::Nothing),
        }
        self.draw_extensions();
        Ok(self.all_dirty())
    }
}

impl App {
    /// The removal of ID, pressed in window OS, now that its page is read: asked first when the folder of its agent
    /// program holds something, as nothing brings that back.
    fn go_remove(&mut self, os: u64, id: String) {
        let x = &mut self.extensions;
        let page = x.page.as_ref();
        if page.is_some_and(|(of, page)| *of == id && page.keeps) {
            let name = x.all.iter().find(|l| l.id == id);
            let name = name.map_or_else(|| id.clone(), |l| l.name.clone());
            x.ask = Some((id, name));
            self.docs.documents().clear_focus(os);
        } else if let Err(e) = self.shelf_call("extensions/remove", json!({ "id": id })) {
            e.message().clone_into(&mut self.extensions.error);
        }
    }

    /// The key EV while the question of a removal in window OS has the keys: they are for its two buttons only, and
    /// Escape keeps what is there.
    pub(crate) fn extensions_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        self.extensions.ask.as_ref()?;
        let buttons: Vec<_> = {
            let docs = self.docs.docs();
            let tagged = docs.tagged(os, page::ASK);
            tagged.into_iter().filter(|b| docs.focusable(*b)).collect()
        };
        let focused = self.docs.docs().focused(os);
        let at = focused.and_then(|f| buttons.iter().position(|b| *b == f))?;
        let back = match ev.key {
            KeyCode::Named(Named::Enter) => return None,
            KeyCode::Named(Named::Escape) => {
                return Some(self.extensions_press(os, "extensions.keep", None));
            }
            KeyCode::Named(Named::Tab) => ev.shift,
            KeyCode::Named(Named::Left) => true,
            KeyCode::Named(Named::Right) => false,
            _ => return Some(Changed::Nothing),
        };
        let n = buttons.len();
        let next = if back { (at + n - 1) % n } else { (at + 1) % n };
        if let Some(b) = buttons.get(next) {
            self.docs.documents().set_focus(os, *b);
        }
        Some(self.all_dirty())
    }
}

macro_rules! extensions_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            $(group: $group,)?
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
    "Look at it",
    "Get the card of what is at the typed address. Nothing is installed.",
    KeyOnly
);
extensions_command!(
    "extensions.review",
    "What it asks for",
    "Show what the newer version has and can reach, before a yes.",
    KeyOnly
);
extensions_command!(
    "extensions.card-go",
    "Say yes",
    "Install what the card shows.",
    KeyOnly
);
extensions_command!(
    "extensions.card-close",
    "Keep what is here",
    "Close the card and install nothing.",
    KeyOnly
);
extensions_command!(
    "extensions.go-back",
    "Go back",
    "Use the version that is kept on this machine.",
    KeyOnly
);
extensions_command!(
    "extensions.turn-off-here",
    "Turn off in this project",
    "Turn the extension off or on for this project.",
    KeyOnly
);
extensions_command!(
    "extensions.tick",
    "Choose the language",
    "Choose the language of the line, or leave it.",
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
    "extensions.sheet-hide",
    "Hide the question",
    "Take the question away; an installation that runs goes on.",
    KeyOnly
);
extensions_command!(
    "extensions.open",
    "Extensions",
    "Show the languages that are installed and those that can be.",
    Palette,
    bod::Group::at(bod::Menu::File, 3, 10)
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
    "extensions.keep",
    "Keep",
    "Close the question and remove nothing.",
    KeyOnly
);
extensions_command!(
    "extensions.remove-yes",
    "Remove",
    "Remove the extension and the folder of its agent program.",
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
