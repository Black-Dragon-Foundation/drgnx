//! What a menu is about: the thing under the pointer, or the one that has the keys.

use kvardi::Lp;
use mynd::Pointed;
use mynd::{BlockId, LpRect};
use smidja::{GroupId, TabId};
use tafl::AnyObj;

use super::place::At;
use super::rows::Target;
use crate::explorer::{File, path_of};
use crate::frame::App;
use crate::models::chrome::Crumbs;
use crate::models::notices::NoticeRow;
use crate::models::workbench::Tab;

/// The tags that say what a part of the window is. The breadcrumb's folders have `crumb:1` and so on.
const NAME: &str = "title-name";
const INDEX: &str = "index";
const POSITION: &str = "position";
const EXPLORER: &str = "explorer";
const MORE: &str = "explorer-more";
const CRUMB: &str = "crumb:";

/// A thing that has a menu.
pub(crate) struct Found {
    pub on: Target,
    /// The block that is drawn as the thing whose menu is open: its row, or its tab. It looks the same for each menu.
    pub ring: Option<BlockId>,
}

fn quiet(on: Target) -> Found {
    Found { on, ring: None }
}

impl App {
    /// The thing at AT in window OS. A row of the Agents, the Clipboard or the History is the selected one then; a text has
    /// its cursor there, or keeps its selection; nothing opens.
    pub(super) fn thing_at(&mut self, os: u64, at: (Lp, Lp)) -> Option<Found> {
        // the card and the list of projects have no menu, and the question over the agents is answered first
        if self.covered(os) || self.agents_ask_at(os, at) {
            return None;
        }
        let docs = self.docs.docs();
        let blocks = docs.hit(os, at)?.blocks;
        let mut found = self.thing_in(os, &blocks);
        if found.is_none()
            && let Some((view, under)) =
                self.docs
                    .documents()
                    .press_for_menu(&mut self.engine, os, at)
        {
            if let Some(tab) = self.tab_of_view(view) {
                self.work_in_tab(os, tab);
            }
            self.sync_chrome();
            let n = self.docs.docs().view_number(view);
            let on = match under {
                Pointed::Text => Some(Target::Text(view, n)),
                Pointed::Line(line) => self.line_target(view, line),
            };
            found = on.map(quiet);
        }
        let mut found = found?;
        match &found.on {
            Target::Agent(agent) => {
                let agent = agent.clone();
                self.choose_agent(os, &agent);
            }
            Target::Kept(session) => {
                let session = session.clone();
                self.choose_kept(os, &session);
            }
            Target::Piece(tab, piece) => self.choose_piece(*tab, *piece),
            Target::Step(tab, step) => {
                let (tab, step) = (*tab, step.clone());
                self.choose_step(tab, &step);
            }
            _ => {}
        }
        found.ring = match &found.on {
            Target::Did(..) | Target::Changed(_) => self.docs.docs().acts_at(os, at),
            on => self.ring_of(on, &blocks),
        };
        Some(found)
    }

    /// The block of BLOCKS, the innermost first, that is drawn as ON while its menu is open. A part of the window that is no
    /// row and no tab has none.
    fn ring_of(&self, on: &Target, blocks: &[BlockId]) -> Option<BlockId> {
        let docs = self.docs.docs();
        match on {
            // the whole tab, also when its close button was clicked
            Target::Tab(_) => {
                let acts = |b: &&BlockId| docs.press_of(&[**b]).is_some();
                blocks.iter().rev().find(acts).copied()
            }
            Target::Agent(_)
            | Target::Kept(_)
            | Target::Piece(..)
            | Target::Step(..)
            | Target::Debug(_)
            | Target::File(_)
            | Target::Folder(_) => {
                let item = |b: &&BlockId| docs.kind(**b) == Some("item");
                blocks.iter().find(item).copied()
            }
            _ => None,
        }
    }

