//! The chrome's documents: the window, its title row, tabs, the strip over a text, breadcrumb, status bar, dock headers and
//! the notices are Luau parts (`app/chrome/*.luau`) that the app ships inside itself and the user may override
//! (docs/guide/customising.md).
//!
//! Two Luau states hold them. The shipped parts run in a `Builtin` state, from the sources compiled into the binary. An
//! override is the file `<config>/chrome/<part>.luau`; it runs in a `User` state, and a part it defines replaces the
//! shipped one of the same name. So:
//! - a broken override changes nothing: the last good part (an older override, else the shipped part) keeps running, and
//!   one notice says why (the Luau error with its line);
//! - an edit of an override applies at once: the folder is watched (`notify`, no polling) and the part loads again;
//! - `chrome.reset PART` renames the override to `<part>.luau.bak-<stamp>` (it never deletes it) and loads the shipped part;
//! - `--default-chrome` ([`Mode::Shipped`]) never makes the `User` state, so no file in the folder is read.
//!
//! The one store of a part's source is its place: the shipped table here, or the override's file. Nothing keeps a copy.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kvardi::Lp;
use mynd::lua::{Lua, Trust, Watch};
use mynd::{Args, Documents, InstanceId, List, LpRect, Markup, Obj, Placement, Subject};
use tafl::{Engine, Model, Origin};
use tidindi::{DedupTag, Level, Notice, Notices};

use crate::models::chrome::{Crumbs, DockHeader, StatusBar, Strip, TitleRow};
use crate::models::notices::NoticeRow;
use crate::models::view::{Slot, WindowView};
use crate::models::workbench::{Group, Tab};

/// The parts the app ships, by name: each is a file of `app/chrome/` and the name of an override's file.
pub const PARTS: [(&str, &str); 11] = [
    ("window", include_str!("../chrome/window.luau")),
    ("title_row", include_str!("../chrome/title_row.luau")),
    ("tabs", include_str!("../chrome/tabs.luau")),
    ("strip", include_str!("../chrome/strip.luau")),
    ("breadcrumb", include_str!("../chrome/breadcrumb.luau")),
    ("status_bar", include_str!("../chrome/status_bar.luau")),
    ("dock_header", include_str!("../chrome/dock_header.luau")),
    ("notices", include_str!("../chrome/notices.luau")),
    ("index", include_str!("../chrome/index.luau")),
    ("welcome", include_str!("../chrome/welcome.luau")),
    ("palette", include_str!("../chrome/palette.luau")),
];

/// The width of the notices' stack (logical px), the room each toast takes with two lines of words, what a button adds to
/// it, and the width that the words have in it.
const TOAST_W: f32 = 340.0;
const TOAST_H: f32 = 84.0;
const TOAST_BUTTON: f32 = 30.0;
const TOAST_WORDS: f32 = 256.0;
/// How far the stack stands from the lower and the right edge of the editor (the look's notice).
const TOAST_EDGE: f32 = 16.0;
/// The height of the status bar, and the room between the window's cards and its edge (`status_bar.luau`,
/// `window.luau`).
const STATUS_H: f32 = 24.0;
const CARD_GAP: f32 = 6.0;

/// Whether the user's overrides count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Only the shipped parts (`--default-chrome`): no `User` state is made, no file is read.
    Shipped,
    /// The shipped parts and the overrides in this folder.
    Overrides(PathBuf),
}

/// What "show markup" opens.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MarkupSource {
    /// A Luau file.
    File(PathBuf),
    /// Rust code: nothing to open.
    Rust(Subject),
}

/// What one OS window has open.
struct Open {
    window: InstanceId,
    notices: InstanceId,
    /// The palette, while it is open over the window (the top document).
    palette: Option<InstanceId>,
    /// The small list of the clipboard, while it is open, and where it was put.
    small: Option<(InstanceId, LpRect)>,
    /// The drawer of the folded right side, while it is open. The palette and it are never open together.
    drawer: Option<InstanceId>,
    /// The list of projects, while it is open. Nothing else is open over the window then.
    projects: Option<InstanceId>,
}

