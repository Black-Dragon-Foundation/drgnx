//! The start page's state (docs/guide/projects.md, "The start page"): the recent projects as objects with a presentation,
//! and whether the page shows. It is a view, never a source: the list is the file `recent.toml` ([`crate::project::Recent`]
//! is its one owner), and the page shows exactly while the window has no project. [`Welcome::sync`] is the one writer of
//! the models, and the app calls it in the step that changes one of its inputs. The page is the document `welcome`
//! (`app/chrome/welcome.luau`, built to `welcome-draft.html`); the window's centre embeds it while no project is open.
//!
//! A recent project's row runs `welcome.open-recent`: opening is local (it waits for nothing of the hub), so the page opens
//! a folder with no hub too. The command only says which row; the app opens the project ([`Welcome::take_opens`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use kvardi::Lp;
use tafl::{Engine, Formula, InstanceKey, List, Obj, Origin, Stage};

use crate::link::Msg;
use crate::project::Wanted;

#[cfg(test)]
mod tests;

/// The most keys the rows have: the first nine recent projects open with `1` to `9`.
const KEYS: usize = 9;

tafl::model! {
    /// One recent project.
    pub struct Recent {
        /// Its place in the list, 0 first (what `project.open-recent` takes).
        pub index: u64,
        pub name: String,
        /// The project's folder, as it shows: the home folder is `~`.
        pub path: String,
        /// The key that opens it while the page has the focus (`1` to `9`), empty for the rest.
        pub chord: String,
        /// The folder is gone: the row stays, and says so.
        pub missing: bool,
        /// The first row whose folder is there: it has the focus when the page opens.
        pub first: bool,
    }
}

tafl::model! {
    /// What the start page shows.
    pub struct Start {
        /// The page shows: the window has no project.
        pub shown: bool,
        /// There is a recent project to list.
        pub has_recent: bool,
        /// Why the hub is away (the link's typed state in words), empty when it answers: the page's one status line.
        pub away: String,
        /// What indexing runs on, in words ([`crate::embedder::Gpu`]), empty when the hub has not said; with its tone
        /// (`ok`, `warn` or `error`).
        pub gpu: String,
        pub gpu_tone: String,
        /// What was remembered of the last run could not be read: one line says so.
        pub damaged: bool,
        /// The keys of the two actions of the Start column, as they show (empty: none).
        pub open_key: String,
        pub palette_key: String,
        pub recent: List<Recent>,
    }
}

impl mynd::Present for Recent {
    fn present(ui: &mut mynd::Ui, it: Obj<Self>) {
        use mot::Token as T;
        // the first recent project that is there has the focus when the page opens; one whose folder is gone is dimmed
        const FIRST: u32 = 1;
        const GONE: u32 = 2;
        ui.switch(
            move |r| (u32::from(it.first(r)) * FIRST) | (u32::from(it.missing(r)) * GONE),
            move |ui, state| {
                let mut row = ui.list_row(move |ui| {
                    ui.icon(|_| mynd::Icon("folder"))
                        .width(Lp(mynd::kit::size::CHEVRON))
                        .colour(T::Subtle);
                    ui.text(move |r| it.name(r)).style(mynd::Style::LabelStrong);
                    ui.text(move |r| {
                        if it.missing(r) {
                            "Folder not found".to_owned()
                        } else {
                            it.path(r)
                        }
                    })
                    .width(mynd::Size::Fill(1.0))
                    .style(mynd::Style::Small)
                    .cut_middle();
                    ui.when(
                        move |r| !it.missing(r) && !it.chord(r).is_empty(),
                        move |ui| {
                            ui.keycap_of(move |r| it.chord(r));
                        },
                    );
                    // a folder that is gone can be taken out of the list: the X
                    ui.when(
                        move |r| it.missing(r),
                        move |ui| {
                            ui.icon(|_| mynd::Icon("x"))
                                .width(Lp(mynd::kit::size::CHEVRON))
                                .colour(T::Subtle)
                                .press("welcome.forget", Some(it.erase()));
                        },
                    );
                });
                // a click on the row runs the type's default command (the app takes it: `App::press`)
                row.press("welcome.open-recent", Some(it.erase()));
                if state & FIRST != 0 {
                    row.autofocus();
                }
                // a folder that is gone is dimmed: it is there, but not to open
                if state & GONE != 0 {
                    row.dim();
                }
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("welcome.open-recent");
    }
}

/// The recent list after ROOT was opened: ROOT first, once, and the list no longer than MAX. The one rule for the file
/// ([`crate::project::Recent::remember`]) and for the page.
pub fn after(roots: &[PathBuf], root: &Path, max: usize) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    out.extend(roots.iter().filter(|r| r.as_path() != root).cloned());
    out.truncate(max);
    out
}

/// The folder ROOT as a row shows it: HOME in it is `~`.
pub(crate) fn shown_path(root: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| root.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => root.to_string_lossy().into_owned(),
    }
}