    /// The thing that has the keys of window OS, and where its menu stands.
    pub(crate) fn thing_with_keys(&mut self, os: u64) -> Option<(Found, At)> {
        // the question over the agents is answered first
        if self.covered(os) || (self.agents_ask_over(os) && self.agents_have_keys(os)) {
            return None;
        }
        let nowhere = LpRect::new(Lp(0.0), Lp(0.0), Lp(0.0), Lp(0.0));
        let docs = self.docs.docs();
        let rect = |b: Option<BlockId>| b.and_then(|b| docs.placed(b)).map(|p| p.rect);
        let focused = docs.focused(os);
        let own = rect(focused).unwrap_or(nowhere);
        let of_row = |on: Target, row: Option<BlockId>, rect: Option<LpRect>| {
            Some((Found { on, ring: row }, At::Row(rect.unwrap_or(own))))
        };
        if let Some((agent, row)) = self.agent_with_keys(os) {
            return of_row(Target::Agent(agent), row, rect(row));
        }
        if let Some(view) = docs.keys_view(os) {
            let caret = focused.and_then(|b| docs.caret(b));
            let n = docs.view_number(view);
            let seen = self.docs.documents().cursor_row(view);
            let row = seen.map(|(text, row)| row.unwrap_or(LpRect { h: Lp(0.0), ..text }));
            let at = caret.or(row).unwrap_or(own);
            return Some((quiet(Target::Text(view, n)), At::Thing(at)));
        }
        if let Some((session, row)) = self.kept_with_keys(os) {
            let docs = self.docs.docs();
            let at = row.and_then(|b| docs.placed(b)).map(|p| p.rect);
            return of_row(Target::Kept(session), row, at);
        }
        if let Some(((session, block), row)) = self.did_with_keys(os) {
            let at = self.docs.docs().placed(row).map(|p| p.rect);
            return of_row(Target::Did(session, block), Some(row), at);
        }
        if let Some((on, button)) = self.talk_with_keys(os) {
            let docs = self.docs.docs();
            let button = button.and_then(|b| docs.placed(b)).map(|p| p.rect);
            return Some((quiet(on), At::Thing(button.unwrap_or(own))));
        }
        let docs = self.docs.docs();
        let rect = |b: Option<BlockId>| b.and_then(|b| docs.placed(b)).map(|p| p.rect);
        if let Some((tab, piece, row)) = self.piece_with_keys(os) {
            return of_row(Target::Piece(tab, piece), row, rect(row));
        }
        if let Some((on, row)) = self.changed_with_keys(os) {
            return of_row(Target::Changed(on), row, rect(row));
        }
        if let Some((tab, step, row)) = self.step_with_keys(os) {
            return of_row(Target::Step(tab, step), row, rect(row));
        }
        if let Some((on, row)) = self.debug_row_with_keys(os) {
            let at = self.docs.docs().placed(row).map(|p| p.rect);
            return Some((
                Found {
                    on: Target::Debug(on),
                    ring: Some(row),
                },
                At::Row(at.unwrap_or(own)),
            ));
        }
        let focused = focused?;
        // the selected row of the Explorer, when its list has the keys
        let docs = self.docs.documents();
        let picked = docs.selected_item(&mut self.engine, os, "explorer");
        let docs = self.docs.docs();
        let row = picked.and_then(|o| Some((o, docs.item_block(focused, o.key())?)));
        if let Some((o, row)) = row {
            let at = docs.placed(row).map(|p| p.rect);
            return of_row(self.explorer_thing(o)?, Some(row), at);
        }
        let blocks = docs.above(focused);
        let mut found = self.thing_in(os, &blocks)?;
        found.ring = self.ring_of(&found.on, &blocks);
        Some((found, At::Thing(own)))
    }

