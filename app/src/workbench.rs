//! The app's workbench: what the editor declares to `smidja`, how a window gets its workbench and its documents, how an
//! intent runs, and what a click on a part of the chrome does (docs/develop/workbench.md).
//!
//! The workbench's one store is [`models::workbench`](crate::models::workbench). An intent reads it as a [`Snap`], runs
//! on a [`smidja::Draft`] inside [`smidja::transact`], and goes back in one write ([`App::intent`]). The chrome's view
//! models (title row, status bar, breadcrumb, dock headers, each window's view) are written in the same step
//! ([`App::sync_chrome`]). A click is a hit on the documents' last frame, and the button's own command ([`App::click`]).

use runstav::path_text;
use serde_json::{Value, json};
use smidja::{
    Decl, Draft, FocusTarget, GroupId, How, Keeps, OpenOpts, Origin, PanelDecl, Parts, Ref,
    Refusal, Region, TabFields, TabId, WinId, WinSize, WorkbenchRead,
};
use std::path::{Path, PathBuf};

use crate::chooser::Purpose;
use crate::chrome::Mode;
use crate::explorer::Intent;
use crate::frame::{App, Changed, Win, WindowAct};
use crate::models::chrome::{Crumbs, DockHeader, Parts as ChromeParts, StatusBar, TitleRow};
use crate::models::notices::{NoticeRow, OPEN_PROJECT};
use crate::models::view::{ChromeObjs, spec_of};
use crate::models::workbench::{Group, Tab};
use crate::nav::FileStatus;
use crate::project::Wanted;
use crate::restore::kept;
use crate::side::SideView;

/// What a file command says that the editor cannot do yet.
fn not_yet() -> villa::Error {
    villa::Error::unavailable("The editor cannot do this yet.")
}

/// The left dock's width at the start: the approved look's explorer (`docs/specs/drgnx/the-look/window-dark.html`).
pub const LEFT_WIDTH: u32 = 248;

/// The title of the left dock's card and of the right one's. The head of the Explorer has the left one.
pub(crate) const LEFT_TITLE: &str = "Explorer";
/// The Explorer's place in the left panel.
pub(crate) const FILES: &str = "files";
const RIGHT_TITLE: &str = "Agents";

/// What the editor tells `smidja` it has: the left place that shows the project's files, and the right region's agent
/// panel. A place or a panel an app adds is one more declaration; `smidja` names none of them.
pub fn declarations() -> Vec<Decl> {
    vec![
        // the left panel's views, in the order of the list: one line each
        place(
            FILES,
            "files",
            "Explorer",
            "explorer.focus",
            "explorer",
            Keeps::State(kept::EXPLORER),
        ),
        Decl::Place {
            place: crate::scm::DOC.into(),
            icon: "git-branch".into(),
            title: "Source Control",
            command: "scm.focus",
            view: Some(crate::scm::DOC.into()),
            sections: Vec::new(),
            home: None,
            foot: false,
            keeps: Keeps::Nothing("It shows what the repository holds, and reads it again."),
        },
        Decl::Place {
            place: crate::debug::DOC.into(),
            icon: "bug".into(),
            title: "Run and Debug",
            command: "debug.focus",
            view: Some(crate::debug::DOC.into()),
            sections: Vec::new(),
            home: None,
            foot: false,
            keeps: Keeps::Nothing("The sessions and the breakpoints are the hub's."),
        },
        Decl::Panel(PanelDecl {
            name: "agent".into(),
            icon: "bot".into(),
            inspector: false,
            urgent: true,
            keeps: Keeps::State(kept::AGENTS),
        }),
        place(
            crate::work::PLACE,
            "circle-check",
            "Work",
            "work.focus",
            crate::work::PLACE,
            Keeps::State(kept::WORK),
        ),
        Decl::PageKind {
            kind: crate::cards::PAGE.into(),
            keyed: false,
            title: "Cards".into(),
            icon: "shield".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It reads the open cards again."),
        },
        Decl::PageKind {
            kind: crate::work::PAGE.into(),
            keyed: false,
            title: "Work".into(),
            icon: "circle-check".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::State(kept::WORK),
        },
        // each window has its own, in a tab ([`crate::clipboard`])
        Decl::PageKind {
            kind: crate::clipboard::act::PAGE.into(),
            keyed: false,
            title: "Clipboard".into(),
            icon: "clipboard".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::State(kept::CLIPBOARD),
        },
        Decl::PageKind {
            kind: crate::forget::PAGE.into(),
            keyed: false,
            title: "Delete a text".into(),
            icon: "trash-2".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It has the words of a text that the user wants to be gone."),
        },
        // one for each terminal of the hub
        Decl::PageKind {
            kind: crate::terminal::PAGE.into(),
            keyed: true,
            title: "Terminal".into(),
            icon: "terminal".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("Its program is the hub's, which offers it again."),
        },
        Decl::PageKind {
            kind: crate::rules::PAGE.into(),
            keyed: false,
            title: "Allowed without a question".into(),
            icon: "shield".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It shows what the hub holds, and reads it again."),
        },
        Decl::PageKind {
            kind: crate::extensions::PAGE.into(),
            keyed: false,
            title: "Extensions".into(),
            icon: "blocks".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It shows what the hub holds, and reads it again."),
        },
        Decl::PageKind {
            kind: crate::debug::code::PAGE.into(),
            keyed: false,
            title: "Memory and machine code".into(),
            icon: "braces".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It reads a running program, which ends with its session."),
        },
        Decl::PageKind {
            kind: crate::debug::console::PAGE.into(),
            keyed: false,
            title: "Debug Console".into(),
            icon: "terminal".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It shows the output of a program, which ends with its session."),
        },
        Decl::PageKind {
            kind: crate::history::act::PAGE.into(),
            keyed: false,
            title: "History".into(),
            icon: "history".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::State(kept::HISTORY),
        },
        Decl::PageKind {
            kind: crate::settings::view::PAGE.into(),
            keyed: false,
            title: "Settings".into(),
            icon: "settings".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It shows what the settings files say, and reads them again."),
        },
        // one for each agent
        Decl::PageKind {
            kind: crate::review::REVIEW.into(),
            keyed: true,
            title: "Review".into(),
            icon: "git-branch".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::State(kept::REVIEW),
        },
        // one for each step, turn or session
        Decl::PageKind {
            kind: crate::review::CARD.into(),
            keyed: true,
            title: "Undo agent\u{2019}s work".into(),
            icon: "rotate-ccw".into(),
            place: None,
            selects: None,
            view: None,
            keeps: Keeps::Nothing("It shows what an undo would do at the moment when it opened."),
        },
    ]
}

/// A view of the left panel: PLACE with its row in the list of the views (ICON, TITLE, the key of COMMAND). The left
/// panel shows the document VIEW for it, and COMMAND shows it ([`App::show_place`]).
fn place(
    place: &str,
    icon: &str,
    title: &'static str,
    command: &'static str,
    view: &str,
    keeps: Keeps,
) -> Decl {
    Decl::Place {
        place: place.into(),
        icon: icon.into(),
        title,
        command,
        view: Some(view.into()),
        sections: Vec::new(),
        home: None,
        foot: false,
        keeps,
    }
}

/// The view of the left panel that the command ID shows.
pub(crate) fn place_of_command(id: &str) -> Option<String> {
    declarations().into_iter().find_map(|d| match d {
        Decl::Place { place, command, .. } if command == id => Some(place),
        _ => None,
    })
}

bod::command! {
    id: "panel.views",
    title: "Choose the view of the left panel",
    doc: "Open the list of the views under the title of the left panel. Up and Down to choose, Enter to show, Esc to close.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "panel": "views" })),
}

bod::command! {
    id: "panel.toggle",
    title: "Show or hide the left panel",
    doc: "Show the left panel with the view it had, or hide it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 1, 10),
    handler: |_cx, _args| Ok(json!({ "panel": "toggle" })),
}