/// The documents of every window, the two Luau states that define them, and the watch on the overrides.
pub struct ChromeDocs {
    docs: Documents,
    builtin: Lua,
    user: Option<Lua>,
    dir: Option<PathBuf>,
    watch: Option<Watch>,
    /// The watch is on the overrides' folder itself (not on a folder above it, while the folder is not made yet).
    watching_dir: bool,
    /// The parts whose override is loaded now.
    overridden: BTreeSet<String>,
    /// The parts whose last override load failed (their notice is said once, and taken away when one loads).
    failed: BTreeSet<String>,
    open: BTreeMap<u64, Open>,
    notices: Arc<Notices>,
}

fn source_name(part: &str) -> PathBuf {
    PathBuf::from(format!("shipped/{part}.luau"))
}

fn key(part: &str) -> DedupTag {
    DedupTag(format!("chrome:{part}"))
}

/// What a probe of a part's first presentation may take (CPU time of the UI thread): a part that takes longer is a load
/// error, as a formula past its budget is.
const PROBE_BUDGET: Duration = Duration::from_millis(250);

/// The title of every command of the registry, by id: a control a part builds with no name is named by its command's.
fn command_titles() -> villa::Result<std::collections::HashMap<String, String>> {
    Ok(bod::Registry::linked()?
        .list()
        .map(|c| (c.id.0.clone(), c.title.clone()))
        .collect())
}

/// The model types the parts read.
fn expose_all(docs: &mut Documents) {
    docs.expose::<TitleRow>();
    docs.expose::<StatusBar>();
    docs.expose::<Crumbs>();
    docs.expose::<Strip>();
    docs.expose::<DockHeader>();
    docs.expose::<Tab>();
    docs.expose::<Group>();
    docs.expose::<Slot>();
    docs.expose::<WindowView>();
    docs.expose::<NoticeRow>();
    docs.expose::<crate::index::Controls>();
    docs.expose::<crate::start::Start>();
    docs.expose::<crate::start::Recent>();
    docs.expose::<crate::palette::Palette>();
    docs.expose::<crate::palette::Command>();
    docs.expose::<crate::palette::Entry>();
}

/// The first presentation of a T with no data, in a document of its own in DOCS: what it has no name for. A problem the
/// state noted while it built counts too.
fn first_presentation<T: Model + Default>(
    e: &mut Engine,
    docs: &mut Documents,
    lua: &Lua,
) -> Vec<String> {
    docs.register("chrome-probe", |ui, args| {
        ui.show(args.obj::<T>(0)?);
        Ok(())
    });
    let obj = e.write(Origin::Model, |w| w.insert(T::default()));
    let at = Placement {
        window: 0,
        rect: whole((1000.0, 600.0)),
    };
    let mut said = Vec::new();
    let opened = lua.bounded(PROBE_BUDGET, || {
        let i = docs.open(e, "chrome-probe", Args::new().with_obj(obj), at)?;
        docs.sync(e);
        Ok::<_, villa::Error>(i)
    });
    match opened {
        Ok(i) => {
            said.extend(lua.take_problems());
            if said.is_empty() && !docs.unnamed_controls(e, i).is_empty() {
                said.push("A control of the part has no name.".to_owned());
            }
            docs.close(e, i);
        }
        Err(err) => said.push(err.to_string()),
    }
    said.extend(lua.take_problems());
    said
}

impl ChromeDocs {
    /// The documents for MODE: every shipped part is loaded, then every override that is there.
    pub fn new(
        b: &saman::Blocking,
        e: &mut Engine,
        mode: Mode,
        notices: Arc<Notices>,
    ) -> villa::Result<ChromeDocs> {
        ChromeDocs::over(b, e, mode, notices, Documents::new())
    }

    /// [`ChromeDocs::new`] in DOCS, which can have the text of files.
    pub fn over(
        b: &saman::Blocking,
        e: &mut Engine,
        mode: Mode,
        notices: Arc<Notices>,
        mut docs: Documents,
    ) -> villa::Result<ChromeDocs> {
        expose_all(&mut docs);
        let mut builtin = Lua::new(e, &mut docs, Trust::Builtin)?;
        let titles = command_titles()?;
        docs.set_command_titles(titles.clone());
        builtin.set_command_titles(titles.clone());
        for (part, src) in PARTS {
            builtin.load_source(e, &mut docs, &source_name(part), src)?;
        }
        let (user, dir) = match mode {
            Mode::Shipped => (None, None),
            Mode::Overrides(dir) => {
                let user = Lua::new(e, &mut docs, Trust::User)?;
                user.set_command_titles(titles);
                (Some(user), Some(dir))
            }
        };
        let mut me = ChromeDocs {
            docs,
            builtin,
            user,
            dir,
            watch: None,
            watching_dir: false,
            overridden: BTreeSet::new(),
            failed: BTreeSet::new(),
            open: BTreeMap::new(),
            notices,
        };
        // the watch comes before the read, so that no change falls between them
        me.rewatch(b);
        me.load_overrides(b, e);
        #[cfg(test)]
        crate::order::reached(crate::order::Point::ChromeLoaded, b);
        Ok(me)
    }

