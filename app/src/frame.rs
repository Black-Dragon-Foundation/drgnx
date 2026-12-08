//! The UI thread's state and its frames: events change the state ([`App::step`]), and a window whose state changed
//! gets one frame ([`App::commit`]) once the compositor has shown its last one. No I/O and no waits here: the run loop
//! (`run.rs`) feeds the events and presents the frames.

use crate::displays::{Displays, ScaleChange};
use crate::draw;
use crate::fonts;
use crate::inbox::{self, Inbox};
use crate::index::{self, Index, Missing};
use crate::link::{Link, Msg};
use crate::models;
use crate::project::{Open, Project, Recent};
use crate::settings::{self, Applied, Settings};
use crate::trace::{Trace, trace};
use crate::zoom::{self, SETTING};
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps};
use kvardi::{Level, Lp, Px, Scale};
use skel::event::{NHSHELL_STATE_SUSPENDED, Record, ShellEvent};
use skipan::{THEME_KEY, ThemeSwitch};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use tafl::Engine;
use tidindi::Notices;

/// The root layer of every window.
pub const ROOT: LayerId = LayerId(0);

/// The title of a window with no project open.
pub const UNTITLED: &str = "drgnx";

/// What an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// Nothing that shows.
    Nothing,
    /// A window needs a new frame.
    Redraw,
    /// The last window closed, or the display went: the editor ends.
    Quit,
}

/// One window as the UI thread knows it.
#[derive(Debug)]
pub struct Win {
    /// Its size in logical pixels.
    pub size: (i32, i32),
    /// The configure the next frame acks.
    pub ack: Option<u32>,
    /// Hidden (minimised, or the compositor suspended it): no frame until it shows again.
    pub suspended: bool,
    /// What it shows changed since its last frame.
    pub dirty: bool,
    /// A frame is with the compositor and has not been shown yet.
    pub in_flight: bool,
    /// The compositor configured it: it may draw.
    pub configured: bool,
    /// The scene of its last frame: the next frame's damage is what differs from it (none: the whole window).
    pub drawn: Option<Arc<Committed>>,
}

impl Win {
    /// Its size in device pixels at its display's scale OUTPUT (the window's zoom changes the layout, not the buffer).
    pub fn size_px(&self, output: f32) -> (i32, i32) {
        let s = Scale {
            output,
            ..Scale::default()
        };
        let px = |l: i32| Lp(l as f32).to_px(&s).0;
        (px(self.size.0), px(self.size.1))
    }
}

/// The UI thread's state.
pub struct App {
    windows: BTreeMap<u64, Win>,
    /// Frames committed since the start.
    pub commits: u64,
    /// The first frame was shown.
    pub presented: bool,
    /// The displays and each window's scale: the one writer of the windows' scale cells.
    displays: Displays,
    /// The settings the app reads: `ui.zoom` is the app's zoom. Read only: a change goes to the hub.
    settings: Settings,
    /// What changed in the settings since the last [`App::poll_settings`].
    changes: Receiver<skipan::Changed>,
    /// The commands the app runs for a key or the palette.
    registry: bod::Registry,
    /// The fonts of the `font.*` settings: a change of one is a new generation.
    fonts: stafr::Fonts,
    /// The notices the editor says (the settings that are not saved).
    notices: Arc<Notices>,
    /// What the hub link's tasks post, read by [`App::poll_hub`].
    inbox: Inbox<Msg>,
    /// The open project (none until one is opened); `open_path` is its one writer.
    project: Option<Project>,
    /// The recent projects: it is their one writer.
    recent: Recent,
    /// The hub link, when there is one (an app made with [`App::new`] has none).
    link: Option<Link>,
    /// What asks the user a question (`index.delete`); none until the UI has a way to ask ([`App::set_ask`]).
    ask: Option<spurn::Ask>,
    /// The task that reads the open project's index; `open_path` replaces it.
    _index: Index,
    /// The UI's one engine: the models below are its cells and lists, and `App` is their one writer.
    engine: Engine,
    /// The open project's index as the hub last said it (a cell: the one store; `poll_hub` is its one writer).
    held: index::Held,
    /// The hub link's state (a cell; `poll_hub` is its one writer).
    hub_state: models::hub::Link,
    /// The window of the notices that the chrome shows (`tidindi::Notices` stays the one store).
    rows: models::notices::Rows,
    /// The workbench's models (their one writer is the app's intents).
    workbench: models::workbench::Models,
    /// What tells the UI thread that the hub link's state changed.
    _hub_watch: Option<saman::Task<()>>,
    /// The theme of the `ui.theme` setting: `poll_settings` applies a change.
    theme: ThemeSwitch,
    /// The shaped lines of the windows' text (the title).
    lines: stafr::LineCache,
}