bod::command! {
    id: "window.close",
    title: "Close the window",
    doc: "Close this window. The last window closed ends the editor.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 2, 1).short("Close the window"),
    handler: |_cx, _args| Ok(json!({ "window": "close" })),
}

bod::command! {
    id: "window.minimise",
    title: "Minimise the window",
    doc: "Hide this window in the task bar.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 1, 1).short("Minimise"),
    handler: |_cx, _args| Ok(json!({ "window": "minimise" })),
}

bod::command! {
    id: "window.maximise",
    title: "Maximise or restore the window",
    doc: "Make this window fill the screen, or put it back at its size.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 1, 2).short("Maximise or restore"),
    handler: |_cx, _args| Ok(json!({ "window": "maximise" })),
}

bod::command! {
    id: "tab.activate",
    title: "Show a tab",
    doc: "Make the tab that was clicked the active tab of its group, and focus its group. A click on a tab runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "tab": "activate" })),
}

bod::command! {
    id: "tab.close",
    title: "Close a tab",
    doc: "Close the tab that was clicked. A click on a tab's close button runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    group: bod::Group::at(bod::Menu::File, 4, 1).short("Close the tab"),
    handler: |_cx, _args| Ok(json!({ "tab": "close" })),
}

bod::command! {
    id: "notices.dismiss",
    title: "Dismiss a notice",
    doc: "Take the notice that was clicked away. A click on a notice's close button runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "notices": "dismiss" })),
}

bod::command! {
    id: "notices.act",
    title: "Do what a notice offers",
    doc: "Run the command of the notice's button in the window that shows it, and take the notice away. A click on the button runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "notices": "act" })),
}

bod::command! {
    id: "notices.copy-path",
    title: "Copy the path in a notice",
    doc: "Put the path that a notice names on the clipboard: of the notice whose button was clicked, else of the newest one that names a path.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "notices": "copy-path" })),
}