/// The rows ROOTS and GONE make, with HOME as `~` in their paths.
fn rows_of(roots: &[PathBuf], gone: &[bool], home: Option<&Path>) -> Vec<Recent> {
    let first = (0..roots.len()).find(|i| !gone.get(*i).copied().unwrap_or(false));
    roots
        .iter()
        .enumerate()
        .map(|(i, r)| Recent {
            index: i as u64,
            name: r.file_name().map_or_else(
                || r.to_string_lossy().into_owned(),
                |n| n.to_string_lossy().into_owned(),
            ),
            path: shown_path(r, home),
            chord: if i < KEYS {
                (i + 1).to_string()
            } else {
                String::new()
            },
            missing: gone.get(i).copied().unwrap_or(false),
            first: first == Some(i),
        })
        .collect()
}

/// The start page's models and their one writer.
pub struct Welcome {
    start: Obj<Start>,
    list: List<Recent>,
    shown: Formula<Vec<(Obj<Recent>, Recent)>>,
    now: Formula<Start>,
    /// The roots the rows show, as the file last gave them, and which of them are gone.
    roots: Vec<PathBuf>,
    gone: Vec<bool>,
    home: Option<PathBuf>,
    /// The folder each row object shows, as [`Welcome::sync`] last wrote it: a pressed row is read here at once, before
    /// the list can change its order.
    on_page: Rc<RefCell<Vec<(tafl::AnyObj, PathBuf)>>>,
    /// The folders of the rows asked to open, taken by the app.
    opens: Rc<RefCell<Vec<PathBuf>>>,
    /// The folders of the rows asked to be forgotten (the X of a gone folder), taken by the app.
    forgets: Rc<RefCell<Vec<PathBuf>>>,
    /// The folders asked to open, each with the window it was asked in.
    claimed: Vec<(u64, PathBuf)>,
    /// The folders whose look is under way ([`crate::frame::App::check_recent`]); true: a check was asked since, so it
    /// looks once more after its answer.
    looking: BTreeMap<PathBuf, bool>,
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
                has_recent: false,
                away: String::new(),
                gpu: String::new(),
                gpu_tone: String::new(),
                damaged: false,
                open_key: String::new(),
                palette_key: String::new(),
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
            gone: Vec::new(),
            home: None,
            on_page: Rc::default(),
            opens: Rc::default(),
            forgets: Rc::default(),
            claimed: Vec::new(),
            looking: BTreeMap::new(),
        }
    }

    /// The model the `welcome` document is opened on.
    pub fn start(&self) -> Obj<Start> {
        self.start
    }

    /// The recent projects' rows, the newest first.
    pub(crate) fn recent(&self) -> List<Recent> {
        self.list
    }

    /// The folder ROOT as a row shows it.
    pub(crate) fn path_of(&self, root: &Path) -> String {
        shown_path(root, self.home.as_deref())
    }

    /// What the model holds now.
    pub fn state(&self, e: &mut Engine) -> Start {
        e.pull(self.now)
    }
    /// The page says from now on that the start could not read what was open.
    pub(crate) fn say_damaged(&self, e: &mut Engine) {
        let start = self.start;
        e.write(Origin::Model, |w| start.update(w, |m| m.damaged = true));
    }

    /// The keys of the Start column's two actions are OPEN and PALETTE, as the keymap says them.
    pub fn set_keys(&self, e: &mut Engine, open: &str, palette: &str) {
        let now = self.state(e);
        if now.open_key == open && now.palette_key == palette {
            return;
        }
        let start = self.start;
        e.write(Origin::Model, |w| {
            start.update(w, |m| {
                m.open_key = open.to_owned();
                m.palette_key = palette.to_owned();
            });
        });
    }
    /// The presentation and the command of the rows, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        docs.present::<Recent>();
        for (id, out) in [
            ("welcome.open-recent", &self.opens),
            ("welcome.forget", &self.forgets),
        ] {
            let (on_page, out) = (self.on_page.clone(), out.clone());
            docs.command::<Recent>(id, move |_w: &mut tafl::Wr, row: Obj<Recent>| {
                let row = row.erase();
                if let Some((_, root)) = on_page.borrow().iter().find(|(o, _)| *o == row) {
                    out.borrow_mut().push(root.clone());
                }
                Ok(())
            });
        }
    }

    /// The list is ROOTS, as the file holds it after a write: a folder keeps what the last check said of it.
    pub fn relist(&mut self, roots: Vec<PathBuf>) {
        self.gone = roots
            .iter()
            .map(|r| {
                self.roots
                    .iter()
                    .zip(&self.gone)
                    .any(|(old, gone)| old == r && *gone)
            })
            .collect();
        self.roots = roots;
    }

    /// ROOT is out of the list (the file's one writer took it out): the rows follow at the next [`Welcome::sync`].
    pub fn forget(&mut self, root: &Path) {
        if let Some(i) = self.roots.iter().position(|r| r == root) {
            self.roots.remove(i);
            if i < self.gone.len() {
                self.gone.remove(i);
            }
        }
    }

    /// The list is ROOTS (the file's, newest first); GONE says which are no folder any more.
    pub fn set_recent(&mut self, roots: Vec<PathBuf>, gone: Vec<bool>) {
        self.roots = roots;
        self.gone = gone;
    }

    /// The user's home folder: a row's path shows it as `~`. A home that is the root of the file system, or none,
    /// shortens nothing.
    pub fn set_home(&mut self, home: Option<PathBuf>) {
        self.home = home.filter(|h| h.parent().is_some());
    }
    /// ROOT was opened: it is the newest. A folder that was gone stays so until a check says else; ROOT itself is here.
    pub fn remember(&mut self, root: &Path, max: usize) {
        let gone: Vec<&PathBuf> = self
            .roots
            .iter()
            .zip(&self.gone)
            .filter_map(|(r, g)| g.then_some(r))
            .collect();
        let roots = after(&self.roots, root, max);
        self.gone = roots
            .iter()
            .map(|r| r != root && gone.contains(&r))
            .collect();
        self.roots = roots;
    }

    /// The check of the folders answered: TOLD says of each folder it looked at whether it is gone. A folder the answer
    /// does not name stays as it is.
    pub fn set_gone(&mut self, told: &[(PathBuf, bool)]) {
        for (root, gone) in self.roots.iter().zip(self.gone.iter_mut()) {
            if let Some((_, g)) = told.iter().find(|(p, _)| p == root) {
                *gone = *g;
            }
        }
    }

    /// A check of ROOT is asked. True when its look starts now; false when one is under way, which looks once more
    /// after its answer.
    fn begin_look(&mut self, root: &Path) -> bool {
        match self.looking.get_mut(root) {
            Some(again) => {
                *again = true;
                false
            }
            None => {
                self.looking.insert(root.to_path_buf(), false);
                true
            }
        }
    }

    /// The look at ROOT ended. True when a check was asked while it was under way.
    fn end_look(&mut self, root: &Path) -> bool {
        self.looking.remove(root) == Some(true)
    }

    /// The roots the rows show.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The folders of the rows asked to open since the last call.
    pub fn take_opens(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.opens.borrow_mut())
    }

    /// The rows asked to open since the last call were asked in window WINDOW.
    pub(crate) fn claim(&mut self, window: u64) {
        let opens = self.take_opens();
        self.claimed
            .extend(opens.into_iter().map(|root| (window, root)));
    }

    /// The claimed folders, each with its window.
    pub(crate) fn take_claimed(&mut self) -> Vec<(u64, PathBuf)> {
        std::mem::take(&mut self.claimed)
    }

    /// The folders of the rows asked to be forgotten since the last call.
    pub fn take_forgets(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.forgets.borrow_mut())
    }

    /// The rows now.
    pub fn rows(&self, e: &mut Engine) -> Vec<(Obj<Recent>, Recent)> {
        e.pull(self.shown)
    }

    /// The one writer: the models hold the roots, and the page shows unless a project is open (PROJECT_OPEN). A row keeps
    /// its object while its folder is in the list, so what is on the row (the focus) stays with that folder. True when
    /// anything changed.
    pub fn sync(
        &self,
        e: &mut Engine,
        project_open: bool,
        away: &str,
        gpu: &crate::embedder::Gpu,
    ) -> bool {
        let want = rows_of(&self.roots, &self.gone, self.home.as_deref());
        let have = self.rows(e);
        let now = self.state(e);
        let same_rows =
            have.len() == want.len() && have.iter().zip(&want).all(|((_, h), w)| h == w);
        if same_rows
            && now.shown == !project_open
            && now.has_recent == !want.is_empty()
            && now.away == away
            && now.gpu == gpu.text
            && now.gpu_tone == gpu.tone
        {
            return false;
        }
        let (start, list) = (self.start, self.list);
        let mut on_page = Vec::new();
        // each row's place in the new list, by the folder it showed; a folder that left has a number that no row has
        let before = self.on_page.borrow().clone();
        let held: Vec<(u64, Obj<Recent>)> = have
            .iter()
            .zip(0..)
            .map(|((o, _), left): (_, u64)| {
                let place = before
                    .iter()
                    .find(|(row, _)| *row == o.erase())
                    .and_then(|(_, root)| self.roots.iter().position(|r| r == root));
                (place.map_or(u64::MAX - left, |p| p as u64), *o)
            })
            .collect();
        e.write(Origin::Model, |w| {
            let mut wanted = Vec::new();
            for r in &want {
                match held.iter().find(|(i, _)| *i == r.index) {
                    Some((_, o)) => {
                        o.update(w, |m| *m = r.clone());
                        wanted.push((r.index, *o));
                    }
                    None => wanted.push((r.index, w.insert(r.clone()))),
                }
            }
            on_page = wanted
                .iter()
                .zip(&self.roots)
                .map(|((_, o), root)| (o.erase(), root.clone()))
                .collect();
            crate::models::order(w, list, &held, &wanted);
            start.update(w, |m| {
                m.shown = !project_open;
                m.has_recent = !want.is_empty();
                m.away = away.to_owned();
                m.gpu = gpu.text.clone();
                m.gpu_tone = gpu.tone.clone();
            });
        });
        *self.on_page.borrow_mut() = on_page;
        true
    }
}

