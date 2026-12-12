//! The start page's state (docs/guide/projects.md, "The start page"): the recent projects as objects with a presentation,
//! and whether the page shows. It is a view, never a source: the list is the file `recent.toml` ([`crate::project::Recent`]
//! is its one owner) and the dismissal is the setting `welcome.dismissed` (the hub writes it). [`Welcome::sync`] is the one
//! writer of the models, and the app calls it in the step that changes one of its inputs. The page is the document
//! `welcome` (`app/chrome/welcome.luau`); it holds no place, and the view that shows it embeds it.
//!
//! A recent project's row runs `welcome.open-recent`: opening is local (it waits for nothing of the hub), so the page opens
//! a folder with no hub too. The command only says which row; the app opens the project ([`Welcome::take_opens`]).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tafl::{Engine, Formula, InstanceKey, List, Obj, Origin, Stage};

#[cfg(test)]
mod tests;

tafl::model! {
    /// One recent project.
    pub struct Recent {
        /// Its place in the list, 0 first (what `project.open-recent` takes).
        pub index: u64,
        pub name: String,
        /// The folder that holds it.
        pub dir: String,
    }
}

tafl::model! {
    /// What the start page shows.
    pub struct Start {
        /// The page shows: not dismissed, and no file is open.
        pub shown: bool,
        pub dismissed: bool,
        /// A file is open in a group: the page has nothing to say over it.
        pub over_file: bool,
        /// There is a recent project to list.
        pub has_recent: bool,
        pub recent: List<Recent>,
    }
}

bod::command! {
    id: "welcome.dismiss",
    title: "Dismiss the start page",
    doc: "Hide the start page for good: the setting `welcome.dismissed` is set, and the page does not come back.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "welcome": "dismiss" })),
}

impl mynd::Present for Recent {
    fn present(ui: &mut mynd::Ui, it: Obj<Self>) {
        use mot::Token as T;
        ui.row(move |ui| {
            ui.icon(|_| mynd::Icon("folder")).colour(T::Muted);
            ui.text(move |r| it.name(r));
            ui.spacer();
            ui.text(move |r| it.dir(r)).style(mynd::Style::Subtle);
        })
        // a click on the row runs the type's default command (the app takes it: `App::press`)
        .press("welcome.open-recent", Some(it.erase()));
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("welcome.open-recent");
    }
}

/// The recent list after ROOT was opened: ROOT first, once, and the list no longer than MAX. The one rule for the file
/// ([`crate::project::Recent::remember`]) and for the page.
pub fn after(roots: &[PathBuf], _root: &Path, _max: usize) -> Vec<PathBuf> {
    // STUB: the rule is not written yet
    roots.to_vec()
}

/// The start page's models and their one writer.
pub struct Welcome {
    start: Obj<Start>,
    list: List<Recent>,
    shown: Formula<Vec<(Obj<Recent>, Recent)>>,
    now: Formula<Start>,
    /// The roots the rows show, as the file last gave them.
    roots: Vec<PathBuf>,
    /// The rows asked to open, taken by the app.
    opens: Rc<RefCell<Vec<tafl::AnyObj>>>,
    dismiss: std::cell::Cell<bool>,
}

impl Welcome {
    pub fn new(e: &mut Engine) -> Welcome {
        let slab = e.slab(InstanceKey {
            doc: "welcome".into(),
            path: std::sync::Arc::from(&[][..]),
        });
        let list = e.list::<Recent>();
        let shown = e.formula(slab, Stage::Formula, move |r| {
            let n = list.len(r);
            list.window(r, 0..n)
                .iter()
                .map(|o| (o, o.get(r)))
                .collect::<Vec<_>>()
        });
        let start = e.write(Origin::Model, |w| {
            w.insert(Start {
                shown: false,
                dismissed: false,
                over_file: false,
                has_recent: false,
                recent: list,
            })
        });
        let now = e.formula(slab, Stage::Formula, move |r| start.get(r));
        Welcome {
            start,
            list,
            shown,
            now,
            roots: Vec::new(),
            opens: Rc::default(),
            dismiss: std::cell::Cell::new(false),
        }
    }

    /// The model the `welcome` document is opened on.
    pub fn start(&self) -> Obj<Start> {
        self.start
    }

    /// What the model holds now.
    pub fn state(&self, e: &mut Engine) -> Start {
        e.pull(self.now)
    }