bod::command! {
    id: "chrome.reset",
    title: "Reset a chrome part",
    doc: "Put the override of the chrome part PART (`window`, `title_row`, `tabs`, `strip`, `breadcrumb`, `status_bar`, `dock_header` or `notices`) aside as `<part>.luau.bak-<stamp>` in the chrome folder, and run the part the editor ships. The file is never deleted.",
    args: bod::ArgSpec::of(&[("part", "The chrome part's name.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| {
        let part = args["part"].as_str().ok_or_else(|| {
            villa::Error::invalid("chrome.reset needs a `part`, the name of a chrome part.")
        })?;
        Ok(json!({ "chrome": "reset", "part": part }))
    },
}

/// The documents the editor itself registers beside the chrome's shipped parts: every set of documents gets them, the
/// first one and each one made again.
pub(crate) fn install_documents(
    docs: &mut mynd::Documents,
    welcome: &crate::start::Welcome,
    palette: &crate::palette::Models,
    projects: &crate::projects::Models,
    folders: &crate::folder_ask::Models,
    menus: &crate::menus::Menus,
) {
    welcome.install(docs);
    palette.install(docs);
    menus.install(docs);
    projects.install(docs, welcome);
    folders.install(docs);
    docs.present::<crate::clipboard::PieceRow>();
    docs.present::<crate::forget::ForgetRow>();
    docs.present::<crate::history::page::HistoryRow>();
    docs.present::<crate::pane::CompareRow>();
    docs.present::<crate::review::FileRow>();
    docs.present::<crate::review::TextRow>();
}

impl App {
    /// The chrome's documents are made again for MODE, and every window opens them again: the shipped parts and, in
    /// [`Mode::Overrides`], the overrides of the folder (`--default-chrome` is [`Mode::Shipped`]).
    pub fn start_chrome(&mut self, b: &saman::Blocking, mode: Mode) -> villa::Result<()> {
        let ids: Vec<u64> = self.docs.windows();
        for id in &ids {
            self.docs.close_window(&mut self.engine, *id);
        }
        (self.projects.at, self.palette.at) = (None, None);
        self.menus.forget();
        // the texts, their undo and the saves on their way go over to the new documents
        let texts = mynd::Documents::succeed(self.docs.documents());
        self.docs = crate::chrome::ChromeDocs::over(
            b,
            &mut self.engine,
            mode,
            self.notices.clone(),
            texts,
        )?;
        self.install_explorer();
        install_documents(
            self.docs.documents(),
            &self.welcome,
            &self.palette,
            &self.projects,
            &self.folders,
            &self.menus,
        );
        self.agents_again();
        // the views were the old documents': each tab's place and view is made again
        self.reset_panes();
        self.sync_panes();
        self.let_go_files();
        for id in ids {
            let size = self.windows.get(&id).map_or((1, 1), |w| w.size);
            self.open_docs(id, size)?;
        }
        self.sync_chrome();
        self.all_dirty();
        Ok(())
    }

    /// OS window ID has its workbench window and its documents.
    pub(crate) fn open_window_docs(&mut self, id: u64, size: (i32, i32)) -> villa::Result<()> {
        // what waits for the window's tabs is known before a tab is there
        let again = self.take_next_window(id);
        let last = self.last_id_kept();
        self.bind_agents(id);
        if let Some(zoom) = again.as_ref().and_then(|a| a.frame.zoom) {
            // the window has no picture yet: nothing has to be drawn again for it
            self.displays.set_window_zoom(id, zoom);
        }
        let scale = self.displays.scale(id).unwrap_or_default();
        let snap = self.workbench.snapshot(&mut self.engine);
        let (win, changes) = smidja::transact(&snap, |d| {
            if d.kinds().places.is_empty() {
                for decl in declarations() {
                    d.declare(decl);
                }
            }
            d.ids_after(last);
            let size = WinSize::Px {
                w: size.0.max(1) as u32,
                h: size.1.max(1) as u32,
            };
            let w = match &again {
                Some(again) => d.window_again(WinId(again.no.0), "main", size, scale.output, false),
                None => d.window_new("main", size, scale.output, false),
            };
            let kept = again
                .as_ref()
                .and_then(|a| crate::restore::layout::layout_of(&a.inside));
            if kept.is_some() {
                d.put_layout(w, kept.as_ref())?;
            } else {
                d.resize(w, Region::Left, LEFT_WIDTH, Origin::User)?;
            }
            Ok(w)
        })
        .map_err(|r| villa::Error::internal(format!("A window could not start: {r}")))?;
        self.workbench.write(&mut self.engine, &snap, &changes);
        self.wins.insert(id, win);
        self.open_projects.join(id);
        self.install_scm();
        self.install_debugger();
        // the window has its Explorer before its documents name it
        if self.sync_explorers() {
            self.explorer_step();
        }
        self.mark_places(true);
        self.sync_chrome();
        self.open_docs(id, size)
    }

    /// Window ID's documents open on its view.
    fn open_docs(&mut self, id: u64, size: (i32, i32)) -> villa::Result<()> {
        let view = self.views.obj(id).ok_or_else(|| {
            villa::Error::internal(format!("Window {id} has no view of the workbench."))
        })?;
        let scale = self.displays.scale(id).unwrap_or_default();
        // the documents lay out in the zoomed logical px: the window's device px over the effective scale
        let eff = scale.effective();
        let at = (
            size.0 as f32 * scale.output / eff,
            size.1 as f32 * scale.output / eff,
        );
        self.docs
            .open_window(&mut self.engine, id, view, self.rows.toasts, at)
    }

    /// OS window ID is gone: its documents, its view and its workbench window go.
    pub(crate) fn close_window_docs(&mut self, id: u64) {
        self.docs.close_window(&mut self.engine, id);
        if let Some(&w) = self.wins.get(&id) {
            for name in SideView::ALL.into_iter().filter_map(|k| k.own(w)) {
                self.docs.documents().unregister(&name);
            }
        }
        self.views.close(&mut self.engine, id);
        self.chrome.close(id);
        // the layout forgets the window and its tabs; the places of the run have them already. The last one stays: the
        // editor ends
        let place = self.wins.remove(&id);
        self.open_projects.leave(id);
        if !self.wins.is_empty() {
            self.sync_explorers();
        }
        if let Some(w) = place
            && !self.wins.is_empty()
        {
            let snap = self.workbench.snapshot(&mut self.engine);
            match smidja::transact(&snap, |d| d.window_close(w, Origin::User)) {
                Ok((_, changes)) => self.workbench.write(&mut self.engine, &snap, &changes),
                Err(r) => tracing::warn!("window {id} stays in the layout: {r}"),
            }
        }
    }

    /// OS window ID is SIZE (logical px) now: its workbench window is that size, so the docks fold and unfold by the one
    /// rule of the fold (a window that starts small and is then given room shows its docks).
    pub(crate) fn resize_workbench(&mut self, id: u64, size: (i32, i32)) {
        let scale = self.displays.scale(id).unwrap_or_default();
        let size = WinSize::Px {
            w: size.0.max(1) as u32,
            h: size.1.max(1) as u32,
        };
        if let Err(e) = self.intent(id, |d, w| d.set_window_size(w, size, scale.output)) {
            tracing::warn!("window {id}: its workbench did not follow its size: {e:?}");
        }
    }

    /// Whether window OS shows the start page: it has no project, also none whose folder is looked for, and no document of
    /// its own.
    pub(crate) fn shows_start(&mut self, os: u64) -> bool {
        let Some(&w) = self.wins.get(&os) else {
            return false;
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        self.root_at(os).is_none()
            && !draft
                .groups(w)
                .iter()
                .any(|g| !draft.tabs_of(*g).is_empty())
    }

    /// The workbench window of OS window ID.
    pub fn workbench_window(&self, id: u64) -> Option<WinId> {
        self.wins.get(&id).copied()
    }

    /// Run an intent F on OS window OS's workbench window, as one transaction: a refusal changes nothing. What changed
    /// shows at the next frame.
    pub fn intent<R>(
        &mut self,
        os: u64,
        f: impl FnOnce(&mut Draft, WinId) -> Result<R, Refusal>,
    ) -> Result<R, Refusal> {
        let w = self
            .wins
            .get(&os)
            .copied()
            .ok_or_else(|| Refusal::new("There is no such window."))?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let (r, changes) = smidja::transact(&snap, |d| f(d, w))?;
        if !changes.is_empty() {
            self.workbench.write(&mut self.engine, &snap, &changes);
            self.mark_places(false);
            self.sync_chrome();
            self.all_dirty();
        }
        Ok(r)
    }

    /// The workbench gets what the settings say of closed tabs, the drag distance, the fold of the left and the preview
    /// tab.
    pub(crate) fn take_limits(&mut self) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let (keep, drag, fold, preview) = (
            self.fixed.closed_tabs,
            self.fixed.drag_px as u32,
            self.fixed.fold_below,
            self.fixed.preview_tabs,
        );
        match smidja::transact(&snap, |d| d.set_limits(keep, drag, fold, preview)) {
            Ok((_, changes)) if !changes.is_empty() => {
                self.workbench.write(&mut self.engine, &snap, &changes);
                self.sync_chrome();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("the settings of the workbench: {e}"),
        }
    }

    /// The tab of window OS that has the keys, and whether its text has them (else its tab in the strip, its close button
    /// or a word of its place).
    pub(crate) fn focused_tab(&mut self, os: u64) -> Option<(TabId, bool)> {
        if let Some(view) = self.docs.docs().focused_view(os) {
            return self.tab_of_view(view).map(|t| (t, true));
        }
        // a command sent the keys to a text that no frame has built yet
        if let Some(tab) = self
            .docs
            .docs()
            .wanted_view(os)
            .and_then(|view| self.tab_of_cell(view))
        {
            return Some((tab, true));
        }
        if let Some(tab) = self.clip_at(os) {
            // the small list is over the text, and is no tab
            return self.is_page_tab(tab).then_some((TabId(tab), true));
        }
        if let Some(tab) = self.forget_at(os) {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self.rules_at(os) {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self.settings_at(os) {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self
            .work_tabs()
            .into_iter()
            .find(|t| self.has_work_keys(os, *t))
        {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self.past_at(os) {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self.review_at(os) {
            return Some((TabId(tab), true));
        }
        if let Some(tab) = self.talk_at(os) {
            return Some((TabId(tab), true));
        }
        let (_, arg) = self.docs.docs().focus_press(os)?;
        let arg = arg?;
        let strip = arg
            .downcast::<Tab>()
            .and_then(|o| self.workbench.snapshot(&mut self.engine).tab_id(o))
            .map(TabId);
        strip
            .or_else(|| self.tab_of_place(arg))
            .or_else(|| self.tab_of_strip(arg))
            .map(|t| (t, false))
    }

    /// The current tab of window OS's active group.
    pub(crate) fn current_tab(&mut self, os: u64) -> Option<TabId> {
        let w = self.wins.get(&os).copied()?;
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.read().active_tab(w)
    }

    /// Whether something that comes by itself, a question with an answer of the hub, may take the keys of window OS: they
    /// are in the part that asks, as HERE says, or they are nowhere. Every such question asks this first.
    pub(crate) fn keys_free(&self, os: u64, here: bool) -> bool {
        let docs = self.docs.docs();
        here || (docs.focused(os).is_none() && docs.wanted_view(os).is_none())
    }

    /// A command says where window OS's keys go: the text of tab TAB (when it is built). With no tab the window has no
    /// focus, and an `autofocus` block (the start page's) takes it. No other window changes.
    pub(crate) fn keys_to(&mut self, os: u64, tab: Option<TabId>) {
        if let Some(tab) = tab.filter(|t| self.is_clipboard(*t)) {
            return self.keys_to_clipboard(os, tab);
        }
        if let Some(tab) = tab.filter(|t| self.forget_tabs().contains(&t.0)) {
            return self.keys_to_forget(os, tab);
        }
        if let Some(tab) = tab.filter(|t| self.rules_tabs().contains(&t.0)) {
            return self.keys_to_rules(os, tab);
        }
        if let Some(tab) = tab.filter(|t| self.settings_tabs().contains(&t.0)) {
            return self.keys_to_settings(os, tab);
        }
        if let Some(tab) = tab.filter(|t| self.work_tabs().contains(&t.0)) {
            return self.keys_to_work(os, tab);
        }
        if let Some(tab) = tab.filter(|t| self.past.has(t.0)) {
            return self.keys_to_past(os, tab.0);
        }
        if let Some(tab) = tab.filter(|t| self.reviews.has(t.0)) {
            return self.keys_to_review(os, tab.0);
        }
        if let Some(tab) = tab.filter(|t| self.talk_tabs().contains(&t.0)) {
            return self.keys_to_talk(tab.0);
        }
        // a page has its own list: the keys never go to the text under it
        if let Some(name) = tab.and_then(|t| self.page_document(t)).map(str::to_owned) {
            self.docs.documents().want_list(os, &name);
            return;
        }
        match tab.and_then(|t| self.view_cell(t)) {
            Some(view) => self.docs.documents().focus_view(os, view),
            None => self.docs.documents().clear_focus(os),
        }
    }

    /// The user asks to open the file PATH in window OS: its tab shows it, and the keys go to its text.
    pub(crate) fn open_for_user(
        &mut self,
        os: u64,
        path: &Path,
        how: How,
    ) -> villa::Result<Changed> {
        let changed = self.open_tab(os, path, how)?;
        self.opened_as_page(os);
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        Ok(changed)
    }

    /// The user closes tab TAB of window OS: when it had the keys, they go to the tab that is current then in the active
    /// group. Keys that wait there for a paste go in first: the turn closes the tab after them.
    pub(crate) fn close_tab(&mut self, os: u64, tab: TabId) -> Result<(), Refusal> {
        if self.closes_after_held(os, tab) {
            return Ok(());
        }
        self.close_now(os, tab)
    }

    /// [`App::close_tab`], at once.
    pub(crate) fn close_now(&mut self, os: u64, tab: TabId) -> Result<(), Refusal> {
        let had = self.focused_tab(os).is_some_and(|(t, _)| t == tab);
        self.intent(os, |d, _| d.close(tab, Origin::User).map(|_| ()))?;
        if had {
            let to = self.current_tab(os);
            self.keys_to(os, to);
        }
        Ok(())
    }

    /// The user's intent F changes the split of window OS: a document's text that had the keys has them after it too.
    pub(crate) fn intent_keeping_text<R>(
        &mut self,
        os: u64,
        f: impl FnOnce(&mut Draft, WinId) -> Result<R, Refusal>,
    ) -> Result<R, Refusal> {
        let held = self.focused_tab(os).filter(|(_, text)| *text);
        let done = self.intent(os, f)?;
        // always: the old blocks are still there, so what has the focus now says nothing of the new ones
        if let Some((tab, _)) = held {
            // a drop can cover the text: the keys go to what its group shows now
            let to = self.covering(os, tab).unwrap_or(tab);
            self.keys_to(os, Some(to));
        }
        Ok(done)
    }

    /// The current tab of the group of window OS that holds tab TAB.
    fn covering(&mut self, os: u64, tab: TabId) -> Option<TabId> {
        let w = self.wins.get(&os).copied()?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        let group = draft
            .groups(w)
            .into_iter()
            .find(|g| draft.tabs_of(*g).contains(&tab))?;
        draft.group(group)?.active
    }

    /// The chrome's view models and each window's view hold what the stores hold now. It runs in the step that changes a
    /// source (`open_path`, `poll_hub`, an intent): the view models are write-through copies, never a source.
    pub(crate) fn sync_chrome(&mut self) {
        // a tab's place is registered before a window's view names it
        self.sync_panes();
        self.mark_file_tabs();
        let (unsaved, gone) = (self.unsaved_paths(), self.gone_paths());
        let no_folder = self.folder_gone();
        self.explorer_says(no_folder, &unsaved, &gone);
        // `history.pause` stops the history of files with the Clipboard
        if let Some(history) = &self.history {
            history.pause(self.pieces.paused());
        }
        self.say_trouble();
        self.say_held();
        self.say_changed();
        self.sync_compares();
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        // the start page: shown while the window has no project and no document of its own (a tab in a group), so it
        // never covers a document
        let empty = |w: WinId| {
            !draft
                .groups(w)
                .iter()
                .any(|g| !draft.tabs_of(*g).is_empty())
        };
        let start = match self.wins.is_empty() {
            true => self.root_here().is_none(),
            false => (self.wins.iter()).any(|(os, w)| self.root_at(*os).is_none() && empty(*w)),
        };
        // an app with no link has no hub to say anything of
        let away = self
            .link
            .as_ref()
            .map(|_| self.hub_state.words(&self.engine).away)
            .unwrap_or_default();
        let gpu = crate::embedder::Gpu::of(self.embedder.as_ref());
        self.welcome.sync(&mut self.engine, !start, &away, &gpu);
        let (open, palette) = (
            self.chord_of("file.open-folder"),
            self.chord_of("palette.open"),
        );
        self.welcome.set_keys(&mut self.engine, &open, &palette);
        self.sync_projects(&open);
        // each group's breadcrumb and strip, in every window, before a window's view names them
        let all = snap
            .parts()
            .groups
            .keys()
            .map(|g| {
                let parts = snap.parts();
                (g.0, (self.crumbs(parts, *g), self.strip_in(parts, *g)))
            })
            .collect();
        let around = self.chrome.sync_groups(&mut self.engine, all);
        let wins: Vec<(u64, WinId)> = self.wins.iter().map(|(os, w)| (*os, *w)).collect();
        let mut drawers = Vec::with_capacity(wins.len());
        let mut left_drawers = Vec::with_capacity(wins.len());
        for (os, w) in wins {
            let parts = self.chrome_parts(os, w, snap.parts(), &draft);
            self.chrome.sync(&mut self.engine, os, parts);
            let own = self.chrome.window(&mut self.engine, os);
            let objs = ChromeObjs {
                start: self.welcome.start(),
                title: own.title.obj(),
                status: own.status.obj(),
                left: self.chrome.left().obj(),
                right: self.chrome.right().obj(),
            };
            if let Some(mut spec) = spec_of(&draft, w) {
                spec.left_gen = self.views.left_gen();
                let nothing_open = self.root_at(os).is_none();
                spec.welcome = nothing_open && empty(w);
                spec.bare = nothing_open;
                if spec.welcome {
                    spec.recent = self.welcome.roots().to_vec();
                    (spec.opening_root, spec.opening) = self.start_opening(os);
                }
                // a view that is not made yet (no project, no Explorer) leaves the dock with its header only
                if !self.docs.documents().has(&spec.left_view) {
                    spec.left_view.clear();
                }
                spec.right_view = if spec.right_folded {
                    crate::agents::list::strip(os)
                } else {
                    crate::agents::list::panel(os)
                };
                let full = draft
                    .window(w)
                    .is_some_and(|x| x.center.full_size.is_some());
                let mark = self.tile_mark(os, full, draft.groups(w).len());
                if !mark.is_empty() {
                    spec.tree.mark_focused(&mark, full);
                }
                // where a dragged tab would go
                if let Some((group, side)) = self.drop_mark() {
                    let (part, words) = crate::tiles::drag::mark_words(side);
                    spec.tree.mark_group(group.0, words, part);
                }
                if let Some(x) = draft.window(w).filter(|_| draft.groups(w).len() > 1) {
                    spec.tree.mark_active(x.center.active_group.0);
                }
                let over = spec.right && spec.right_folded && spec.right_over;
                drawers.push((os, over && !spec.welcome));
                let view = (spec.left_over && !spec.welcome && !spec.left_view.is_empty())
                    .then(|| (spec.left_view.clone(), spec.left_width as f32));
                left_drawers.push((os, view));
                self.views
                    .sync(&mut self.engine, &self.workbench, os, spec, objs, &around);
            }
        }
        for (os, open) in drawers {
            self.sync_drawer(os, open);
        }
        for (os, view) in left_drawers {
            self.sync_left_drawer(os, view);
        }
        self.mark_open_row();
    }

    /// The folded right side of window OS lies open over its centre, or not: the drawer is there or gone.
    fn sync_drawer(&mut self, os: u64, open: bool) {
        if !open {
            return self.docs.close_drawer(&mut self.engine, os);
        }
        let size = self.windows.get(&os).map_or((0, 0), |w| w.size);
        let size = (size.0 as f32, size.1 as f32);
        let doc = crate::agents::list::drawer(os);
        if let Err(e) = self.docs.open_drawer(&mut self.engine, os, &doc, size) {
            tracing::warn!("window {os}'s drawer did not open: {e}");
        }
    }

    /// The folded left side of window OS lies over the text with VIEW (its document and the panel's width), or not.
    fn sync_left_drawer(&mut self, os: u64, view: Option<(String, f32)>) {
        let Some((view, wide)) = view else {
            return self.docs.close_left_drawer(&mut self.engine, os);
        };
        let size = self.windows.get(&os).map_or((0, 0), |w| w.size);
        let size = (size.0 as f32, size.1 as f32);
        // one document per view: the card of the dock with the view in it
        let doc = format!("left-drawer:{view}");
        let docs = self.docs.documents();
        if !docs.has(&doc) {
            docs.register(&doc, move |ui, _| {
                let mut built = Ok(());
                ui.card(mynd::Level::Modal, |ui| built = ui.embed(&view))
                    .width(mynd::Size::Fill(1.0))
                    .height(mynd::Size::Fill(1.0))
                    .fill(mot::Token::Panel);
                built
            });
        }
        let at = (size, wide);
        if let Err(e) = self.docs.open_left_drawer(&mut self.engine, os, &doc, at) {
            tracing::warn!("window {os}'s left drawer did not open: {e}");
        }
    }

    /// The left drawer of window OS closes; whether one was open.
    pub(crate) fn close_left_drawer(&mut self, os: u64) -> bool {
        if self.docs.left_drawer_root(os).is_none() {
            return false;
        }
        let closed = self.intent(os, |d, w| d.dismiss(w, None, Origin::User).map(|_| ()));
        if let Err(r) = closed {
            tracing::debug!("the left drawer did not close: {r}");
        }
        true
    }

    /// What window OS's start page says is on its way: the folder of the recent row that asked, else the name of the
    /// folder, at "Open folder…".
    fn start_opening(&self, os: u64) -> (Option<PathBuf>, String) {
        match self.opens.on_its_way(os) {
            None | Some(Wanted::Recent(_)) => (None, String::new()),
            Some(Wanted::Path(p)) if self.welcome.roots().contains(p) => {
                (Some(p.clone()), String::new())
            }
            Some(Wanted::Path(_)) => (None, self.opening_name(os).unwrap_or_default()),
        }
    }

    /// The name of what window OS waits for: the last part of its path, or of the recent project's.
    fn opening_name(&self, os: u64) -> Option<String> {
        let path = match self.opens.on_its_way(os)? {
            Wanted::Path(p) => p,
            // the page had no such place: nothing to name
            Wanted::Recent(_) => return None,
        };
        let name = path.file_name().unwrap_or(path.as_os_str());
        Some(name.to_string_lossy().into_owned())
    }

    /// The words of the file that tab TAB of window OS shows, and whether they only hold their room: a file that is
    /// read keeps the room of the words that the window showed before.
    fn status_of(&mut self, os: u64, tab: Option<TabId>) -> (FileStatus, bool) {
        let unread = tab.and_then(|t| self.first_read(t)).map(Path::to_path_buf);
        if let Some(path) = unread {
            let held = self.status_words.get(&os).cloned();
            let unread = || FileStatus::unread(self.languages(), &path);
            return (held.unwrap_or_else(unread), true);
        }
        let file = tab.map(|t| self.file_status(t)).unwrap_or_default();
        if file.cursor.is_empty() {
            self.status_words.remove(&os);
        } else {
            self.status_words.insert(os, file.clone());
        }
        (file, false)
    }

    /// What window OS's chrome holds: the project, the hub link, the index, the attention count, and what that window (WIN
    /// in the workbench) shows.
    fn chrome_parts(&mut self, os: u64, win: WinId, parts: &Parts, draft: &Draft) -> ChromeParts {
        let project = self.root_name(os);
        let (errors, warnings) = self.problem_counts(os);
        let attention = draft.attention().count;
        let words = self.hub_state.words(&self.engine);
        let (hub, tone) = (words.segment, words.tone);
        let index = self
            .index_at(os)
            .get(&self.engine)
            .map(|v| format!("index {}", v.state.name()))
            .unwrap_or_default();
        let shown = crate::nav::shown_tab(parts, win);
        let path = match shown.and_then(|t| parts.tabs.get(&t)).map(|t| &t.r) {
            Some(Ref::File { path, .. }) => Some(path_text::decode(path)),
            _ => None,
        };
        self.palette
            .window_shows(os, path.map(PathBuf::from), self.fixed.recent_files);
        let (file, hold) = self.status_of(os, shown);
        let (changed, changed_opens) = self.disk_words(shown);
        let empty = self.shows_start(os);
        // a window on its start page says it there
        let opening = match self.opening_name(os) {
            Some(name) if !self.shows_start(os) => name,
            _ => String::new(),
        };
        let on = match empty {
            true => Default::default(),
            false => self
                .state_at(os)
                .map_or_else(Default::default, |s| s.branch.clone()),
        };
        ChromeParts {
            title: TitleRow {
                project,
                // which of the project's windows it is, when there are more: what a notice calls it
                window: if self.windows.len() > 1 {
                    os.to_string()
                } else {
                    String::new()
                },
                needs_you: attention,
                paused: self.debug_paused(os),
                agents: self.agents_running(),
                listing: self.projects.at == Some(os),
                searching: self.palette.at == Some(os),
                maximised: self.windows.get(&os).is_some_and(Win::maximised),
            },
            status: StatusBar {
                branch: on.branch.unwrap_or_default(),
                commit: on.commit.unwrap_or_default(),
                ahead: on.ahead.into(),
                behind: on.behind.into(),
                cards: self.cards_waiting(),
                debug: self.debug_words(os),
                changes: if empty { 0 } else { self.scm_changes(os) },
                hub: hub.to_owned(),
                hub_tone: tone.to_owned(),
                // a hub that is away says nothing about its index: what is held may be out of date
                index: if empty || !words.away.is_empty() {
                    String::new()
                } else {
                    index
                },
                needs_you: attention,
                cursors: file.cursors,
                outside: file.outside,
                cursor: file.cursor,
                languages: self.languages_words(),
                ai: if empty { String::new() } else { self.ai_word() },
                errors,
                warnings,
                indent: file.indent,
                encoding: file.encoding,
                eol: file.eol,
                language: file.language,
                opening,
                changed,
                changed_opens,
                // the marks of the tabs were set in this step
                unsaved: crate::nav::shown_tab(parts, win)
                    .filter(|t| parts.tabs.get(t).is_some_and(|t| t.dirty))
                    .map_or_else(String::new, |t| self.unsaved_said(t)),
                not_kept: self.unsaved.not_kept(),
                pasting: crate::nav::shown_tab(parts, win)
                    .and_then(|t| self.doc_of_tab(t))
                    .filter(|doc| self.paste_waits(*doc))
                    .map_or_else(String::new, |_| "Waiting for the clipboard".to_owned()),
                paused: if self.pieces.paused() {
                    "Nothing is kept".to_owned()
                } else {
                    String::new()
                },
                said: self.said.get(&os).cloned().unwrap_or_default(),
                hold,
                empty,
                panel: self.views.left_view(os).is_some(),
                right_panel: draft.side_overlay(win) == Some(Region::Right)
                    || (draft.window(win).is_some_and(|w| w.right.visible)
                        && draft
                            .fold(win)
                            .is_some_and(|f| f.right != smidja::SideFold::Folded)),
                ..StatusBar::default()
            },
            left: DockHeader {
                title: LEFT_TITLE.into(),
                side: "left".into(),
            },
            right: DockHeader {
                title: RIGHT_TITLE.into(),
                side: "right".into(),
            },
        }
    }

    /// The breadcrumb of the file that shows in group GROUP. The History of a file has one of its own.
    fn crumbs(&self, parts: &Parts, group: GroupId) -> Crumbs {
        let tab = parts.groups.get(&group).and_then(|g| g.active);
        let tab = tab.filter(|t| !self.past.shows_in(t.0));
        let Some(Ref::File { path, .. }) = tab.and_then(|t| parts.tabs.get(&t)).map(|t| &t.r)
        else {
            return Crumbs::default();
        };
        let (path, name) = self.crumbs_of(Path::new(&path_text::decode(path)));
        // a file that is not open yet shows no text
        let read = tab.filter(|t| !self.restore.is_held(t.0));
        let view = read.and_then(|t| self.view_of_tab(t));
        Crumbs {
            path,
            name,
            symbol: String::new(),
            fixed: view.is_some_and(|v| self.docs.docs().editable(v).is_err()),
        }
    }

    /// The folders of the file PATH under the project, and its name, as a breadcrumb has them.
    pub(crate) fn crumbs_of(&self, path: &Path) -> (String, String) {
        let held = self.open_projects.holding(path).map(|p| p.root());
        let root = held.or_else(|| self.root_here());
        let rel = root.and_then(|root| path.strip_prefix(root).ok());
        let rel = rel.unwrap_or(path).to_string_lossy();
        let mut parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        let name = parts.pop().unwrap_or_default().to_owned();
        (parts.join(" \u{203a} "), name)
    }

    /// A left-button release at AT in OS window OS: the button under it runs its command.
    pub fn click(&mut self, os: u64, at: kvardi::WindowPos) -> Changed {
        let at = self.lp_at(os, at);
        // the palette lies over the window: a click outside it closes it and runs nothing below
        if self.palette_mode(os).is_some() && self.docs.docs().hit(os, at).is_none() {
            return self.palette_close(os);
        }
        if self.beside_projects(os, at) {
            return self.close_projects(os);
        }
        if self.click_ends_small(os, at) {
            return self.all_dirty();
        }
        // the left drawer goes with a click beside it
        if self.docs.left_drawer_root(os).is_some() && self.docs.docs().hit(os, at).is_none() {
            self.close_left_drawer(os);
            return self.all_dirty();
        }
        // what lies over the Agents panel goes in the same way
        if let Some(did) = self.agents_click_outside(os, at) {
            return did;
        }
        // a command waits for a file (the palette's choice): a click on a lit row gives it, the next `App::run_palette`
        // runs it; any other click ends the pick. The window's own buttons work as always.
        if self.docs.docs().picking().is_some() {
            if let Some((cmd, arg)) = self.docs.docs().press_at(os, at)
                && cmd.0.starts_with("window.")
            {
                return self.press(os, &cmd.0, arg);
            }
            for ev in [
                mynd::PointerEv::Down {
                    window: os,
                    at,
                    button: mynd::Button::Primary,
                },
                mynd::PointerEv::Up {
                    window: os,
                    at,
                    button: mynd::Button::Primary,
                },
            ] {
                self.docs.documents().pointer(&mut self.engine, ev);
            }
            // nothing lit was under the click
            if self.docs.docs().picking().is_some() {
                self.end_pick();
            }
            return self.all_dirty();
        }
        // the click sets the focus and the selection, then gives its command. The name and the field of the title row leave
        // the keys where they are: what they open takes them, and gives them back
        let opens = self.docs.docs().press_at(os, at).is_some_and(|(cmd, _)| {
            matches!(cmd.0.as_str(), "project.list" | "palette.quick-open")
        });
        let moved = !opens && self.docs.documents().click_focus(&mut self.engine, os, at);
        if moved {
            self.sync_chrome();
        }
        if self.palette.at == Some(os) {
            self.card_keeps_keys(os);
        }
        let Some((cmd, arg)) = self.docs.docs().press_at(os, at) else {
            return if moved {
                self.all_dirty()
            } else {
                Changed::Nothing
            };
        };
        match self.press(os, &format!("{cmd}"), arg) {
            Changed::Nothing if moved => self.all_dirty(),
            got => got,
        }
    }

    /// The view PLACE of the left panel of window OS shows and its list takes the keys. While it has them already they
    /// go back to the text and the panel stays ([`smidja::Draft::navigate`]). A window too narrow for the panel says
    /// so: a folded side is not drawn yet.
    pub(crate) fn go_to_view(
        &mut self,
        os: u64,
        place: &str,
        back: bool,
    ) -> villa::Result<Changed> {
        let mut list = None;
        self.intent(os, |d, w| {
            let current = d.window(w).and_then(|x| x.left.place.clone());
            // a pick in the list gives the current view the keys; only its key sends them back
            if !back && current.as_deref() == Some(place) {
                if d.side_overlay(w) != Some(Region::Left) {
                    d.side(w, Region::Left, smidja::Vis::Show, Origin::User)?;
                    d.focus(w, FocusTarget::Region(Region::Left), Origin::User)?;
                }
            } else {
                d.navigate(w, place, Origin::User)?;
            }
            let has_keys = d.side_overlay(w) == Some(Region::Left)
                || d.focus_of(w)
                    .is_some_and(|f| *f.base() == smidja::Focus::Left);
            if has_keys {
                list = d.kinds().place(place).and_then(|p| p.view.clone());
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        if let Some(view) = list {
            self.docs.documents().want_list(os, &view);
        } else {
            // the keys go back: the list lets them go and the text of the tab has them
            let tab = self.current_tab(os);
            self.keys_to(os, tab);
        }
        // the configurations follow the language of the open file
        if place == crate::debug::DOC
            && let Some(root) = self.root_at(os).map(std::path::Path::to_path_buf)
        {
            self.debug_read(&root);
        }
        Ok(self.all_dirty())
    }

    /// `panel.toggle`: the left panel of window OS shows with the view it had, or hides.
    pub(crate) fn toggle_panel(&mut self, os: u64) -> villa::Result<Changed> {
        if self.root_at(os).is_none() {
            return Err(villa::Error::invalid("No project is open."));
        }
        self.intent(os, |d, w| {
            if d.side_overlay(w) == Some(Region::Left) {
                return d.dismiss(w, None, Origin::User).map(|_| ());
            }
            let folded = |d: &Draft| {
                d.fold(w)
                    .is_some_and(|f| f.left == smidja::SideFold::Folded)
            };
            // a narrow window shows the panel over the text: a folded side that is not shown is opened, never hidden
            if !folded(d) {
                d.side(w, Region::Left, smidja::Vis::Toggle, Origin::User)?;
            }
            let place = d.window(w).and_then(|x| x.left.place.clone());
            if let Some(place) = place.filter(|_| folded(d)) {
                d.navigate(w, &place, Origin::User)?;
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        Ok(self.all_dirty())
    }

    /// The command ID of a click on object ARG in OS window OS.
    pub fn press(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        let said = self.hush(os);
        self.projects_for(os, id);
        let got = self.press_command(os, id, arg);
        match self.do_intents(os) {
            Changed::Nothing if said && !got.redraws() => self.all_dirty(),
            Changed::Nothing => got,
            done => done,
        }
    }

    fn press_command(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        match id {
            "notices.dismiss" | "notices.act" => {
                let row = arg.and_then(|a| a.downcast::<NoticeRow>());
                let Some(notice) = row.and_then(|o| self.rows.id_of(&mut self.engine, o)) else {
                    return Changed::Nothing;
                };
                let action = self
                    .rows
                    .toast_rows(&mut self.engine)
                    .into_iter()
                    .find(|r| id == "notices.act" && r.id == notice)
                    .map(|r| r.action)
                    .unwrap_or_default();
                // the notice stays: the user may still want to read it
                if action == "notices.copy-path" {
                    let done = self.copy_notice_path(os, Some(notice));
                    return done.unwrap_or_else(|e| self.command_failed(&action, &e));
                }
                let lost = self.lost_of(tidindi::NoticeId(notice));
                if action == "agent.copy-draft"
                    && let Some(session) = &lost
                {
                    return self.copy_lost(os, session);
                }
                if action == "agent.copy-setup" {
                    return self.agents_press(os, &action, None);
                }
                if let Err(e) = self.notices.dismiss(tidindi::NoticeId(notice)) {
                    tracing::debug!("a notice was not dismissed: {e}");
                    return Changed::Nothing;
                }
                self.undo_notice_gone(tidindi::NoticeId(notice));
                if let Some(session) = lost {
                    self.drop_lost(&session);
                }
                let done = match action.as_str() {
                    "file.open-unsaved" => self.open_unsaved(os),
                    "file.open-changed" => self.open_changed(os),
                    "file.show-kept" => self.show_kept(os),
                    "places.forget-now" => Ok(self.forget_places(&action)),
                    "agent.next-needs-you" => self.agents_command(os, &action, None),
                    a if a.starts_with(crate::review::SHOW) => Ok(self.show_undo(os, a)),
                    a if a.starts_with("rules.") => Ok(self.rules_notice(os, a)),
                    a if a.starts_with(crate::agents::SHOW_AGENT) => {
                        let session = &a[crate::agents::SHOW_AGENT.len()..];
                        self.show_agent(os, session).map(|()| self.all_dirty())
                    }
                    "window.close" => Ok(self.shell_act(os, WindowAct::Close)),
                    a => match a.strip_prefix(OPEN_PROJECT) {
                        Some(root) => {
                            let root = PathBuf::from(path_text::decode(root));
                            Ok(self.ask_open(os, "project.open", Wanted::Path(root)))
                        }
                        None => Ok(self.all_dirty()),
                    },
                };
                done.unwrap_or_else(|e| self.command_failed(&action, &e))
            }
            "tab.activate" | "tab.close" => {
                let Some(t) = arg
                    .and_then(|a| a.downcast::<Tab>())
                    .and_then(|o| self.workbench.snapshot(&mut self.engine).tab_id(o))
                else {
                    return Changed::Nothing;
                };
                let done = if id == "tab.close" {
                    self.close_tab(os, TabId(t))
                } else {
                    self.intent(os, |d, w| {
                        d.focus(w, FocusTarget::Tab(TabId(t)), Origin::User)
                            .map(|_| ())
                    })
                };
                match done {
                    Ok(()) => self.all_dirty(),
                    Err(r) => {
                        tracing::debug!("`{id}` was refused: {r}");
                        Changed::Nothing
                    }
                }
            }
            // the button of an empty tile: that tile, whichever has the keys
            "tile.close" if arg.is_some() => {
                let Some(g) = arg
                    .and_then(|a| a.downcast::<Group>())
                    .and_then(|o| self.workbench.snapshot(&mut self.engine).group_id(o))
                else {
                    return Changed::Nothing;
                };
                let done = self.intent(os, |d, _| {
                    d.close_group(smidja::GroupId(g), Origin::User).map(drop)
                });
                match done {
                    Ok(()) => {
                        self.keys_follow_tile(os);
                        self.all_dirty()
                    }
                    Err(r) => {
                        tracing::debug!("`{id}` was refused: {r}");
                        Changed::Nothing
                    }
                }
            }
            "window.close" => self.shell_act(os, WindowAct::Close),
            "window.minimise" => self.shell_act(os, WindowAct::Minimise),
            "window.maximise" => {
                let on = !self.windows.get(&os).is_some_and(Win::maximised);
                self.shell_act(os, WindowAct::Maximise(on))
            }
            // the index's buttons: the same commands as the palette's
            "index.pause" | "index.resume" | "index.stop" | "index.delete" => {
                match self.index_command(os, id) {
                    Ok(_) => Changed::Nothing,
                    Err(e) => self.command_failed(id, &e),
                }
            }
            "open.cancel" => self.cancel_open(os),
            "tab.open-held" | "places.open-all" | "file.find-moved" => self.page_press(os, id, arg),
            // the two words of a file that is still read
            "file.read-again" | "file.stop-wait" => {
                let Some(tab) = arg.and_then(|a| self.tab_of_place(a)) else {
                    return Changed::Nothing;
                };
                if id == "file.read-again" {
                    self.read_again(tab);
                } else if let Err(r) = self.close_tab(os, tab) {
                    tracing::debug!("`{id}` was refused: {r}");
                }
                self.all_dirty()
            }
            // the buttons of the strip over a text, and the word of the status bar
            "file.compare" | "file.keep-mine" | "file.keep-disk" | "file.close-changed"
            | "file.look-again" | "file.save" | "file.go-back" => {
                let tab = arg.and_then(|a| self.tab_of_strip(a));
                let done = self.strip_command(os, id, tab);
                done.unwrap_or_else(|e| self.command_failed(id, &e))
            }
            // the buttons of the question about a language pack
            "pack.install" | "pack.later" | "pack.refuse" => {
                let tab = arg.and_then(|a| self.tab_of_strip(a));
                let done = self.pack_command(os, id, tab);
                done.unwrap_or_else(|e| self.command_failed(id, &e))
            }
            "file.open-changed" => {
                let done = self.open_changed(os);
                done.unwrap_or_else(|e| self.command_failed(id, &e))
            }
            // the start page's rows and button
            "welcome.open-recent" | "welcome.forget" => self.welcome_press(os, id, arg),
            // the card: a row's choice (the app runs it after the step: [`App::run_palette`]), a group, and what opens it
            "palette.run" | "palette.group" => self.palette_press(id, arg),
            "palette.file-menu" => self.palette_file_menu(os),
            "menu.open" => {
                self.queue_menu(os, crate::menus::Ask::Keys);
                self.all_dirty()
            }
            "panel.views" => {
                self.queue_menu(os, crate::menus::Ask::Views);
                self.all_dirty()
            }
            "panel.toggle" => {
                let done = self.toggle_panel(os);
                done.unwrap_or_else(|e| self.command_failed(id, &e))
            }
            "menu.choose" => {
                self.menu_choose(os, arg);
                self.all_dirty()
            }
            "palette.open" => self.palette_open(os, crate::palette::Mode::Commands),
            "palette.quick-open" => self.palette_open(os, crate::palette::Mode::Files),
            "project.list" => self.project_list(os),
            i if i.starts_with("window.folder-") => {
                self.folder_press(i);
                self.all_dirty()
            }
            // with no project the Explorer is not made: the start page's own action takes it
            "file.open-folder" if self.project_at(os).is_none() => self.welcome_press(os, id, arg),
            "file.new" if self.project_at(os).is_none() => self.choose(os, Purpose::NewFile, None),
            i if crate::clipboard::act::is_act(i) => self.clip_press(os, i, arg),
            i if i.starts_with("forget.") => self.forget_press(os, i, arg),
            i if i.starts_with("rules.") => self.rules_press(os, i, arg),
            i if i.starts_with("settings.") => self.settings_press(os, i, arg),
            i if i.starts_with("work.") && i != "work.focus" => self.work_press(os, i, arg),
            i if i.starts_with("cards.") => self.cards_press(os, i, arg),
            "view.page-beside" => match self.page_beside(os) {
                Ok(()) => self.all_dirty(),
                Err(e) => self.command_failed_in(os, id, &e),
            },
            "view.as-page" => {
                // the button of a strip names its tab
                let of = arg
                    .and_then(|a| a.downcast::<Tab>())
                    .and_then(|o| self.workbench.snapshot(&mut self.engine).tab_id(o));
                if let Some(t) = of {
                    self.work_in_tab(os, TabId(t));
                }
                match self.as_page(os) {
                    Ok(()) => self.all_dirty(),
                    Err(e) => self.command_failed_in(os, id, &e),
                }
            }
            "view.copy-code" => self.copy_code(os, arg),
            "view.edit-here" => match self.edit_here(os) {
                Ok(()) => self.all_dirty(),
                Err(e) => self.command_failed_in(os, id, &e),
            },
            i if i.starts_with("history.") => self.past_press(os, i),
            i if i.starts_with("agent.") => self.agents_press(os, i, arg),
            i if crate::review::is_act(i) => self.review_press(os, i, arg),
            i if i.starts_with("scm.") => self.scm_press(os, i, arg),
            i if i.starts_with("debug.") => self.debug_press(os, i, arg),
            i if i.starts_with("extensions.") => self.extensions_press(os, i, arg),
            // the Explorer's rows, head and cards
            _ => self.explorer_press(os, id, arg),
        }
    }

    /// `notices.copy-path` in window OS: the path that the notice ID names goes on the clipboard; with none, that of the
    /// newest notice that names one.
    pub(crate) fn copy_notice_path(&mut self, os: u64, id: Option<u64>) -> villa::Result<Changed> {
        let rows = self.rows.rows(&mut self.engine).into_iter();
        let path = rows
            .filter(|r| id.is_none_or(|id| r.id == id))
            .map(|r| r.path)
            .find(|path| !path.is_empty())
            .ok_or_else(|| villa::Error::invalid("No notice names a path."))?;
        Ok(self.copied_path(os, PathBuf::from(path)))
    }

    /// What the file commands asked in this step is done now: a dialog is asked for, a file opens in its tab. What the
    /// editor cannot do yet is a notice.
    pub(crate) fn do_intents(&mut self, os: u64) -> Changed {
        // a start page's row that a click or a key ran was asked in this window
        self.welcome.claim(os);
        let mut out = Changed::Nothing;
        for intent in self.take_file_intents() {
            let (id, done) = match intent {
                Intent::OpenFolder => (
                    "file.open-folder",
                    Ok(self.choose(os, Purpose::OpenFolder, None)),
                ),
                Intent::New(dir) => (
                    "file.new",
                    Ok(self.choose(os, Purpose::NewFile, Some(&dir))),
                ),
                Intent::Preview(p) => ("file.preview", self.open_tab(os, &p, How::Preview)),
                Intent::Open(p) => {
                    // a file opened from the drawer is read: the drawer goes
                    self.close_left_drawer(os);
                    ("file.open", self.open_for_user(os, &p, How::Pin))
                }
                Intent::Reveal(_) => ("file.reveal", Err(not_yet())),
                Intent::Rename(_) => ("file.rename", Err(not_yet())),
                Intent::CopyPath(p) => ("file.copy-path", Ok(self.copied_path(os, p))),
                Intent::Move { .. } => ("file.move", Err(not_yet())),
            };
            let got = done.unwrap_or_else(|e| self.command_failed(id, &e));
            if got != Changed::Nothing {
                out = got;
            }
        }
        out
    }

    /// The file PATH shows in a tab of window OS (HOW: the preview tab, or one of its own).
    pub(crate) fn open_tab(&mut self, os: u64, path: &Path, how: How) -> villa::Result<Changed> {
        // a tab's path keeps every byte of the name; a title made from such a path would show the escapes
        let title = path
            .to_str()
            .is_none()
            .then(|| path.file_name().unwrap_or(path.as_os_str()))
            .map(|n| n.to_string_lossy().into_owned());
        let path = path_text::encode(path);
        self.intent(os, |d, w| {
            let (_, tab) = d.open(
                w,
                Ref::File { path, at: None },
                how,
                OpenOpts::default(),
                Origin::User,
            )?;
            if let Some((tab, title)) = tab.zip(title) {
                let fields = TabFields {
                    title: Some(title),
                    ..TabFields::default()
                };
                d.update_tab(tab, fields)?;
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        Ok(self.all_dirty())
    }

    pub(crate) fn shell_act(&mut self, os: u64, act: WindowAct) -> Changed {
        self.shell_acts.push((os, act));
        Changed::Shell
    }

    /// Run the chrome command ID (`chrome.reset`) with ARGS, as the user.
    pub fn chrome_command(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        args: Value,
    ) -> villa::Result<Changed> {
        let v = self.registry.run(id, args, &mut bod::Cx::user())?;
        match v["chrome"].as_str() {
            Some("reset") => {
                let part = v["part"].as_str().unwrap_or_default().to_owned();
                let stamp = stund::wall()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
                    .to_string();
                self.docs.reset(b, &mut self.engine, &part, &stamp)?;
                Ok(self.all_dirty())
            }
            _ => Err(villa::Error::invalid("A chrome action names no kind.")),
        }
    }

    /// The text window ID's `window` document shows now, in reading order (what a screen reader reads).
    pub fn window_text(&mut self, id: u64) -> String {
        match self.docs.window_root(id) {
            Some(root) => {
                let docs = self.docs.documents();
                docs.root(root)
                    .map(|b| docs.text(&mut self.engine, b))
                    .unwrap_or_default()
            }
            None => String::new(),
        }
    }

    /// The rows of code that window ID's views drew in the last frame, without the message fields (a test reads them).
    pub fn window_rows(&mut self, id: u64) -> Vec<String> {
        let Some(root) = self.docs.window_root(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root)
            .map_or_else(Vec::new, |b| docs.rows_under(b))
    }

    /// The text that an input method composes in the view that window ID shows (a test reads it).
    pub fn composed_text(&mut self, id: u64) -> Option<String> {
        let (_, view) = self.shown_view(id)?;
        self.docs.documents().composing(view).map(str::to_owned)
    }

    /// The boxes of the notices over window ID (a test reads them).
    pub fn notice_boxes(&mut self, id: u64) -> Vec<mynd::BoxFact> {
        let Some(root) = self.docs.notices_root(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root).map_or_else(Vec::new, |b| docs.boxes(b))
    }

    /// The status bar counts ERRORS and WARNINGS: a made state of a picture or of a test.
    #[doc(hidden)]
    pub fn made_counts(&mut self, errors: u64, warnings: u64) {
        self.made_counts = Some((errors, warnings));
        self.sync_chrome();
        self.all_dirty();
    }

    /// The project is on branch NAME, AHEAD and BEHIND commits from the one it follows: a made state of a picture or of a
    /// test.
    #[doc(hidden)]
    pub fn made_branch(&mut self, name: &str, ahead: u32, behind: u32) {
        let head = runstav::methods::explorer::Head {
            branch: Some(name.to_owned()),
            commit: None,
            ahead,
            behind,
        };
        let root = self.root_here().map(Path::to_path_buf).unwrap_or_default();
        self.branch_came(&root, head);
        self.sync_chrome();
        self.all_dirty();
    }

    /// What a screen reader says of the first block of window ID with the tag TAG: its role and its name (a test reads
    /// them).
    pub fn role_and_name_of(&mut self, id: u64, tag: &str) -> Option<(mynd::Role, String)> {
        let docs = self.docs.documents();
        let block = docs.tagged(id, tag).first().copied()?;
        docs.role_and_name(&mut self.engine, block)
    }

    /// Where the first block of window ID with the tag TAG was placed in the last frame (a test reads it).
    pub fn place_of(&self, id: u64, tag: &str) -> Option<mynd::LpRect> {
        let docs = self.docs.docs();
        let block = docs.tagged(id, tag).first().copied()?;
        docs.placed(block).map(|p| p.rect)
    }

    /// The titles of the tabs that are crossed out, as their file was deleted (a test reads them).
    pub fn crossed_out_tabs(&mut self) -> Vec<String> {
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        parts
            .tabs
            .values()
            .filter(|t| t.marks.iter().any(|m| m == crate::pane::GONE))
            .map(|t| t.title.clone())
            .collect()
    }

    /// The boxes of the palette over window ID (a test reads them).
    pub fn palette_boxes(&mut self, id: u64) -> Vec<mynd::BoxFact> {
        let Some(root) = self.docs.palette_root(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root).map_or_else(Vec::new, |b| docs.boxes(b))
    }

    /// The boxes of the small list of the clipboard over window ID; none when it is not open (a test reads them).
    pub fn small_boxes(&mut self, id: u64) -> Vec<mynd::BoxFact> {
        let Some((root, _)) = self.docs.small(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root).map_or_else(Vec::new, |b| docs.boxes(b))
    }

    /// The text of the small list of the clipboard over window ID, in reading order.
    pub fn small_text(&mut self, id: u64) -> String {
        let root = self.docs.small(id);
        let docs = self.docs.documents();
        root.and_then(|(root, _)| docs.root(root))
            .map(|b| docs.text(&mut self.engine, b))
            .unwrap_or_default()
    }

    /// The placed blocks of window ID's `window` document, in document order (the last frame's).
    pub fn window_boxes(&mut self, id: u64) -> Vec<mynd::BoxFact> {
        let Some(root) = self.docs.window_root(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root).map_or_else(Vec::new, |b| docs.boxes(b))
    }

    /// The cards on window ID in reading order, each with the rectangle it was placed at in the last frame (logical px of
    /// the document).
    pub fn cards(&self, id: u64) -> Vec<mynd::LpRect> {
        let docs = self.docs.docs();
        let Some(root) = self.docs.window_root(id).and_then(|r| docs.root(r)) else {
            return Vec::new();
        };
        docs.find(root, "card")
            .into_iter()
            .filter_map(|b| docs.placed(b).map(|p| p.rect))
            .collect()
    }

    /// The workbench's group ids of window ID's centre, in reading order.
    pub fn group_ids(&self, id: u64) -> Vec<GroupId> {
        self.views.groups(id).into_iter().map(GroupId).collect()
    }
}