    /// The documents, for a frame, a hit and a text.
    pub fn documents(&mut self) -> &mut Documents {
        &mut self.docs
    }

    /// The documents, read only.
    pub fn docs(&self) -> &Documents {
        &self.docs
    }

    /// The part NAME on ARGS on its own, in a pane of SIZE (logical px) that no window shows: a view that no host embeds
    /// yet, and what a test reads the text of.
    pub fn open_part(
        &mut self,
        e: &mut Engine,
        name: &str,
        args: Args,
        size: (f32, f32),
    ) -> villa::Result<InstanceId> {
        let at = Placement {
            window: 0,
            rect: whole(size),
        };
        self.docs.open(e, name, args, at)
    }

    /// The override of PART's file, when the mode has a folder.
    fn path_of(&self, part: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(format!("{part}.luau")))
    }

    /// Every file of the folder that names a part is loaded; any other `.luau` file is said once and left alone.
    fn load_overrides(&mut self, b: &saman::Blocking, e: &mut Engine) {
        let Some(dir) = self.dir.clone() else { return };
        let Ok(rd) = eitri::fs::read_dir(b, &dir) else {
            return;
        };
        let mut names: Vec<PathBuf> = rd.flatten().map(|f| f.path()).collect();
        names.sort();
        for p in names {
            self.changed_file(b, e, &p);
        }
    }

    /// Make the watch again over the overrides' folder and the override files in it (a file may be a link into another
    /// folder). A folder that is not there yet is not given up: its nearest folder that exists is watched, and the folder is
    /// watched as soon as it is made.
    fn rewatch(&mut self, b: &saman::Blocking) {
        let (Some(user), Some(dir)) = (self.user.as_mut(), self.dir.clone()) else {
            return;
        };
        loop {
            self.watching_dir = eitri::fs::is_dir(b, &dir);
            let mut targets = Vec::new();
            if self.watching_dir {
                targets.push(dir.clone());
                let files = PARTS.iter().map(|(n, _)| dir.join(format!("{n}.luau")));
                targets.extend(files.filter(|f| eitri::fs::is_file(b, f)));
            } else {
                let above = dir.ancestors().skip(1).find(|a| eitri::fs::is_dir(b, a));
                targets.extend(above.map(Path::to_path_buf));
            }
            if targets.is_empty() {
                self.watch = None;
                return;
            }
            #[cfg(test)]
            crate::order::reached(crate::order::Point::ChromeFolderChosen, b);
            // a folder above the overrides' (not made yet) is watched for the way to it only: the other entries of the
            // user's folders are not the editor's, and an idle editor wakes for none of them
            let only = (!self.watching_dir).then_some(dir.as_path());
            match user.watch_dirs(b, &targets, only) {
                Ok(w) => self.watch = Some(w),
                Err(err) => {
                    self.watch = None;
                    tracing::warn!("the chrome's overrides are not watched: {err}");
                    return;
                }
            }
            // a folder on the way that was made before the watch stood is not heard: the nearer one is watched instead
            let nearer = dir
                .ancestors()
                .take_while(|a| Some(*a) != targets.first().map(PathBuf::as_path))
                .any(|a| eitri::fs::is_dir(b, a));
            if !nearer {
                return;
            }
        }
    }

    /// Readable when an override file changed ([`ChromeDocs::reload`] reads what changed).
    pub fn watch_fd(&self) -> Option<BorrowedFd<'_>> {
        self.watch.as_ref().map(Watch::fd)
    }

    /// Load again the parts whose files changed since the last call (never waits). True when a part loaded or went.
    pub fn reload(&mut self, b: &saman::Blocking, e: &mut Engine) -> bool {
        let Some(w) = self.watch.as_mut() else {
            return false;
        };
        let mut paths = w.changed();
        if !self.watching_dir {
            // the folder was not there: something moved on the way to it. Watch what exists now; when the folder is
            // there, read what it holds (the watch is made first, so a file made meanwhile is not missed).
            if paths.is_empty() {
                return false;
            }
            self.rewatch(b);
            if !self.watching_dir {
                return false;
            }
            self.load_overrides(b, e);
            return !self.overridden.is_empty();
        }
        paths.sort();
        paths.dedup();
        let mut any = false;
        for p in paths {
            any |= self.changed_file(b, e, &p);
        }
        any
    }

    /// File P changed (or was found at the start). A `<part>.luau` is loaded when it exists and unloaded when it does not.
    fn changed_file(&mut self, b: &saman::Blocking, e: &mut Engine, p: &Path) -> bool {
        if p.extension().and_then(|x| x.to_str()) != Some("luau") {
            return false;
        }
        let Some(part) = p.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            return false;
        };
        if !PARTS.iter().any(|(n, _)| *n == part) {
            let names: Vec<&str> = PARTS.iter().map(|(n, _)| *n).collect();
            self.say(
                &key(&part),
                Level::Warning,
                format!("{part}.luau is no chrome part"),
                format!(
                    "The chrome parts are {}. This file is not loaded.",
                    names.join(", ")
                ),
            );
            return false;
        }
        self.load_part(b, e, &part)
    }

    /// Why the part PART at PATH may not run, or none. The file loads in a scratch state: its own engine (with the model
    /// it shows), its own documents and its own Luau, all dropped when the check ends, so the app's engine gets nothing.
    /// The part's first presentation runs there on a model with no data, through the code a window runs: a control with
    /// no name, a build that fails or runs past [`PROBE_BUDGET`] is the answer. The running state is never touched. A file
    /// that does not load at all is the real load's to report. A part with no model of its own to show (the window, the
    /// tabs, the notices) has no first presentation to run.
    pub fn probe(b: &saman::Blocking, app: &Engine, part: &str, path: &Path) -> Option<String> {
        if !matches!(
            part,
            "title_row" | "status_bar" | "strip" | "breadcrumb" | "dock_header"
        ) {
            return None;
        }
        let pool = app.pool();
        let clock = Arc::new(crate::displays::UiClock(pool.handle()));
        let mut e = Engine::new(pool, clock);
        let mut docs = Documents::new();
        expose_all(&mut docs);
        let mut lua = Lua::new(&mut e, &mut docs, Trust::User).ok()?;
        lua.load(b, &mut e, &mut docs, path).ok()?;
        let said = match part {
            "title_row" => first_presentation::<TitleRow>(&mut e, &mut docs, &lua),
            "status_bar" => first_presentation::<StatusBar>(&mut e, &mut docs, &lua),
            "strip" => first_presentation::<Strip>(&mut e, &mut docs, &lua),
            "breadcrumb" => first_presentation::<Crumbs>(&mut e, &mut docs, &lua),
            _ => first_presentation::<DockHeader>(&mut e, &mut docs, &lua),
        };
        said.into_iter().next()
    }

    /// Part PART's override is loaded again from its file, or taken out when the file is gone.
    fn load_part(&mut self, b: &saman::Blocking, e: &mut Engine, part: &str) -> bool {
        let Some(path) = self.path_of(part) else {
            return false;
        };
        if self.user.is_none() {
            return false;
        }
        if eitri::fs::is_file(b, &path)
            && let Some(why) = Self::probe(b, e, part, &path)
        {
            // the part never reached the running state: the last good part keeps running
            self.failed.insert(part.to_owned());
            self.say(
                &key(part),
                Level::Warning,
                format!("{part}.luau did not load"),
                format!("{why} The last good {part} part stays."),
            );
            return false;
        }
        let Some(user) = self.user.as_mut() else {
            return false;
        };
        if eitri::fs::is_file(b, &path) {
            match user.load(b, e, &mut self.docs, &path) {
                Ok(()) => {
                    self.overridden.insert(part.to_owned());
                    if self.failed.remove(part) {
                        self.clear(&key(part));
                    }
                    true
                }
                Err(err) => {
                    // the old definitions stay: the last good part keeps running
                    self.failed.insert(part.to_owned());
                    self.say(
                        &key(part),
                        Level::Warning,
                        format!("{part}.luau did not load"),
                        format!("{err} The last good {part} part stays."),
                    );
                    false
                }
            }
        } else {
            self.drop_override(e, part, &path)
        }
    }

    /// The override of PART at PATH is out: the shipped part runs again.
    fn drop_override(&mut self, e: &mut Engine, part: &str, path: &Path) -> bool {
        let was = self.overridden.remove(part);
        if self.failed.remove(part) {
            self.clear(&key(part));
        }
        if !was {
            return false;
        }
        if let Some(user) = self.user.as_mut() {
            user.unload(e, &mut self.docs, path);
        }
        if let Some((_, src)) = PARTS.iter().find(|(n, _)| *n == part)
            && let Err(err) = self
                .builtin
                .load_source(e, &mut self.docs, &source_name(part), src)
        {
            tracing::error!("the shipped chrome part {part} did not load: {err}");
        }
        true
    }

    /// Put the override of PART aside as `<part>.luau.bak-<STAMP>` (it is never deleted) and run the shipped part. The new
    /// name is the answer; a part with no file is an error.
    pub fn reset(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        part: &str,
        stamp: &str,
    ) -> villa::Result<PathBuf> {
        if !PARTS.iter().any(|(n, _)| *n == part) {
            return Err(villa::Error::not_found(format!(
                "There is no chrome part called `{part}`."
            )));
        }
        let path = self.path_of(part).ok_or_else(|| {
            villa::Error::unavailable(
                "The editor runs with its default chrome: nothing is overridden.",
            )
        })?;
        if !eitri::fs::is_file(b, &path) {
            return Err(villa::Error::not_found(format!(
                "The part `{part}` has no override to reset."
            )));
        }
        let aside = path.with_file_name(format!("{part}.luau.bak-{stamp}"));
        eitri::rename_file(b, &path, &aside)?;
        self.drop_override(e, part, &path);
        Ok(aside)
    }

    /// Where "show markup" of document NAME opens: the Luau file that defines it (the override when there is one), or
    /// Rust code. A part the app ships has a reference copy in `<chrome folder>/shipped/<part>.luau`, written afresh by
    /// each call, so it is never an old one; the copy is no override (the folder's loader reads only the folder itself).
    pub fn markup_source(&self, b: &saman::Blocking, name: &str) -> villa::Result<MarkupSource> {
        let mut luas: Vec<&Lua> = self.user.iter().collect();
        luas.push(&self.builtin);
        match self.docs.markup_of_document(name, &luas) {
            Markup::Rust { subject } => Ok(MarkupSource::Rust(subject)),
            Markup::Luau { module, .. } => {
                let Some((part, src)) = PARTS.iter().find(|(p, _)| source_name(p) == module) else {
                    return Ok(MarkupSource::File(module));
                };
                let dir = self.dir.as_ref().ok_or_else(|| {
                    villa::Error::unavailable(
                        "The editor runs with its default chrome: there is no folder for the source it ships.",
                    )
                })?;
                let copy = dir.join("shipped").join(format!("{part}.luau"));
                if let Some(parent) = copy.parent() {
                    eitri::fs::create_dir_all(b, parent).map_err(|e| {
                        villa::Error::io("The shipped source's folder could not be made.")
                            .with_source(e)
                    })?;
                }
                eitri::replace_file(b, &copy, src.as_bytes())?;
                Ok(MarkupSource::File(copy))
            }
        }
    }

    /// The problems of the builds since the last call, of the shipped parts and of the user's.
    pub(crate) fn take_problems(&mut self) -> Vec<String> {
        let mut all = self.builtin.take_problems();
        if let Some(u) = &self.user {
            all.extend(u.take_problems());
        }
        all
    }

    /// What the builds since the last call could not raise (a control that came out with no name, a presentation that
    /// failed): one notice each, which names the control. A control with no name is built with its command's id as its
    /// name, so no control is ever nameless.
    pub fn report_problems(&mut self) {
        for p in self.take_problems() {
            self.say(
                &DedupTag(format!("chrome:build:{p}")),
                Level::Warning,
                "A chrome part has a problem".to_owned(),
                p,
            );
        }
    }

    fn say(&self, k: &DedupTag, level: Level, title: String, text: String) {
        self.notices.post(Notice {
            source: "chrome".into(),
            level,
            title,
            text,
            key: Some(k.clone()),
            ..Notice::default()
        });
    }

    fn clear(&self, k: &DedupTag) {
        self.notices.post(Notice {
            source: "chrome".into(),
            key: Some(k.clone()),
            clear: true,
            ..Notice::default()
        });
    }

    /// OS window W has its documents: the `window` document on VIEW over SIZE (logical px), and the notices' stack.
    pub fn open_window(
        &mut self,
        e: &mut Engine,
        w: u64,
        view: Obj<WindowView>,
        toasts: List<NoticeRow>,
        size: (f32, f32),
    ) -> villa::Result<()> {
        let window = self.docs.open(
            e,
            "window",
            Args::new().with_obj(view),
            Placement {
                window: w,
                rect: whole(size),
            },
        )?;
        let notices = self.docs.open(
            e,
            "notices",
            Args::new().with_list(toasts),
            Placement {
                window: w,
                rect: stack(size, 0.0, 0.0),
            },
        )?;
        self.open.insert(
            w,
            Open {
                window,
                notices,
                palette: None,
                small: None,
                drawer: None,
                projects: None,
            },
        );
        Ok(())
    }

    /// The palette document opens over window W on PALETTE (size: the window's, logical px). A palette that is open stays.
    pub fn open_palette(
        &mut self,
        e: &mut Engine,
        w: u64,
        palette: Obj<crate::palette::Palette>,
        size: (f32, f32),
    ) -> villa::Result<()> {
        if self.open.get(&w).is_none_or(|o| o.palette.is_some()) {
            return Ok(());
        }
        let i = self.docs.open(
            e,
            "palette",
            Args::new().with_obj(palette),
            Placement {
                window: w,
                rect: palette_rect(size),
            },
        )?;
        self.docs.open_overlay(w, i);
        if let Some(o) = self.open.get_mut(&w) {
            o.palette = Some(i);
        }
        Ok(())
    }

    /// DOC opens over the whole of window W, on top of its chrome, in the palette's place: a scene's page.
    pub(crate) fn open_page(
        &mut self,
        e: &mut Engine,
        w: u64,
        doc: &str,
        size: (f32, f32),
    ) -> villa::Result<()> {
        let i = self.docs.open(
            e,
            doc,
            Args::new(),
            Placement {
                window: w,
                rect: whole(size),
            },
        )?;
        // the page takes the window's own slot, so `place` gives it the whole window
        if let Some(o) = self.open.get_mut(&w) {
            let old = std::mem::replace(&mut o.window, i);
            self.docs.close(e, old);
        }
        Ok(())
    }

    /// The palette over window W closes.
    pub fn close_palette(&mut self, e: &mut Engine, w: u64) {
        if let Some(i) = self.open.get_mut(&w).and_then(|o| o.palette.take()) {
            self.docs.close(e, i);
        }
    }

    /// The palette document of window W, while it is open.
    pub fn palette_root(&self, w: u64) -> Option<InstanceId> {
        self.open.get(&w).and_then(|o| o.palette)
    }

    /// The document DOC opens at RECT over window W, as its small list; KEYS: the pointer and the keys stay in it.
    pub(crate) fn open_small(
        &mut self,
        e: &mut Engine,
        w: u64,
        doc: &str,
        rect: LpRect,
        keys: bool,
    ) -> villa::Result<()> {
        self.close_small(e, w);
        let at = Placement { window: w, rect };
        let i = self.docs.open(e, doc, Args::new(), at)?;
        if keys {
            self.docs.open_overlay(w, i);
        }
        if let Some(o) = self.open.get_mut(&w) {
            o.small = Some((i, rect));
        }
        Ok(())
    }

    /// The small list over window W closes.
    pub(crate) fn close_small(&mut self, e: &mut Engine, w: u64) {
        if let Some((i, _)) = self.open.get_mut(&w).and_then(|o| o.small.take()) {
            self.docs.close(e, i);
        }
    }

    /// The small list over window W, and where it is.
    pub(crate) fn small(&self, w: u64) -> Option<(InstanceId, LpRect)> {
        self.open.get(&w).and_then(|o| o.small)
    }

    /// Document DOC opens in the drawer over window W (SIZE: the window's, logical px). A drawer that is open stays.
    pub(crate) fn open_drawer(
        &mut self,
        e: &mut Engine,
        w: u64,
        doc: &str,
        size: (f32, f32),
    ) -> villa::Result<()> {
        if self.open.get(&w).is_none_or(|o| o.drawer.is_some()) {
            return Ok(());
        }
        let at = Placement {
            window: w,
            rect: drawer_rect(size),
        };
        let i = self.docs.open(e, doc, Args::new(), at)?;
        self.docs.open_overlay(w, i);
        if let Some(o) = self.open.get_mut(&w) {
            o.drawer = Some(i);
        }
        Ok(())
    }

    /// The drawer over window W closes, and the keys go back to where they were.
    pub(crate) fn close_drawer(&mut self, e: &mut Engine, w: u64) {
        if let Some(i) = self.open.get_mut(&w).and_then(|o| o.drawer.take()) {
            self.docs.close(e, i);
        }
    }

    /// The drawer's document of window W, while it is open.
    pub fn drawer_root(&self, w: u64) -> Option<InstanceId> {
        self.open.get(&w).and_then(|o| o.drawer)
    }

    /// The list of projects opens over window W (SIZE: the window's, logical px). A list that is open stays.
    pub(crate) fn open_projects(
        &mut self,
        e: &mut Engine,
        w: u64,
        size: (f32, f32),
    ) -> villa::Result<()> {
        if self.open.get(&w).is_none_or(|o| o.projects.is_some()) {
            return Ok(());
        }
        let at = Placement {
            window: w,
            rect: projects_rect(size),
        };
        let i = self.docs.open(e, crate::projects::NAME, Args::new(), at)?;
        self.docs.open_overlay(w, i);
        if let Some(o) = self.open.get_mut(&w) {
            o.projects = Some(i);
        }
        Ok(())
    }

    /// The list of projects over window W closes, and the keys go back to where they were.
    pub(crate) fn close_projects(&mut self, e: &mut Engine, w: u64) {
        if let Some(i) = self.open.get_mut(&w).and_then(|o| o.projects.take()) {
            self.docs.close(e, i);
        }
    }

    /// The document of the list of projects over window W, while it is open.
    pub(crate) fn projects_root(&self, w: u64) -> Option<InstanceId> {
        self.open.get(&w).and_then(|o| o.projects)
    }

    /// The notices' document of window W.
    pub fn notices_root(&self, w: u64) -> Option<InstanceId> {
        self.open.get(&w).map(|o| o.notices)
    }

    /// Window W is SIZE now, with toasts that are TOASTS px high ([`toasts_height`]) and RIGHT px of docks at the right of
    /// its editor.
    pub fn place(&mut self, w: u64, size: (f32, f32), toasts: f32, right: f32) {
        let Some(o) = self.open.get(&w) else { return };
        let (win, not, pal) = (o.window, o.notices, o.palette);
        let (small, drawer) = (o.small, o.drawer);
        let mut places = vec![(win, whole(size)), (not, stack(size, toasts, right))];
        if let Some(p) = pal {
            places.push((p, palette_rect(size)));
        }
        if let Some((s, rect)) = small {
            places.push((s, inside(rect, size)));
        }
        if let Some(d) = drawer {
            places.push((d, drawer_rect(size)));
        }
        if let Some(p) = o.projects {
            places.push((p, projects_rect(size)));
        }
        for (i, rect) in places {
            if let Err(err) = self.docs.place(i, Placement { window: w, rect }) {
                tracing::warn!("window {w}'s chrome is not placed: {err}");
            }
        }
    }

    /// The instances of window W, bottom first: its `window`, its notices, the drawer, the small list of the clipboard, the
    /// list of projects and the palette (on top, while they are open).
    pub fn roots(&self, w: u64) -> Vec<InstanceId> {
        self.open
            .get(&w)
            .map(|o| {
                let mut v = vec![o.window, o.notices];
                v.extend(o.drawer);
                v.extend(o.small.map(|s| s.0));
                v.extend(o.projects);
                v.extend(o.palette);
                v
            })
            .unwrap_or_default()
    }

    /// The `window` document of W, for a test's look at what it drew.
    pub fn window_root(&self, w: u64) -> Option<InstanceId> {
        self.open.get(&w).map(|o| o.window)
    }

    /// Window W is gone: its documents close.
    pub fn close_window(&mut self, e: &mut Engine, w: u64) {
        if let Some(o) = self.open.remove(&w) {
            self.docs.close(e, o.window);
            self.docs.close(e, o.notices);
            let small = o.small.map(|s| s.0);
            let over = o.palette.into_iter().chain(small).chain(o.drawer);
            for over in over.chain(o.projects) {
                self.docs.close(e, over);
            }
        }
    }

    /// The windows that have documents.
    pub fn windows(&self) -> Vec<u64> {
        self.open.keys().copied().collect()
    }

    /// The load errors of the parts, each beside its name (a test reads them; the user reads the notice).
    pub fn errors(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for lua in [Some(&self.builtin), self.user.as_ref()]
            .into_iter()
            .flatten()
        {
            out.extend(
                lua.errors()
                    .iter()
                    .map(|(p, m)| (p.display().to_string(), m.clone())),
            );
        }
        out
    }

    /// The parts whose override runs now.
    pub fn overridden(&self) -> Vec<String> {
        self.overridden.iter().cloned().collect()
    }
}