/// The engine and the handles of the UI's models: what a document or a test reads through ([`App::models`]).
pub struct Models<'a> {
    pub engine: &'a mut Engine,
    pub workbench: models::workbench::Models,
    pub rows: models::notices::Rows,
    pub hub: models::hub::Link,
    pub index: index::Held,
}

/// How many shaped lines the windows' text keeps.
const LINES: usize = 256;

impl App {
    /// An app with no hub and no settings file: the shipped defaults, and every change in memory.
    pub fn new() -> villa::Result<App> {
        let notices = Arc::new(Notices::new());
        let (inbox, _post) = inbox::inbox()?;
        App::with(
            Settings::in_memory(notices.clone())?,
            notices,
            inbox,
            Recent::none(),
            None,
        )
    }

    /// An app that reads its settings from FILES and talks to the hub through the link that POOL runs: HUB is opened by
    /// the caller (it does not wait for the hub), POST is the sending end of the inbox the app is given.
    pub fn open(
        files: &settings::Files,
        hub: erindi::Hub,
        pool: saman::Handle,
    ) -> villa::Result<App> {
        let notices = Arc::new(Notices::new());
        let (inbox, post) = inbox::inbox()?;
        let link = Link::new(hub, pool, post);
        App::with(
            Settings::open(files, link.clone(), notices.clone())?,
            notices,
            inbox,
            Recent::at(files.recent.clone()),
            Some(link),
        )
    }

    fn with(
        settings: Settings,
        notices: Arc<Notices>,
        inbox: Inbox<Msg>,
        recent: Recent,
        link: Option<Link>,
    ) -> villa::Result<App> {
        let fonts = stafr::Fonts::open(&fonts::read(settings.skipan())?)?;
        let changes = settings.skipan().watch();
        let theme = ThemeSwitch::new(settings.shared(), mot::Theme::builtin())?;
        if let Ok(asked) = settings.skipan().get::<String>(THEME_KEY)
            && asked != theme.current().name()
        {
            tracing::warn!(
                "There is no theme called `{asked}`: the theme is {}.",
                theme.current().name()
            );
        }
        // the engine's work pool: the UI thread's own jobs (a file save, a filter) go here, never on the UI thread
        let pool = Arc::new(saman::Executor::new(1)?);
        let mut engine = Engine::new(pool, Arc::new(crate::displays::Clock));
        let held = index::Held::new(&mut engine);
        let hub_state = models::hub::Link::new(
            &mut engine,
            // an app with no link has no hub to wait for: its link is closed
            link.as_ref().map_or(
                erindi::State::Closed {
                    why: erindi::CloseReason::ByUser,
                },
                |l| l.hub().state(),
            ),
        );
        let rows = models::notices::Rows::new(&mut engine);
        let workbench = models::workbench::Models::new(&mut engine);
        let _hub_watch = link.as_ref().map(|l| {
            let (link, mut rx) = (l.clone(), l.hub().watch_state());
            l.pool().spawn("app:hub-state-watch", async move {
                while rx.changed().await.is_ok() {
                    link.tell(Msg::Hub);
                }
            })
        });
        Ok(App {
            engine,
            held,
            hub_state,
            rows,
            workbench,
            _hub_watch,
            windows: BTreeMap::new(),
            commits: 0,
            presented: false,
            displays: Displays::new()?,
            settings,
            changes,
            registry: bod::Registry::linked()?,
            fonts,
            notices,
            inbox,
            project: None,
            recent,
            link,
            ask: None,
            _index: Index::none(),
            theme,
            lines: stafr::LineCache::new(LINES),
        })
    }

    /// The way the app asks the user a question (the UI's modal, or a headless one that answers the default).
    pub fn set_ask(&mut self, ask: spurn::Ask) {
        self.ask = Some(ask);
    }

    /// The open project's index as the hub last said it, or why there is nothing to show: no project, a hub link that is
    /// not ready (its typed state), or a first read that has not come back.
    pub fn index_state(&self) -> Result<index::View, Missing> {
        if self.project.is_none() {
            return Err(Missing::NoProject);
        }
        if let Some(v) = self.held.get(&self.engine) {
            return Ok(v);
        }
        match self.link.as_ref().map(|l| l.hub().state()) {
            Some(s) if s.is_ready() => Err(Missing::NotRead),
            Some(s) => Err(Missing::Hub(s)),
            None => Err(Missing::NotRead),
        }
    }