    /// The presentation and the command of the rows, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        docs.present::<Recent>();
        let out = self.opens.clone();
        docs.command::<Recent>(
            "welcome.open-recent",
            move |_w: &mut tafl::Wr, row: Obj<Recent>| {
                out.borrow_mut().push(row.erase());
                Ok(())
            },
        );
    }

    /// The list is ROOTS (the file's, newest first).
    pub fn set_recent(&mut self, roots: Vec<PathBuf>) {
        self.roots = roots;
    }

    /// ROOT was opened: it is the newest.
    pub fn remember(&mut self, root: &Path, max: usize) {
        self.roots = after(&self.roots, root, max);
    }

    /// The roots the rows show.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The rows asked to open since the last call, as their places in the list.
    pub fn take_opens(&self, e: &mut Engine) -> Vec<usize> {
        let asked = std::mem::take(&mut *self.opens.borrow_mut());
        let rows = self.rows(e);
        asked
            .into_iter()
            .filter_map(|a| rows.iter().find(|(o, _)| o.erase() == a))
            .map(|(_, r)| r.index as usize)
            .collect()
    }

    /// The page was asked to be dismissed (the app sets the setting after the step).
    pub fn ask_dismiss(&self) {
        self.dismiss.set(true);
    }

    /// Whether a dismissal was asked since the last call.
    pub fn take_dismiss(&self) -> bool {
        self.dismiss.replace(false)
    }

    /// The rows now.
    pub fn rows(&self, e: &mut Engine) -> Vec<(Obj<Recent>, Recent)> {
        e.pull(self.shown)
    }

    /// The one writer: the models hold ROOTS, whether the page was DISMISSED and whether a file is OPEN. True when they changed.
    pub fn sync(&self, _e: &mut Engine, _dismissed: bool, _file_open: bool) -> bool {
        // STUB: nothing is written yet
        false
    }
}

/// The setting that says the start page was dismissed.
pub const DISMISSED: &str = "welcome.dismissed";

impl crate::frame::App {
    /// The start page's model, to read.
    pub fn start_state(&mut self) -> Start {
        self.welcome.state(&mut self.engine)
    }

    /// The start page's model: what a click on its button is pressed on.
    pub fn start_object(&self) -> Obj<Start> {
        self.welcome.start()
    }

    /// The start page's recent rows now.
    pub fn start_rows(&mut self) -> Vec<(Obj<Recent>, Recent)> {
        self.welcome.rows(&mut self.engine)
    }

    /// The page was dismissed: the setting is set (through the hub when it is ready), and the page follows it.
    pub fn welcome_dismiss(&mut self, b: &saman::Blocking) -> villa::Result<crate::frame::Changed> {
        self.settings
            .change(b, DISMISSED, serde_json::Value::Bool(true))?;
        self.sync_chrome();
        Ok(self.all_dirty())
    }

    /// What the start page asked since the last call is done, as the run loop does after a step: the rows asked to open
    /// are opened (opening is local and waits for nothing of the hub), and a dismissal is set.
    pub fn run_start(&mut self, b: &saman::Blocking) -> villa::Result<crate::frame::Changed> {
        let mut out = crate::frame::Changed::Nothing;
        for i in self.welcome.take_opens(&mut self.engine) {
            let root = self.welcome.roots().get(i).cloned();
            if let Some(root) = root {
                out = self.open_path(b, &root)?;
            }
        }
        if self.welcome.take_dismiss() {
            out = self.welcome_dismiss(b)?;
        }
        Ok(out)
    }

    /// A click on a part of the start page: the row's command, or the button that dismisses it.
    pub(crate) fn welcome_press(
        &mut self,
        id: &str,
        arg: Option<tafl::AnyObj>,
    ) -> crate::frame::Changed {
        match (id, arg) {
            ("welcome.open-recent", Some(row)) => {
                if let Err(e) = self.docs.documents().run(
                    &mut self.engine,
                    &bod::CommandId::from(id),
                    &[row],
                    Origin::User,
                ) {
                    tracing::warn!("`{id}` was refused: {e}");
                }
                crate::frame::Changed::Nothing
            }
            ("welcome.dismiss", _) => {
                self.welcome.ask_dismiss();
                crate::frame::Changed::Nothing
            }
            _ => crate::frame::Changed::Nothing,
        }
    }
}