impl crate::frame::App {
    /// Look at each recent folder: whether it is gone comes back as [`Msg::Gone`]. A look at a folder of a mount that
    /// hangs may never return, so each folder has at most one look under way, on a thread of its own, which nothing waits
    /// for, not even the app's end. The answers for one folder come in order, and one that hangs keeps back no other.
    pub(crate) fn check_recent(&mut self) {
        for root in self.welcome.roots().to_vec() {
            self.look_at(root);
        }
    }

    /// Start the look at the folder ROOT, or note the check for the one that is under way.
    fn look_at(&mut self, root: PathBuf) {
        if !self.welcome.begin_look(&root) {
            return;
        }
        let (post, at) = (self.post.clone(), root.clone());
        let started = saman::spawn_thread("app:recent-folder", move |b| {
            let gone = !eitri::fs::is_dir(b, &at);
            post.send(Msg::Gone(at, gone));
        });
        if let Err(e) = started {
            self.welcome.end_look(&root);
            tracing::warn!("a recent folder was not looked at: {e}");
        }
    }

    /// The look at ROOT answered ([`Msg::Gone`]). A check that was asked meanwhile looks again, while the list has it.
    pub(crate) fn folder_looked(&mut self, root: &Path, gone: bool) {
        self.welcome.set_gone(&[(root.to_path_buf(), gone)]);
        if self.welcome.end_look(root) && self.welcome.roots().iter().any(|r| r == root) {
            self.look_at(root.to_path_buf());
        }
    }