/// The window's whole area: the `window` document fills it.
fn whole(size: (f32, f32)) -> LpRect {
    LpRect::new(Lp(0.0), Lp(0.0), Lp(size.0), Lp(size.1))
}

/// RECT moved into a window of SIZE, and as small as it.
fn inside(rect: LpRect, size: (f32, f32)) -> LpRect {
    let (w, h) = (rect.w.0.min(size.0), rect.h.0.min(size.1));
    LpRect::new(
        Lp(rect.x.0.clamp(0.0, size.0 - w)),
        Lp(rect.y.0.clamp(0.0, size.1 - h)),
        Lp(w),
        Lp(h),
    )
}

/// The drawer's area: over the centre at the right edge, between the title row and the status bar.
fn drawer_rect(size: (f32, f32)) -> LpRect {
    const EDGE: f32 = 6.0;
    const WIDE: f32 = 392.0;
    let w = WIDE.min((size.0 - 2.0 * EDGE).max(0.0));
    LpRect::new(
        Lp(size.0 - EDGE - w),
        Lp(38.0),
        Lp(w),
        Lp((size.1 - 38.0 - 24.0).max(0.0)),
    )
}

/// The area of the list of projects: under the project's name, 360 px wide, and to the window's end. The card in it is only
/// as high as its rows.
fn projects_rect(size: (f32, f32)) -> LpRect {
    const EDGE: f32 = 8.0;
    const WIDE: f32 = 360.0;
    const TOP: f32 = 38.0;
    LpRect::new(
        Lp(EDGE),
        Lp(TOP),
        Lp(WIDE.min((size.0 - 2.0 * EDGE).max(0.0))),
        Lp((size.1 - TOP - EDGE).max(0.0)),
    )
}

