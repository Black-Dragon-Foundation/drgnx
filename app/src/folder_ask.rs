//! The question of a folder that is given to the editor while a window shows another project (docs/guide/projects.md,
//! "A folder from a terminal"): this window, or a new one. It is a layer over one window, and the one who asked waits in
//! [`crate::single`], which does what the answer says.

use mot::Token as T;
use mynd::kit::size;
use mynd::{Pad, Size, Ui};
use serde_json::json;
use tafl::{Engine, Obj, Origin};

use crate::chrome::LayerKind;
use crate::frame::App;

/// The document, and the tag of its card and of its buttons.
pub(crate) const NAME: &str = "folder-ask";

tafl::model! {
    /// What the question says.
    #[derive(Default)]
    pub struct Question {
        /// The name of the folder that is asked for; empty: nothing is asked.
        pub folder: String,
        /// The name of the project that the window shows.
        pub shows: String,
        /// A window shows the folder already: the first answer goes to it.
        pub open: bool,
        /// The folder that is asked for, as it shows.
        pub path: String,
        /// The answer is kept for the next time.
        pub remember: bool,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    Here,
    New,
    Cancel,
}

bod::command! {
    id: "window.folder-here",
    title: "Open the folder in this window",
    doc: "The answer \"This window\" to the question of a folder that a terminal asked to open.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "window": "folder-here" })),
}

bod::command! {
    id: "window.folder-new",
    title: "Open the folder in a new window",
    doc: "The answer \"New window\" to the question of a folder that a terminal asked to open.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "window": "folder-new" })),
}

bod::command! {
    id: "window.folder-cancel",
    title: "Do not open the folder",
    doc: "The answer \"Cancel\" to the question of a folder that a terminal asked to open.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "window": "folder-cancel" })),
}

bod::command! {
    id: "window.folder-remember",
    title: "Do not ask again about a folder",
    doc: "The switch of the question of a folder: the answer is kept in the setting window.open-folder.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "window": "folder-remember" })),
}

/// The question's model, the window it is open in, and the answer that waits for the turn.
pub struct Models {
    obj: Obj<Question>,
    pub(crate) at: Option<u64>,
    pub(crate) answer: Option<Answer>,
    /// The switch: the model shows it, and this is it.
    pub(crate) remember: bool,
}

impl Models {
    pub fn new(e: &mut Engine) -> Models {
        let obj = e.write(Origin::Model, |w| w.insert(Question::default()));
        Models {
            obj,
            at: None,
            answer: None,
            remember: false,
        }
    }

    /// The document of the question, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        let q = self.obj;
        docs.register(NAME, move |ui, _| {
            ui.column(move |ui| {
                ui.switch(move |r| q.folder(r), move |ui, folder| card(ui, q, folder));
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
            Ok(())
        });
    }
}

/// What the question says of the window, and of the window that has the folder.
fn says(shows: &str, open: bool) -> String {
    match open {
        true => "A window shows this folder already.".to_owned(),
        false => format!("This window shows {shows}."),
    }
}

fn card(ui: &mut Ui, q: Obj<Question>, folder: &str) {
    ui.dialog(
        NAME,
        &format!("Open {folder}?"),
        size::DIALOG_TOP,
        move |ui| {
            ui.column(move |ui| {
                ui.text(move |r| says(&q.shows(r), q.open(r)))
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.text(move |r| q.path(r))
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.row(move |ui| {
                    ui.toggle("Do not ask again", "window.folder-remember", move |r| {
                        q.remember(r)
                    });
                    ui.label("Do not ask again");
                })
                .gap(kvardi::Lp(size::S2))
                .centre();
            })
            .gap(kvardi::Lp(size::S2))
            .pad(Pad {
                top: size::S2,
                ..Pad::default()
            })
            .width(Size::Fill(1.0));
        },
        move |ui| {
            ui.command_button("window.folder-cancel")
                .words("Cancel")
                .tag(NAME);
            ui.command_button("window.folder-new")
                .words("New window")
                .tag(NAME);
            ui.switch(
                move |r| q.open(r),
                |ui, open| {
                    let words = if *open {
                        "Go to the open window"
                    } else {
                        "This window"
                    };
                    ui.command_button("window.folder-here")
                        .words(words)
                        .tag(NAME)
                        .primary()
                        .autofocus();
                },
            );
        },
    );
}

impl App {
    /// Ask in window OS where FOLDER opens; OPEN: a window shows it already.
    pub(crate) fn ask_folder(&mut self, os: u64, folder: &std::path::Path, open: bool) {
        self.lay_over(os, LayerKind::Folder);
        let want = Question {
            folder: folder
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            shows: self.project_at(os).map_or_else(String::new, |p| p.name()),
            open,
            path: self.welcome.path_of(folder),
            remember: false,
        };
        let obj = self.folders.obj;
        self.engine
            .write(Origin::Model, |w| obj.update(w, |m| *m = want));
        let size = self.palette_area(os);
        if let Err(e) = self.docs.open_folder_ask(&mut self.engine, os, size) {
            tracing::warn!("the question of a folder could not be opened: {e}");
        }
        self.folders.at = Some(os);
        self.folders.answer = None;
        self.folders.remember = false;
        // the question is there from now, not from the next frame: the next key is for it
        self.docs.documents().sync(&mut self.engine);
        self.sync_chrome();
    }

    /// What the question over window ID says; empty with no question (a test reads it).
    pub fn folder_text(&mut self, id: u64) -> String {
        let layer = self.docs.layer(id);
        let Some((_, root)) = layer.filter(|(kind, _)| *kind == LayerKind::Folder) else {
            return String::new();
        };
        let docs = self.docs.documents();
        docs.root(root)
            .map(|b| docs.text(&mut self.engine, b))
            .unwrap_or_default()
    }

    /// The question goes from its window, and the keys go back to where they were.
    pub(crate) fn close_folder_ask(&mut self) {
        if let Some(os) = self.folders.at.take() {
            self.docs.close_folder_ask(&mut self.engine, os);
            self.sync_chrome();
        }
    }

    /// A button of the question, or its switch.
    pub(crate) fn folder_press(&mut self, id: &str) {
        match id {
            "window.folder-here" => self.folders.answer = Some(Answer::Here),
            "window.folder-new" => self.folders.answer = Some(Answer::New),
            "window.folder-cancel" => self.folders.answer = Some(Answer::Cancel),
            _ => {
                self.folders.remember = !self.folders.remember;
                let (obj, on) = (self.folders.obj, self.folders.remember);
                self.engine
                    .write(Origin::Model, |w| obj.update(w, |m| m.remember = on));
            }
        }
    }
}