    /// The start page's model, to read.
    pub fn start_state(&mut self) -> Start {
        self.welcome.state(&mut self.engine)
    }

    /// The start page's recent rows now.
    pub fn start_rows(&mut self) -> Vec<(Obj<Recent>, Recent)> {
        self.welcome.rows(&mut self.engine)
    }

    /// What the start page asked since the last call is done, as the run loop does after a step: the rows asked to open
    /// are asked to open (opening is local and waits for nothing of the hub), and the rows asked to be forgotten leave
    /// the list. It reads no file. A folder that cannot be opened is a notice.
    pub fn run_start(&mut self) -> villa::Result<crate::frame::Changed> {
        let mut out = crate::frame::Changed::Nothing;
        for (window, root) in self.welcome.take_claimed() {
            // a row of the list of projects was chosen: the keys go back before the open notes where they are
            self.close_projects(window);
            out = self.ask_open(window, "project.open-recent", Wanted::Path(root));
        }
        // by folder, as the row named it: the file may have changed since the page read it
        for root in self.welcome.take_forgets() {
            out = match self.open_command(
                0,
                "project.forget-recent",
                serde_json::json!({ "path": runstav::path_text::encode(&root) }),
            ) {
                Ok(c) => c,
                Err(e) => self.command_failed("project.forget-recent", &e),
            };
        }
        Ok(out)
    }

    /// A click on a part of the start page: a row's command, or the action that asks for a folder.
    pub(crate) fn welcome_press(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<tafl::AnyObj>,
    ) -> crate::frame::Changed {
        match (id, arg) {
            ("welcome.open-recent" | "welcome.forget", Some(row)) => {
                if let Err(e) = self.docs.documents().run(
                    &mut self.engine,
                    &bod::CommandId::from(id),
                    &[row],
                    Origin::User,
                ) {
                    tracing::warn!("`{id}` was refused: {e}");
                }
                self.welcome.claim(os);
                crate::frame::Changed::Nothing
            }
            ("file.open-folder", _) => {
                self.want_folder();
                crate::frame::Changed::Nothing
            }
            _ => crate::frame::Changed::Nothing,
        }
    }
}
