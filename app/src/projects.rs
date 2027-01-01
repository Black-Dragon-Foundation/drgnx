//! The list of projects under the project's name in the title row (docs/guide/projects.md, "The list of projects"): the open
//! project, the recent ones, and "Open folder…". It is a layer over one window, as the palette is, and one window has one
//! layer at most.
//!
//! The rows are the start page's own objects ([`crate::start::Recent`]), so there is one list, with one writer and one check
//! of the folders. A row runs the start page's command too. [`Models`] adds what the page does not have: the project that is
//! open, and the window that shows the list. [`App::project_list`] and [`App::close_projects`] open and close it.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Icon, Level, Pad, Role, Size, Style, Ui};
use serde_json::json;
use tafl::{Engine, Formula, InstanceKey, Obj, Origin, Stage, State};

use crate::chrome::LayerKind;
use crate::frame::{App, Changed};
use crate::start::{Recent, Welcome};

/// The document, the tag of its card, and the group of its field and its rows.
pub(crate) const NAME: &str = "projects";
/// With more recent projects than this the list has a filter.
const FILTER_FROM: usize = 8;
/// The height of the open project's row and of the words over the recent ones (the look's `.cur` and `.lab`).
const OPEN_ROW: f32 = 44.0;
const LABEL: f32 = 21.0;

tafl::model! {
    /// What the list says beside the recent projects.
    #[derive(Default)]
    pub struct Projects {
        /// The open project and its folder as it shows; empty: none is open.
        pub name: String,
        pub path: String,
        /// The key of "Open folder…" (empty: it has none).
        pub open_key: String,
    }
}

bod::command! {
    id: "project.list",
    title: "Show the projects",
    doc: "Open the list of projects under the project's name: the recent projects and \"Open folder…\". Up and Down to choose, Enter to open, Esc to close.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 1, 3).short("Open recent project\u{2026}"),
    handler: |_cx, _args| Ok(json!({ "projects": "list" })),
}

/// The list's model, and the window it is open in.
pub struct Models {
    obj: Obj<Projects>,
    now: Formula<Projects>,
    pub(crate) at: Option<u64>,
}

impl Models {
    pub fn new(e: &mut Engine) -> Models {
        let slab = e.slab(InstanceKey {
            doc: NAME.into(),
            path: std::sync::Arc::from(&[][..]),
        });
        let obj = e.write(Origin::Model, |w| w.insert(Projects::default()));
        let now = e.formula(slab, Stage::Formula, move |r| obj.get(r));
        Models { obj, now, at: None }
    }

    /// The document of the list, over the rows of WELCOME, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents, welcome: &Welcome) {
        let (p, recent) = (self.obj, welcome.recent());
        docs.register(NAME, move |ui, _| {
            let words = ui.state("words", String::new());
            // the open project has its own row, at the top
            let others = ui.filter(recent, move |it, r| it.path(r) != p.path(r));
            let shown = ui.filter(others, move |it, r| {
                let words = words.get(r).trim().to_lowercase();
                let has = |text: String| text.to_lowercase().contains(&words);
                has(it.name(r)) || has(it.path(r))
            });
            ui.card(Level::Overlay, move |ui| {
                ui.when(
                    move |r| !p.path(r).is_empty(),
                    move |ui| {
                        open_row(ui, p);
                        line(ui);
                    },
                );
                ui.when(
                    move |r| others.len(r) > FILTER_FROM,
                    move |ui| field(ui, words),
                );
                ui.when(
                    move |r| !others.is_empty(r),
                    move |ui| {
                        ui.section_title("Recent projects")
                            .pad(Pad {
                                left: size::S3,
                                top: size::S1,
                                right: size::S3,
                                bottom: size::CHOICE_GAP,
                            })
                            .height(Lp(LABEL));
                        ui.list(shown, row)
                            .label("Recent projects")
                            .group(NAME)
                            .letters_to_field()
                            .autofocus()
                            .shrink()
                            .width(Size::Fill(1.0));
                        ui.when(
                            move |r| shown.is_empty(r),
                            |ui| {
                                ui.row(|ui| {
                                    ui.label("No match").colour(T::Muted).role(Role::Status);
                                })
                                .pad(Pad::xy(size::S3, 0.0))
                                .height(Lp(size::TREE_ROW))
                                .centre();
                            },
                        );
                        line(ui);
                    },
                );
                folder_row(ui, p);
            })
            .pad(Pad::xy(0.0, size::S1))
            .width(Size::Fill(1.0))
            .round(T::RPop)
            .shrink()
            .tag(NAME)
            .label("Projects");
            Ok(())
        });
    }
}