/// The palette's area: 640 px wide (the look's palette), centred, under the title row, as tall as its field and nine rows.
fn palette_rect(size: (f32, f32)) -> LpRect {
    let w = 640.0_f32.min(size.0);
    LpRect::new(
        Lp(((size.0 - w) / 2.0).max(0.0)),
        Lp(64.0),
        Lp(w),
        Lp(360.0_f32.min((size.1 - 64.0).max(0.0))),
    )
}

/// The height that the toasts ROWS need, all their words shown.
pub(crate) fn toasts_height(
    b: &saman::Blocking,
    fonts: &stafr::Fonts,
    scale: &kvardi::Scale,
    rows: &[NoticeRow],
) -> f32 {
    let role = stafr::Role::Small;
    let line = fonts.metrics(b, role, scale).line_height.0 as f32 / scale.effective();
    let room = Lp(TOAST_WORDS).to_px(scale).0;
    let high = rows.iter().map(|row| {
        let words = mynd::layout::text::wrap_lines(b, fonts, role, &row.text, room, scale).len();
        let lines = words + usize::from(!row.path.is_empty());
        let button = if row.action.is_empty() {
            0.0
        } else {
            TOAST_BUTTON
        };
        TOAST_H + button + line * lines.saturating_sub(2) as f32
    });
    high.sum()
}

/// The notices' stack at the lower right of the editor, HIGH px high (0: no toast, so no area, and it takes no click).
/// RIGHT is the width of what stands at the right of the editor's card.
fn stack(size: (f32, f32), high: f32, right: f32) -> LpRect {
    let bottom = size.1 - STATUS_H - TOAST_EDGE;
    let h = high.min(bottom.max(0.0));
    LpRect::new(
        Lp((size.0 - right - CARD_GAP - TOAST_EDGE - TOAST_W).max(0.0)),
        Lp(bottom - h),
        Lp(if high > 0.0 { TOAST_W } else { 0.0 }),
        Lp(h),
    )
}

#[cfg(test)]
mod tests;