    /// Run the index command ID (`index.pause`, `index.resume`, `index.stop`, `index.delete`) for the open project, as
    /// the user. It waits for nothing: the hub's answer shows as a change of the index's state.
    pub fn index_command(&mut self, id: &str) -> villa::Result<Changed> {
        let v = self
            .registry
            .run(id, serde_json::Value::Null, &mut bod::Cx::user())?;
        let verb = index::Verb::parse(&v)?;
        let root = self
            .project
            .as_ref()
            .ok_or_else(|| {
                villa::Error::invalid("No project is open: there is no index to change.")
            })?
            .root()
            .to_string_lossy()
            .into_owned();
        let link = self.link.as_ref().ok_or_else(|| {
            villa::Error::unavailable("The editor has no hub link: the index cannot change.")
        })?;
        index::control(link, verb, root, self.ask.clone(), self.notices.clone());
        Ok(Changed::Nothing)
    }

    /// The open project, when one is open.
    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
    }

    /// The recent projects (read only: `open_path` is their one writer).
    pub fn recent(&self) -> villa::Result<Vec<std::path::PathBuf>> {
        self.recent.list()
    }

    /// The window's title: the open project's name.
    pub fn title(&self) -> String {
        self.project
            .as_ref()
            .map_or_else(|| UNTITLED.into(), Project::name)
    }

    /// Open PATH, a folder or a file (a file opens its project). It reads the file system only: it never waits for the
    /// hub. The root is the newest recent project, and every window shows the new project.
    pub fn open_path(&mut self, path: &Path) -> villa::Result<Changed> {
        let project = Project::open(path)?;
        self.recent.remember(project.root())?;
        // the index of the project before it ends with it; the new one reads once and then follows the bus
        self.held.clear(&mut self.engine);
        self._index = match &self.link {
            Some(link) => Index::open(link, project.root().to_string_lossy().into_owned()),
            None => Index::none(),
        };
        self.project = Some(project);
        Ok(self.all_dirty())
    }

    /// Run the opening command ID (`project.open`, `project.open-recent`, `file.open`) with ARGS, as the user.
    pub fn open_command(&mut self, id: &str, args: serde_json::Value) -> villa::Result<Changed> {
        let v = self.registry.run(id, args, &mut bod::Cx::user())?;
        match Open::parse(&v)? {
            Open::Path(p) => self.open_path(&p),
            Open::Recent(i) => {
                let list = self.recent.list()?;
                let root = list.get(i).ok_or_else(|| {
                    villa::Error::not_found(format!("There is no recent project at {i}."))
                })?;
                self.open_path(root)
            }
        }
    }

    /// Every window needs a frame.
    fn all_dirty(&mut self) -> Changed {
        for w in self.windows.values_mut() {
            w.dirty = true;
        }
        if self.windows.is_empty() {
            Changed::Nothing
        } else {
            Changed::Redraw
        }
    }

    /// Offer one restart notice when the hub's version differs from OWN (the editor's commit), whenever the link is ready.
    /// An app with no hub link has nothing to watch.
    pub fn watch_hub_version(&self, own: Option<&str>) {
        if let Some(link) = &self.link {
            crate::install::watch_version(link, self.notices.clone(), own.map(str::to_owned));
        }
    }

    /// The notices the editor has said.
    pub fn notices(&self) -> &Arc<Notices> {
        &self.notices
    }

    /// The UI's one engine and the handles of its models, for a document to read (the writers stay in the app).
    pub fn models(&mut self) -> Models<'_> {
        Models {
            engine: &mut self.engine,
            workbench: self.workbench,
            rows: self.rows,
            hub: self.hub_state,
            index: self.held,
        }
    }

    /// Turns readable while the hub link has something for the UI thread.
    pub fn inbox_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.inbox.wake_fd()
    }

    /// Take what the hub link posted (never waits): the settings it read again show at once.
    pub fn poll_hub(&mut self) -> villa::Result<Changed> {
        // a settings message only says to read them again (the settings' own watch says what changed); an index message
        // carries a read, and this is the one place that decides which read is the newer one
        let told = self.inbox.take();
        let settings = self.poll_settings()?;
        let mut shown = false;
        for m in told {
            match m {
                Msg::Settings => {}
                Msg::Index(read) => {
                    // a read of a project that is closed now is dropped
                    let open = self.project.as_ref().map(|p| p.root().to_string_lossy());
                    if open.as_deref() == Some(read.root.as_str()) {
                        shown |= self.held.accept(&mut self.engine, *read);
                    }
                }
                Msg::Hub => {
                    if let Some(l) = &self.link {
                        shown |= self.hub_state.set(&mut self.engine, l.hub().state());
                    }
                }
            }
        }
        // the index's and the hub's state show in the status bar: its window draws again
        if shown && self.all_dirty() == Changed::Redraw {
            return Ok(Changed::Redraw);
        }
        Ok(settings)
    }

    /// The fonts (read only: `poll_settings` is their one writer).
    pub fn fonts(&self) -> &stafr::Fonts {
        &self.fonts
    }

    /// The displays and the windows' scales (read only: the app's `step` is their one writer).
    pub fn displays(&self) -> &Displays {
        &self.displays
    }

    /// The settings (`ui.zoom`), to read. The app writes no settings file: a change is [`Settings::change`].
    pub fn settings(&self) -> &skipan::Settings {
        self.settings.skipan()
    }

    /// Window ID's size in device pixels, at the scale of its display.
    pub fn size_px(&self, id: u64) -> Option<(i32, i32)> {
        let w = self.windows.get(&id)?;
        Some(w.size_px(self.displays.scale(id).map_or(1.0, |s| s.output)))
    }

    /// Mark the windows whose scale changed as needing a frame.
    fn scaled(&mut self, changes: &[ScaleChange]) -> Changed {
        let mut out = Changed::Nothing;
        for c in changes {
            if let Some(w) = self.windows.get_mut(&c.window) {
                trace(Trace::Scaled);
                w.dirty = true;
                out = Changed::Redraw;
            }
        }
        out
    }

    /// Run the zoom command CMD (`zoom.pane-in`, …) for WINDOW. The app level is the setting `ui.zoom`: the command
    /// changes it through the settings (to the hub, which writes it, or in memory with no hub), and the watch applies it,
    /// so the setting stays the one owner.
    pub fn command(&mut self, window: u64, cmd: &str) -> villa::Result<Changed> {
        let a = zoom::run(&self.registry, cmd)?;
        if a.level == Level::App {
            let cur: f64 = self.settings.skipan().get(SETTING)?;
            let new = f64::from(a.next(cur as f32));
            return match self.settings.change(SETTING, serde_json::json!(new))? {
                // the hub writes it and announces it: it shows when the bus says so
                Applied::Sent => Ok(Changed::Nothing),
                Applied::InMemory => self.poll_settings(),
            };
        }
        let changes = self.displays.zoom(window, a);
        Ok(self.scaled(&changes))
    }

    /// Take the settings' changes: a new `ui.zoom` is every window's new app zoom, with one layout.
    pub fn poll_settings(&mut self) -> villa::Result<Changed> {
        let (mut zoomed, mut font_changed) = (false, false);
        for c in self.changes.try_iter() {
            zoomed |= c.key == SETTING;
            font_changed |=
                c.key.starts_with(fonts::PREFIX) || c.key.starts_with(fonts::TEXT_PREFIX);
        }
        let mut out = Changed::Nothing;
        if zoomed {
            let z: f64 = self.settings.skipan().get(SETTING)?;
            let changes = self.displays.set_app_zoom(z as f32);
            out = self.scaled(&changes);
        }
        if font_changed {
            // other fonts are a new generation: every window lays out and draws again
            let before = self.fonts.generation();
            if self.fonts.apply(&fonts::read(self.settings.skipan())?) != before {
                for w in self.windows.values_mut() {
                    w.dirty = true;
                }
                out = Changed::Redraw;
            }
        }
        // a new theme draws every window again at once; a name that is no theme keeps the current one
        match self.theme.poll() {
            Ok(true) if self.all_dirty() == Changed::Redraw => out = Changed::Redraw,
            Ok(_) => {}
            Err(e) => tracing::warn!("ui.theme: {e}"),
        }
        Ok(out)
    }

    /// The theme the windows draw in (read only: `poll_settings` applies a change).
    pub fn theme(&self) -> &mot::Theme {
        self.theme.current()
    }

    /// Window `id` was made, `size` logical pixels (until the compositor says otherwise) at scale `scale120`; it draws
    /// at its first configure.
    pub fn add_window(&mut self, id: u64, size: (i32, i32), scale120: u32) {
        self.displays.add_window(id, scale120);
        self.windows.insert(
            id,
            Win {
                size,
                ack: None,
                suspended: false,
                dirty: false,
                in_flight: false,
                configured: false,
                drawn: None,
            },
        );
    }

    pub fn window(&self, id: u64) -> Option<&Win> {
        self.windows.get(&id)
    }

    /// Take one event. No I/O, no waits.
    pub fn step(&mut self, ev: Record) -> villa::Result<Changed> {
        if matches!(ev.event, ShellEvent::Disconnected) {
            return Ok(Changed::Quit);
        }
        // outputs are no window's: the displays hear every record
        let changes = self.displays.on_event(&ev);
        let scaled = self.scaled(&changes);
        let Some(w) = self.windows.get_mut(&ev.window) else {
            return Ok(scaled);
        };
        let redraw = match ev.event {
            ShellEvent::Configure(c) => {
                if c.w > 0 && c.h > 0 {
                    w.size = (c.w, c.h);
                }
                // a configure is acked by the frame drawn for it
                w.ack = Some(c.serial);
                w.configured = true;
                w.suspended = c.states & NHSHELL_STATE_SUSPENDED != 0;
                w.dirty = true;
                true
            }
            ShellEvent::FrameDone(_) => {
                w.in_flight = false;
                if !self.presented {
                    self.presented = true;
                    trace(Trace::FirstPresented);
                }
                w.dirty
            }
            ShellEvent::Close => {
                self.windows.remove(&ev.window);
                return Ok(if self.windows.is_empty() {
                    Changed::Quit
                } else {
                    scaled
                });
            }
            _ => false,
        };
        Ok(if redraw || scaled == Changed::Redraw {
            Changed::Redraw
        } else {
            Changed::Nothing
        })
    }

    /// The next window's frame, when a window changed, is configured and shown, and is not waiting for its last frame;
    /// `None`: nothing to draw. The root layer carries the window's scene ([`draw::window_scene`], the one `drgnx scene`
    /// draws) and, as damage, what differs from its last frame's scene. A change that draws the same scene is no frame,
    /// unless a configure waits for its ack.
    pub fn commit(&mut self) -> Option<Frame> {
        // a notice posted since the last frame (from any thread) shows in this one
        if self.rows.sync(&mut self.engine, &self.notices) {
            self.all_dirty();
        }
        let ready: Vec<u64> = self
            .windows
            .iter()
            .filter(|(_, w)| w.dirty && w.configured && !w.suspended && !w.in_flight)
            .map(|(&id, _)| id)
            .collect();
        ready.into_iter().find_map(|id| self.draw(id))
    }

    /// Window ID's frame, when its scene changed (or a configure waits for its ack).
    fn draw(&mut self, id: u64) -> Option<Frame> {
        let scale = self.displays.scale(id).unwrap_or_default();
        let title = self.title();
        let w = self.windows.get_mut(&id)?;
        w.dirty = false;
        let size = w.size_px(scale.output);
        let (theme, fonts, lines) = (self.theme.current(), &self.fonts, &mut self.lines);
        let scene = match glitnir::atlas::with_shared(|a| {
            draw::window_scene(size, &title, theme, &scale, fonts, lines, a)
        }) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("window {id} could not be drawn: {e}");
                return None;
            }
        };
        let full = Rect::new(Px(0), Px(0), Px(size.0), Px(size.1));
        let damage = draw::damage(w.drawn.as_deref(), &scene, full);
        if damage.is_empty() && w.ack.is_none() {
            return None;
        }
        w.drawn = Some(Arc::clone(&scene));
        w.in_flight = true;
        self.commits += 1;
        if self.commits == 1 {
            trace(Trace::FirstCommit);
        }
        Some(Frame {
            window: id,
            scale_gen: self.displays.generation(id),
            layers: vec![LayerCommit {
                id: ROOT,
                kind: LayerKind::Root,
                scene: Some(scene),
                damage,
                props: LayerProps::default(),
            }],
        })
    }

    /// Window `id`'s frame could not be shown (no buffer free): it is drawn again at the next chance, all of it (the
    /// compositor never saw that frame's damage).
    pub fn uncommitted(&mut self, id: u64) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.dirty = true;
            w.in_flight = false;
            w.drawn = None;
        }
    }

    /// The configure the next frame of window `id` acks, taken.
    pub fn take_ack(&mut self, id: u64) -> Option<u32> {
        self.windows.get_mut(&id).and_then(|w| w.ack.take())
    }
}