    /// What one of BLOCKS, the innermost first, stands for in window OS.
    fn thing_in(&mut self, os: u64, blocks: &[BlockId]) -> Option<Found> {
        // a tab is no presentation of its own: its row and its close button say which one it is
        let pressed = self.docs.docs().press_of(blocks).and_then(|(_, arg)| arg);
        if let Some(tab) = pressed.and_then(|o| o.downcast::<Tab>()) {
            let id = self.workbench.snapshot(&mut self.engine).tab_id(tab)?;
            return Some(quiet(Target::Tab(TabId(id))));
        }
        blocks.iter().find_map(|b| self.thing_of(os, *b)).map(quiet)
    }

    fn thing_of(&mut self, os: u64, b: BlockId) -> Option<Target> {
        let docs = self.docs.docs();
        let kind = docs.kind(b);
        // a field over a text has no menu: what it opens would take the place of the list that the field is in
        if kind == Some("input") {
            return self.docs.layer(os).is_none().then_some(Target::Field(b));
        }
        let object = docs.object(b);
        if let Some(tag) = docs.tag(b).map(str::to_owned) {
            match tag.as_str() {
                INDEX => return Some(Target::Index),
                POSITION => return Some(Target::Position),
                EXPLORER | MORE => return Some(Target::Explorer),
                NAME => {
                    let project = self.project_at(os)?;
                    return Some(Target::Project(project.root().to_path_buf()));
                }
                _ => {}
            }
            if let Some(on) = self.agents_tagged(os, &tag) {
                return Some(on);
            }
            if let Some((tab, file)) = self.history_of_head(&tag) {
                return Some(Target::Past(tab, file));
            }
            if let Some(n) = tag.strip_prefix(CRUMB).and_then(|n| n.parse().ok()) {
                return self.crumb(object?, Some(n));
            }
        }
        if !matches!(kind, Some("show" | "item")) {
            return None;
        }
        let object = object?;
        if crate::debug::is_row(object) {
            return Some(Target::Debug(object));
        }
        if object.downcast::<File>().is_some() {
            return self.explorer_thing(object);
        }
        if let Some(notice) = object.downcast::<NoticeRow>() {
            let id = self.rows.id_of(&mut self.engine, notice)?;
            return Some(Target::Notice(id));
        }
        if object.downcast::<Crumbs>().is_some() {
            return self.crumb(object, None);
        }
        if let Some(agent) = self.agent_at(os, object) {
            return Some(Target::Agent(agent));
        }
        if let Some(session) = self.kept_at(os, object) {
            return Some(Target::Kept(session));
        }
        if let Some((session, block)) = self.did_at(os, object) {
            return Some(Target::Did(session, block));
        }
        if let Some(on) = self.changed_at(os, object) {
            return Some(Target::Changed(on));
        }
        if let Some((tab, piece)) = self.piece_at(os, object) {
            return Some(Target::Piece(tab, piece));
        }
        let (tab, step) = self.step_at(os, object)?;
        Some(Target::Step(tab, step))
    }

    /// What the row of the object O of the Explorer stands for.
    fn explorer_thing(&mut self, o: AnyObj) -> Option<Target> {
        let row = self
            .explorers
            .values()
            .find_map(|x| x.row_of(&mut self.engine, o))?;
        Some(match row.kind.as_str() {
            "file" => Target::File(path_of(&row.path)),
            "folder" => Target::Folder(path_of(&row.path)),
            _ => Target::Explorer,
        })
    }

    /// The path of folder N, from 1, of the breadcrumb that is the object O, or of its file.
    fn crumb(&mut self, o: AnyObj, n: Option<usize>) -> Option<Target> {
        let group = self.chrome.group_of_crumbs(o.downcast::<Crumbs>()?)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let tab = snap.parts().groups.get(&GroupId(group))?.active?;
        let path = self.path_of_tab(tab)?;
        let Some(n) = n else {
            return Some(Target::Path(path));
        };
        let folders = self.crumbs_of(&path).0.split(" \u{203a} ").count();
        let above = path.ancestors().nth((folders + 1).checked_sub(n)?)?;
        Some(Target::Path(above.to_path_buf()))
    }
}