/// The line between two parts of the list.
fn line(ui: &mut Ui) {
    ui.row(|ui| {
        ui.row(|_| {})
            .width(Size::Fill(1.0))
            .height(Lp(1.0))
            .fill(T::Border);
    })
    .pad(Pad::xy(0.0, size::S1))
    .width(Size::Fill(1.0));
}

/// The project that is open: it runs nothing.
fn open_row(ui: &mut Ui, p: Obj<Projects>) {
    ui.row(move |ui| {
        ui.icon(|_| Icon("check")).colour(T::Accent);
        ui.column(move |ui| {
            ui.text(move |r| p.name(r)).style(Style::Strong).cut();
            ui.text(move |r| p.path(r))
                .style(Style::Small)
                .colour(T::Subtle)
                .cut();
        })
        .gap(Lp(size::CHOICE_GAP))
        .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(size::S3, 0.0))
    .gap(Lp(size::S2))
    .height(Lp(OPEN_ROW))
    .width(Size::Fill(1.0))
    .centre()
    .role(Role::Group)
    .label("Open project");
}

/// The filter. It has the keys as long as the list is open, so its line is a quiet one: the marked row has the focus's.
fn field(ui: &mut Ui, words: State<String>) {
    ui.row(move |ui| {
        ui.row(move |ui| {
            ui.icon(|_| Icon("search"))
                .colour(T::Subtle)
                .width(Lp(size::CHEVRON));
            ui.input(words)
                .label("Filter projects")
                .hint("Filter projects")
                .group(NAME)
                .autofocus()
                .plain()
                .head()
                .width(Size::Fill(1.0));
        })
        .pad(Pad::xy(size::S2, 0.0))
        .gap(Lp(size::S2))
        .height(Lp(size::FIELD))
        .centre()
        .fill(T::Panel)
        .ring(T::BorderStrong)
        .round(T::RBtn)
        .width(Size::Fill(1.0));
    })
    // the line over it has its own room
    .pad(Pad {
        left: size::S2,
        top: 0.0,
        right: size::S2,
        bottom: size::S1,
    })
    .width(Size::Fill(1.0));
}

/// A row of the recent project IT: its name whole, and what the row has left for its folder. One whose folder is gone is
/// dimmed and says so; it stays, as the folder may come back (a disk that is not there now).
fn row(ui: &mut Ui, it: Obj<Recent>) {
    let place = move |r: &tafl::Rd| match it.missing(r) {
        true => "Folder not found".to_owned(),
        false => it.path(r),
    };
    ui.row(move |ui| {
        ui.switch(
            move |r| it.missing(r),
            move |ui, gone| {
                let says = move |r: &tafl::Rd| format!("{}, {}", it.name(r), place(r));
                let mut row = ui.item_row(says, move |ui| {
                    ui.text(move |r| it.name(r));
                    ui.text(place)
                        .style(Style::Small)
                        .colour(T::Subtle)
                        .strong_selected()
                        .width(Size::Fill(1.0))
                        .cut();
                });
                row.width(Size::Fill(1.0))
                    .height(Lp(size::TREE_ROW))
                    .press("welcome.open-recent", Some(it.erase()));
                if *gone {
                    row.dim();
                }
            },
        );
    })
    .pad(Pad::xy(size::S1, 0.0))
    .width(Size::Fill(1.0));
}

fn folder_row(ui: &mut Ui, p: Obj<Projects>) {
    ui.row(move |ui| {
        ui.list_row(move |ui| {
            ui.label("Open folder\u{2026}");
            ui.spacer();
            ui.text(move |r| p.open_key(r))
                .style(Style::Small)
                .colour(T::Subtle);
        })
        .width(Size::Fill(1.0))
        .height(Lp(size::TREE_ROW))
        .press("file.open-folder", None)
        .role(Role::Button)
        .label("Open folder\u{2026}")
        .autofocus();
    })
    .pad(Pad::xy(size::S1, 0.0))
    .width(Size::Fill(1.0));
}

/// Whether the list stays open when the command ID runs.
fn stays(id: &str) -> bool {
    let own = ["focus.", "zoom.", "menu."];
    id == "project.list" || own.iter().any(|of| id.starts_with(of))
}

impl App {
    /// The list opens over window OS, in the place of what lies over it now; an open one closes.
    pub(crate) fn project_list(&mut self, os: u64) -> Changed {
        if let Some(was) = self.projects.at {
            self.close_projects(was);
            if was == os {
                return self.all_dirty();
            }
        }
        self.lay_over(os, LayerKind::Projects);
        self.check_recent();
        let size = self.palette_area(os);
        if let Err(e) = self.docs.open_projects(&mut self.engine, os, size) {
            tracing::warn!("the list of projects could not be opened: {e}");
            return Changed::Nothing;
        }
        self.projects.at = Some(os);
        // the list is there from now, not from the next frame: the next key is for it
        self.docs.documents().sync(&mut self.engine);
        self.sync_chrome();
        self.all_dirty()
    }

    /// The list of window OS closes, and the keys go back to where they were.
    pub(crate) fn close_projects(&mut self, os: u64) -> Changed {
        if self.projects.at != Some(os) {
            return Changed::Nothing;
        }
        self.docs.close_projects(&mut self.engine, os);
        self.docs.documents().forget_selection(NAME);
        self.projects.at = None;
        self.sync_chrome();
        self.all_dirty()
    }

    /// The command ID comes in window OS: it ends the list there, except one that is about the list.
    pub(crate) fn projects_for(&mut self, os: u64, id: &str) {
        if !stays(id) {
            self.close_projects(os);
        }
    }

    /// Whether AT in window OS is beside the list that is open over it.
    pub(crate) fn beside_projects(&self, os: u64, at: (Lp, Lp)) -> bool {
        if self.projects.at != Some(os) {
            return false;
        }
        let docs = self.docs.docs();
        let hit = docs.hit(os, at);
        !hit.is_some_and(|h| h.blocks.iter().any(|b| docs.tag(*b) == Some(NAME)))
    }

    /// The palette, the list of projects or the question of a folder lies over window OS and has its keys.
    pub(crate) fn covered(&self, os: u64) -> bool {
        self.palette.at == Some(os) || self.projects.at == Some(os) || self.folders.at == Some(os)
    }

    /// The one writer of the list's model: the open project, and KEY, which opens a folder.
    pub(crate) fn sync_projects(&mut self, key: &str) {
        // the list lies over one window; closed, it shows nothing
        let project = match self.projects.at {
            Some(os) => self.project_at(os),
            None => self.open_projects.shown(),
        };
        let want = Projects {
            name: project.map_or_else(String::new, |p| p.name()),
            path: project.map_or_else(String::new, |p| self.welcome.path_of(p.root())),
            open_key: key.to_owned(),
        };
        if self.engine.pull(self.projects.now) != want {
            let obj = self.projects.obj;
            self.engine
                .write(Origin::Model, |w| obj.update(w, |m| *m = want));
        }
    }

    /// The boxes of the list over window ID; none when it is not open (a test reads them).
    pub fn project_boxes(&mut self, id: u64) -> Vec<mynd::BoxFact> {
        let Some(root) = self.docs.projects_root(id) else {
            return Vec::new();
        };
        let docs = self.docs.documents();
        docs.root(root).map_or_else(Vec::new, |b| docs.boxes(b))
    }
}
