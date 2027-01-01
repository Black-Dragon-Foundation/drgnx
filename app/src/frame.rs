//! The UI thread's state and its frames: events change the state ([`App::step`]), and a window whose state changed
//! gets one frame ([`App::commit`]) once the compositor has shown its last one. No I/O and no waits here: the run loop
//! (`run.rs`) feeds the events and presents the frames.

use crate::background::Background;
use crate::chrome::{ChromeDocs, Mode};
use crate::clipboard::owner::{Act, Pieces};
use crate::displays::{Displays, ScaleChange};
use crate::fonts;
use crate::inbox::{self, Inbox, Post};
use crate::index::{self, Missing};
use crate::keys::{Composing, Input};
use crate::link::{Link, Msg};
use crate::menus::{Ask, Why};
use crate::models;
use crate::project::{Open, OpenProjects, Project, Recent, Wanted};
use crate::restore::Comes;
use crate::settings::{self, Applied, Settings};
use crate::trace::{Trace, trace};
use crate::zoom::{self, SETTING};
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerKind};
use kvardi::{DevicePos, Level, Lp, Px, Scale};
use mynd::WindowFrame;
use skel::event::{
    NHSHELL_BUTTON_PRESSED, NHSHELL_BUTTON_RELEASED, NHSHELL_STATE_ACTIVATED,
    NHSHELL_STATE_FULLSCREEN, NHSHELL_STATE_MAXIMIZED, NHSHELL_STATE_SUSPENDED, Record, ShellEvent,
};

/// The evdev code of the primary button.
const BTN_LEFT: u32 = 0x110;
/// The evdev code of the secondary button.
const BTN_RIGHT: u32 = 0x111;
/// The evdev code of the middle button.
const BTN_MIDDLE: u32 = 0x112;

/// How long the engine's own frame may take before a frame draws what it has (it always does at least one root).
const FRAME_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);
use skipan::{THEME_KEY, ThemeSwitch};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use tafl::Engine;
use tidindi::Notices;
/// The title of a window with no project open.
pub const UNTITLED: &str = "drgnx";
/// The settings of wrapped lines (defined by the shipped settings file).
const WRAP_ALL: &str = "editor.wrap";
const WRAP_LANGUAGES: &str = "editor.wrap-languages";

/// What an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// Nothing that shows.
    Nothing,
    /// A window needs a new frame: it was marked ([`Marked`]).
    Redraw(Marked),
    /// The last window closed, or the display went: the editor ends.
    Quit,
    /// A click on a window button: the run loop asks the shell ([`App::take_shell_acts`] has them).
    Shell,
}

/// The proof that a window was marked for a frame: only this module makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marked(());

impl Changed {
    /// Whether a window needs a new frame.
    pub fn redraws(self) -> bool {
        matches!(self, Changed::Redraw(_))
    }
}

/// Where a window's last frame is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flight {
    /// Done with: the window may draw.
    Free,
    /// Handed to the raster, not committed yet.
    Composing,
    /// Committed; its frame callback has not come.
    Shown,
}

/// One window as the UI thread knows it.
#[derive(Debug)]
pub struct Win {
    /// Its size in logical pixels.
    pub size: (i32, i32),
    /// Its size when it was not maximised or full screen last.
    pub(crate) plain: (i32, i32),
    /// The configure the next frame acks.
    pub ack: Option<u32>,
    /// The configure that the frame drawn last answers, until its picture is presented ([`App::take_ack`]).
    pub drawn_ack: Option<u32>,
    /// Hidden (minimised, or the compositor suspended it): no frame until it shows again.
    pub suspended: bool,
    /// What it shows changed since its last frame.
    pub dirty: bool,
    /// Where its last frame is: it draws the next one only when it is [`Flight::Free`].
    pub flight: Flight,
    /// How many of its frames were given to the compositor: what an ask says only after one of them was shown counts
    /// from here ([`App::unsaid`]).
    pub commits: u64,
    /// The compositor configured it: it may draw.
    pub configured: bool,
    /// What the compositor says it is (`NHSHELL_STATE_*`): maximised, full screen, tiled at an edge.
    pub states: u32,
    /// When it last got the keyboard, against the other windows: the larger, the later; 0: never.
    pub(crate) had_keyboard: u64,
    /// The title that the desktop has for it ([`App::sync_titles`] is its writer).
    pub(crate) title: String,
    /// The start page's recent folders in the frame that was given to the compositor last, and in the frame that is on
    /// the screen: a number opens only what a shown frame has at that place.
    pub(crate) recent_drawn: Vec<std::path::PathBuf>,
    pub(crate) recent_seen: Vec<std::path::PathBuf>,
    /// The question of an agent in the same two frames: an answer is only for the one that is on the screen.
    pub(crate) ask_drawn: Option<crate::agents::AskKey>,
    pub(crate) ask_seen: Option<crate::agents::AskKey>,
    /// When the screen first showed that question: a key right after that answers nothing.
    pub(crate) ask_seen_at: Option<stund::Instant>,
    /// The number of what the reviews showed in the same two frames ([`crate::review`]).
    pub(crate) review_drawn: u64,
    pub(crate) review_seen: u64,
}

impl Win {
    /// The screen has the drawn frame: the question of the card in it is seen from now on.
    pub(crate) fn ask_shows(&mut self) {
        if self.ask_seen != self.ask_drawn {
            self.ask_seen.clone_from(&self.ask_drawn);
            self.ask_seen_at = Some(stund::Instant::now());
        }
    }

    /// The compositor says it is maximised.
    pub fn maximised(&self) -> bool {
        self.states & NHSHELL_STATE_MAXIMIZED != 0
    }

    /// Its size in device pixels at its output scale OUTPUT, the one that the compositor prefers for it (the window's
    /// zoom changes the layout, not the buffer).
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
    pub(crate) windows: BTreeMap<u64, Win>,
    /// Frames committed since the start.
    pub commits: u64,
    /// A picture was given to the compositor ([`App::committed`] is its writer).
    given: bool,
    /// The next frame fails after its layers are made: no input makes a frame fail, so a test asks for it.
    #[cfg(test)]
    fail_next: bool,
    /// The first frame was shown.
    pub presented: bool,
    /// The displays and each window's scale: the one writer of the windows' scale cells.
    pub(crate) displays: Displays,
    /// The settings the app reads: `ui.zoom` is the app's zoom. Read only: a change goes to the hub.
    pub(crate) settings: Settings,
    /// What changed in the settings since the last [`App::poll_settings`].
    changes: Receiver<skipan::Changed>,
    /// The commands the app runs for a key or the palette.
    pub(crate) registry: bod::Registry,
    /// The fonts of the `font.*` settings: a change of one is a new generation.
    pub(crate) fonts: stafr::Fonts,
    /// The notices the editor says (the settings that are not saved).
    pub(crate) notices: Arc<Notices>,
    /// What the hub link's tasks post, read by [`App::poll_hub`].
    inbox: Inbox<Msg>,
    /// The open projects (none until one is opened); `opened` is their one writer.
    pub(crate) open_projects: OpenProjects,
    /// The recent projects: it is their one writer. Its writes run on the work pool.
    pub(crate) recent: Arc<Recent>,
    /// The UI thread's file IO: jobs on the engine's work pool, never a wait here.
    pub(crate) io: Background,
    /// The sending end of the inbox, for the jobs the app starts itself.
    pub(crate) post: Post<Msg>,
    /// The render plan's cost model, once read or calibrated: [`App::take_cost_model`] hands it on.
    model: Option<glitnir::plan::CostModel>,
    /// A drag in progress ([`App::pointer_press`] makes it, [`App::pointer_release`] ends it).
    pub(crate) active_drag: Option<crate::drag::Active>,
    /// The last press on a file's text or on the title row in each window ([`crate::drag`]).
    pub(crate) presses: BTreeMap<u64, crate::drag::Press>,
    /// What is held for each project that a window shows: its index and its branch (`app/src/project_state.rs`).
    pub(crate) states: crate::project_state::ProjectStates,
    /// The hub link, when there is one (an app made with [`App::new`] has none).
    pub(crate) link: Option<Link>,
    /// What asks the user a question (`index.delete`); none until the UI has a way to ask ([`App::set_ask`]).
    pub(crate) ask: Option<spurn::Ask>,
    /// The UI's one engine: the models below are its cells and lists, and `App` is their one writer.
    pub(crate) engine: Engine,
    /// The open project's index as the hub last said it (a cell: the one store; `poll_hub` is its one writer).
    pub(crate) held: index::Held,
    /// The hub link's state (a cell; `poll_hub` is its one writer).
    pub(crate) hub_state: models::hub::Link,
    /// The window of the notices that the chrome shows (`tidindi::Notices` stays the one store).
    pub(crate) rows: models::notices::Rows,
    /// The errors and warnings that a made state gives each status bar ([`App::made_counts`]); none: each window counts
    /// those of its project ([`App::problem_counts`]).
    pub(crate) made_counts: Option<(u64, u64)>,
    /// The file words that each window's status bar showed last: the room that a file that is read keeps.
    /// [`App::status_of`] is its writer.
    pub(crate) status_words: BTreeMap<u64, crate::nav::FileStatus>,
    /// The workbench's models (their one writer is the app's intents).
    pub(crate) workbench: models::workbench::Models,
    /// The chrome's view objects (title row, status bar, breadcrumb, dock headers): [`models::chrome::Chrome::sync`] writes.
    pub(crate) chrome: models::chrome::Chrome,
    /// Each window's view of the workbench (regions, widths, the centre's tree): [`models::view::Views::sync`] writes.
    pub(crate) views: models::view::Views,
    /// Each OS window's workbench window (the intents' target).
    pub(crate) wins: BTreeMap<u64, smidja::WinId>,
    /// The documents of the windows: the Luau parts and the frame (docs/guide/customising.md).
    pub(crate) docs: ChromeDocs,
    /// The agents that called the UI's agent API, in the order they first called: an agent's number is its place here
    /// (what tafl writes as the origin of its commands).
    pub(crate) agents: Vec<String>,
    /// The Luau line that built the block under the pointer (the hover link of show markup), as the last pointer move
    /// found it.
    pub(crate) hover: Option<mynd::Site>,
    /// Window actions that wait for the run loop (it owns the shell): closed, minimised, maximised.
    pub(crate) shell_acts: Vec<(u64, WindowAct)>,
    /// What tells the UI thread that the hub link's state changed.
    _hub_watch: Option<saman::Task<()>>,
    /// What tells it that a conversation of an agent went on.
    _talk_watch: Option<saman::Task<()>>,
    /// The task that follows the bus store `packs` ([`crate::packs`]).
    _packs_watch: Option<saman::Task<()>>,
    /// The open project's Explorer, and the task that follows the bus store `explorer` for it.
    pub(crate) explorers: std::collections::BTreeMap<u64, crate::explorer::Explorer>,
    /// What the Explorers' commands wrote and the app has not taken.
    pub(crate) explorer_raised: crate::explorer::Outbox,
    pub(crate) _explorer_watch: Option<saman::Task<()>>,
    /// The Source Control of each held project, by its root ([`crate::scm`]).
    pub(crate) scm: std::collections::BTreeMap<std::path::PathBuf, Box<crate::scm::Scm>>,
    /// The Run and Debug of each held project, by its root ([`crate::debug`]).
    pub(crate) debugger:
        std::collections::BTreeMap<std::path::PathBuf, Box<crate::debug::Debugger>>,
    /// The memory and machine code page of a debug session.
    pub(crate) debug_code: crate::debug::code::Pages,
    pub(crate) debug_consoles: crate::debug::console::Consoles,
    pub(crate) extensions: crate::extensions::Extensions,
    /// What the file commands asked of the app (preview, open, reveal, rename, copy, move), until the app takes them.
    pub(crate) file_intents: Vec<crate::explorer::Intent>,
    /// The open request of the desktop's file chooser ([`crate::chooser`]).
    pub(crate) chooser: crate::chooser::Chooser,
    /// The windows' open requests: [`crate::open`] writes them.
    pub(crate) opens: crate::open::Opens,
    /// The threads of the opens and the file reads.
    pub(crate) asks: crate::looks::Looks,
    /// What the editor knows of the language packs, for the question of the strip ([`crate::packs`]).
    pub(crate) offers: crate::packs::Offers,
    /// The tab size of each project that shows, as the hub said it.
    pub(crate) project_tabs: std::collections::HashMap<std::path::PathBuf, u32>,
    /// The start page's models: [`crate::start::Welcome::sync`] writes them.
    pub(crate) welcome: crate::start::Welcome,
    /// The palette's models, and the window it is open over: [`crate::palette::Models`] writes them.
    pub(crate) palette: crate::palette::Models,
    /// The list of projects, and the window it is open over: [`crate::projects`] writes it.
    pub(crate) projects: crate::projects::Models,
    /// The question of a folder that a terminal asked to open ([`crate::folder_ask`]).
    pub(crate) folders: crate::folder_ask::Models,
    /// Quick open's request and answer: [`crate::quick`] writes it.
    pub(crate) quick: crate::quick::Quick,
    /// The window that has the pointer, and where it is there: a wheel step says no place of its own, and the shape of
    /// the pointer is what is there ([`App::pointer_shape`]).
    pub(crate) pointer: Option<(u64, kvardi::WindowPos)>,
    /// The modifier keys that are held, as the shell said last: a press of the pointer says none of its own.
    pub(crate) mods: u32,
    /// The block the primary button went down on, and its window: a release elsewhere is no click.
    pub(crate) pressed: Option<(u64, Option<mynd::BlockId>)>,
    /// The embedder the hub last said, while the link is ready ([`crate::embedder`]); [`App::poll_hub_told`] is its one
    /// writer, and the start page's line is made from it.
    pub(crate) embedder: Option<runstav::methods::hub::EmbedderStatus>,
    /// The keymap the chords resolve through, of the profile [`App::key_profile`].
    pub(crate) keymap: lykill::Keymap,
    /// The name of the profile whose keys are on: [`App::use_profile`] writes it with the keymap.
    pub(crate) key_profile: &'static str,
    /// The values of the settings that were fixed numbers.
    pub(crate) fixed: crate::fixed::Fixed,
    /// Whether the desktop asks for less motion, as it said last ([`App::less_motion_told`] writes it).
    less_motion: bool,
    /// The keys and the input method's texts that the step took and the turn has not done yet, in their order.
    pub(crate) keys_in: Vec<(u64, Input)>,
    /// The first keys of a chord of two or more, and the window that got them: the next key ends it or goes on with it.
    pub(crate) chord: (u64, lykill::Session),
    /// Per window where an input method may compose: the field, and what the desktop was last told about it
    /// ([`App::sync_text_input`]).
    pub(crate) text_inputs: BTreeMap<u64, Composing>,
    /// The theme of the `ui.theme` setting: `poll_settings` applies a change.
    pub(crate) theme: ThemeSwitch,
    /// The shaped lines of the windows' text.
    pub(crate) lines: stafr::LineCache,
    /// The files the tabs show, and each tab's place (`app::pane`).
    pub(crate) panes: crate::pane::Panes,
    /// What the editor knows of texts that are not saved, beside the ones that are open (`app::unsaved`).
    pub(crate) unsaved: crate::unsaved::Unsaved,
    /// What the user was told of files that changed on disk (`app::strip`).
    pub(crate) changed: crate::strip::Told,
    /// Per window what its last key or command could not do; the next one takes it away ([`App::hush`]).
    pub(crate) said: BTreeMap<u64, String>,
    /// The view whose next typed letter says how far a cut goes (`edit.kill-to-letter`); any command ends the wait.
    pub(crate) zap: Option<mynd::Obj<mynd::view::ViewModel>>,
    /// The same wait in a one-line field.
    pub(crate) zap_field: Option<mynd::BlockId>,
    /// What still moves after a scroll's input, by window.
    pub(crate) motion: crate::motion::Motion,
    /// The history of files (`app::history`); none in a test with no state folder.
    pub(crate) history: Option<skra::history::History>,
    /// The texts that the open list of kept texts shows (`app::kept`).
    pub(crate) kept: crate::kept::Kept,
    /// The files whose journals wait for the hub's word what they may keep (`app::private`).
    pub(crate) private: crate::private::Private,
    /// The paste that is asked of the desktop in this turn, before the keys after it ([`App::turn`]).
    pub(crate) paste: Option<crate::paste::AskPaste>,
    /// The pastes whose text another program has not given yet (`app::paste`).
    pub(crate) pastes: crate::paste::Pastes,
    /// The paste that a key in a field asked for: the turn asks the desktop for the text.
    pub(crate) field_paste: Option<crate::paste::AskField>,
    /// The keys that wait for a paste before them (`app::held`).
    pub(crate) later: crate::held::Held,
    /// The look through a large file that runs (`app::matches`).
    pub(crate) matches: crate::matches::Matches,
    pub(crate) completion: crate::complete::Completion,
    /// The model of the AI text (`app::ai_model`).
    pub(crate) ai_model: crate::ai_model::AiModel,
    /// The questions about the code, their list and the problems (`code`).
    pub(crate) code: crate::code::Code,
    pub(crate) closed_colours: crate::closed_colours::ClosedColours,
    /// The cards of Find in file (`app::find`).
    pub(crate) finds: crate::find::Finds,
    /// The clipboard's pieces (`app::clipboard`).
    pub(crate) pieces: Pieces,
    /// The Clipboard views, and the text that each window works in (`app::clipboard::view`).
    pub(crate) clip: crate::clipboard::view::Views,
    /// How copies and kills reach the pieces, and what the next paste takes (`app::clipboard::copies`).
    pub(crate) copies: crate::clipboard::copies::Copies,
    /// The pages that delete a text (`app::forget`).
    pub(crate) forgets: crate::forget::Forgets,
    /// The pages of the rules of a project (`app::rules`).
    pub(crate) rules: crate::rules::Rules,
    pub(crate) setpages: crate::settings::view::Pages,
    pub(crate) work: crate::work::Work,
    pub(crate) cards: crate::cards::Cards,
    pub(crate) readings: crate::markdown::page::Readings,
    pub(crate) pictures: crate::markdown::pictures::Pictures,
    pub(crate) reviews: crate::review::Reviews,
    /// The History views (`app::history::view`).
    pub(crate) past: crate::history::view::Pasts,
    /// The Agents panel of each window, and the hub's agents that they all show (`app::agents`).
    pub(crate) team: crate::agents::Team,
    /// The menu that is open: [`crate::menus`] writes it.
    pub(crate) menus: crate::menus::Menus,
    /// The pages of the guide that tabs show (`app::guide`).
    pub(crate) guides: crate::guide::Guides,
    /// What other starts of the editor asked of this one (`app::single`).
    pub(crate) calls: crate::single::Calls,
    /// How the editor opens as it was left (`app::restore`).
    pub(crate) restore: crate::restore::Restore,
    /// The modes of the tiles (`app::tiles`).
    pub(crate) tiles: crate::tiles::Tiles,
    /// The terminals and their pages (`app::terminal`).
    pub(crate) terms: crate::terminal::Terms,
}

/// What a click on the window's own buttons, or a command that needs the shell, asks of the run loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowAct {
    Close,
    Minimise,
    /// Maximise (true) or restore (false).
    Maximise(bool),
    /// The desktop moves the window with the pointer, from the press that is held.
    Move,
    /// The desktop resizes the window with the pointer, at these edges (`NHSHELL_EDGE_*`).
    Resize(u32),
    /// The desktop's menu of the window, at this place of the window (its logical px).
    Menu {
        x: i32,
        y: i32,
    },
    /// Put this text, a path, on the clipboard.
    Copy(String),
    /// Put the text that the user selected in a file's view, or a piece, on the clipboard; a `secret` one with the mark that
    /// tells other programs not to keep it. A failure has the name of `edit.copy`.
    CopyText {
        text: Arc<str>,
        secret: bool,
    },
    /// The clipboard has nothing, if it has what this editor put there.
    Uncopy,
    /// The window comes to the front, with the token that the desktop gave another program for it.
    Activate(Option<String>),
    /// A second window on the same project.
    NewWindow,
    /// A second window, which then opens this folder.
    NewWindowOn(PathBuf),
    /// The desktop carries the held tab: it left this window ([`crate::tiles::drag`]).
    DragTab,
    /// This window takes the tab that is carried over it.
    DragAccept,
    /// The drop of the carried tab is done; false: nothing took it.
    DragFinish(bool),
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

/// The app's list of notices: a notice of any thread wakes the UI thread through POST.
fn waking_notices(post: &Post<Msg>) -> Arc<Notices> {
    let post = post.clone();
    Arc::new(Notices::waking(move || post.send(Msg::Notice)))
}

impl App {
    /// An app with no hub and no settings file: the shipped defaults, and every change in memory.
    pub fn new(b: &saman::Blocking) -> villa::Result<App> {
        let (inbox, post) = inbox::inbox()?;
        let notices = waking_notices(&post);
        App::with(
            b,
            Settings::in_memory(notices.clone())?,
            notices,
            (inbox, post),
            Recent::none(),
            None,
            None,
        )
    }

    /// [`App::new`] with a link to HUB, which POOL runs: the editor whose hub is not there, for a scene that must say the
    /// same about the hub as the live window does.
    pub fn with_hub(
        b: &saman::Blocking,
        hub: erindi::Hub,
        pool: saman::Handle,
    ) -> villa::Result<App> {
        let (inbox, post) = inbox::inbox()?;
        let notices = waking_notices(&post);
        let link = Link::new(hub, pool, post.clone());
        App::with(
            b,
            Settings::in_memory(notices.clone())?,
            notices,
            (inbox, post),
            Recent::none(),
            Some(link),
            None,
        )
    }

    /// The hub link's state now (none: the app has no link).
    pub fn hub_state(&self) -> Option<erindi::State> {
        self.link.as_ref().map(|l| l.hub().state())
    }

    /// An app that reads its settings from FILES and talks to the hub through the link that POOL runs: HUB is opened by
    /// the caller (it does not wait for the hub), POST is the sending end of the inbox the app is given.
    pub fn open(
        b: &saman::Blocking,
        files: &settings::Files,
        hub: erindi::Hub,
        pool: saman::Handle,
    ) -> villa::Result<App> {
        let (inbox, post) = inbox::inbox()?;
        let notices = waking_notices(&post);
        let link = Link::new(hub, pool, post.clone());
        let mut app = App::with(
            b,
            Settings::open(b, files, link.clone(), notices.clone())?,
            notices,
            (inbox, post),
            Recent::at(files.recent.clone()),
            Some(link),
            files.pieces.clone(),
        )?;
        app.keep_texts_in(&files.streams);
        app.forgets.backups.clone_from(&files.backups);
        // the pieces and the history are in one folder of the state
        if let Some(dir) = files.pieces.as_deref().and_then(std::path::Path::parent) {
            app.keep_history(b, dir, &files.streams)?;
        }
        Ok(app)
    }

    fn with(
        b: &saman::Blocking,
        settings: Settings,
        notices: Arc<Notices>,
        (inbox, post): (Inbox<Msg>, Post<Msg>),
        recent: Recent,
        link: Option<Link>,
        pieces: Option<PathBuf>,
    ) -> villa::Result<App> {
        // the watch comes before the first read, so that no change falls between them
        let changes = settings.skipan().watch();
        let fonts = stafr::Fonts::open(&fonts::read(settings.skipan())?)?;
        #[cfg(test)]
        crate::order::reached(crate::order::Point::FontsRead, b);
        // the saved zoom counts from the first layout of the first window
        let mut displays = Displays::new()?;
        displays.set_app_zoom(settings.skipan().get::<f64>(SETTING)? as f32);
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
        let fixed = crate::fixed::read(settings.skipan())?;
        let io = Background::new(pool.clone(), notices.clone());
        let clock = Arc::new(crate::displays::UiClock(pool.handle()));
        let mut engine = Engine::new(pool, clock);
        let held = index::Held::new(&mut engine);
        let mut welcome = crate::start::Welcome::new(&mut engine);
        welcome.set_home(stig::Env::process().home().map(PathBuf::from));
        // the start page lists the recent projects the file holds now; a list that cannot be read is an empty page
        let roots = recent.list(b).unwrap_or_else(|e| {
            tracing::warn!("the recent projects were not read: {e}");
            Vec::new()
        });
        // which folders are gone is looked at off the UI thread (`check_recent`); until then none is
        let gone = vec![false; roots.len()];
        welcome.set_recent(roots, gone);
        // the receiver comes before the first read and is the one the watch task waits on, so that no change falls between
        // them, and the state that is read here is not told again
        let mut states = link.as_ref().map(|l| l.hub().watch_state());
        let first = states.as_mut().map_or(
            // an app with no link has no hub to wait for: its link is closed
            erindi::State::Closed {
                why: erindi::CloseReason::ByUser,
            },
            |rx| rx.borrow_and_update().clone(),
        );
        let ready = first.is_ready();
        let hub_state = models::hub::Link::new(&mut engine, first);
        let rows = models::notices::Rows::new(&mut engine);
        let workbench = models::workbench::Models::new(&mut engine);
        let chrome = models::chrome::Chrome::new(&mut engine);
        // the shipped parts only, until the run loop gives the overrides' folder (`App::start_chrome`)
        let mut docs = ChromeDocs::new(b, &mut engine, Mode::Shipped, notices.clone())?;
        // this run's own writer: its edits' numbers are no other process's
        docs.documents()
            .set_user_writer(skra::WriterId::new_run(b)?);
        docs.documents()
            .set_disk_writer(skra::WriterId::new_run(b)?);
        // a save that finished wakes the loop, so the next frame lands it without other input
        let saved = post.clone();
        docs.documents()
            .on_save_done(move || saved.send(Msg::Saved));
        let palette = crate::palette::Models::new(&mut engine);
        let projects = crate::projects::Models::new(&mut engine);
        let folders = crate::folder_ask::Models::new(&mut engine);
        let menus = crate::menus::Menus::new(&mut engine);
        crate::workbench::install_documents(
            docs.documents(),
            &welcome,
            &palette,
            &projects,
            &folders,
            &menus,
        );
        #[cfg(test)]
        crate::order::reached(crate::order::Point::LinkRead, b);
        let _hub_watch = link.as_ref().zip(states).map(|(l, mut rx)| {
            let link = l.clone();
            l.pool().spawn("app:hub-state-watch", async move {
                while rx.changed().await.is_ok() {
                    link.tell(Msg::Hub);
                }
            })
        });
        let _talk_watch = link.as_ref().and_then(crate::agents::follow_talks);
        let _packs_watch = link.as_ref().map(crate::packs::follow);
        // a link that was ready at the first read gets no message for it: the embedder is read now. One that is ready since
        // then gets its message, which reads the embedder (`App::poll_hub_told`)
        if let Some(l) = link.as_ref().filter(|_| ready) {
            crate::embedder::read(l);
        }
        let pieces = Pieces::start(
            b,
            pieces,
            crate::clipboard::owner::limits(settings.skipan())?,
            post.clone(),
        )?;
        let mut app = App {
            engine,
            held,
            hub_state,
            rows,
            made_counts: None,
            status_words: BTreeMap::new(),
            workbench,
            chrome,
            views: models::view::Views::default(),
            wins: BTreeMap::new(),
            docs,
            agents: Vec::new(),
            hover: None,
            shell_acts: Vec::new(),
            _hub_watch,
            _talk_watch,
            _packs_watch,
            explorers: Default::default(),
            explorer_raised: Default::default(),
            scm: Default::default(),
            debugger: Default::default(),
            debug_code: Default::default(),
            debug_consoles: Default::default(),
            extensions: Default::default(),
            _explorer_watch: None,
            file_intents: Vec::new(),
            chooser: crate::chooser::Chooser::default(),
            opens: Default::default(),
            asks: Default::default(),
            offers: Default::default(),
            project_tabs: Default::default(),
            welcome,
            palette,
            projects,
            folders,
            quick: Default::default(),
            pointer: None,
            mods: 0,
            pressed: None,
            embedder: None,
            keymap: crate::keys::default_keymap(),
            key_profile: crate::keys::DEFAULT_PROFILE,
            keys_in: Vec::new(),
            chord: (0, lykill::Session::new(fixed.chord_wait)),
            fixed,
            less_motion: false,
            text_inputs: BTreeMap::new(),
            windows: BTreeMap::new(),
            commits: 0,
            given: false,
            #[cfg(test)]
            fail_next: false,
            presented: false,
            displays,
            settings,
            changes,
            registry: bod::Registry::linked()?,
            fonts,
            notices,
            inbox,
            open_projects: OpenProjects::default(),
            recent: Arc::new(recent),
            io,
            post,
            model: None,
            active_drag: None,
            presses: BTreeMap::new(),
            states: Default::default(),
            link,
            ask: None,
            theme,
            lines: stafr::LineCache::new(LINES),
            panes: crate::pane::Panes::new(),
            unsaved: Default::default(),
            said: Default::default(),
            zap: None,
            zap_field: None,
            motion: crate::motion::Motion::default(),
            history: None,
            changed: Default::default(),
            kept: Default::default(),
            private: Default::default(),
            paste: None,
            pastes: Default::default(),
            field_paste: None,
            later: Default::default(),
            matches: Default::default(),
            completion: Default::default(),
            ai_model: Default::default(),
            code: Default::default(),
            closed_colours: Default::default(),
            finds: Default::default(),
            pieces,
            clip: Default::default(),
            copies: Default::default(),
            forgets: Default::default(),
            rules: Default::default(),
            setpages: Default::default(),
            work: Default::default(),
            cards: Default::default(),
            readings: Default::default(),
            pictures: Default::default(),
            reviews: Default::default(),
            past: Default::default(),
            team: Default::default(),
            menus,
            guides: Default::default(),
            calls: Default::default(),
            restore: Default::default(),
            tiles: Default::default(),
            terms: Default::default(),
        };
        app.give_rules();
        app.recent.keep(app.fixed.recent_projects);
        app.rows.limit(
            &mut app.engine,
            app.fixed.notices_listed,
            app.fixed.notices_shown,
        );
        app.take_limits();
        app.check_recent();
        app.take_key_setting()?;
        app.take_wrap_setting()?;
        Ok(app)
    }

    /// The way the app asks the user a question (the UI's modal, or a headless one that answers the default).
    pub fn set_ask(&mut self, ask: spurn::Ask) {
        self.ask = Some(ask);
    }

    /// The index of the project of window OS as the hub last said it, or why there is nothing to show: no project, a hub
    /// link that is not ready (its typed state), or a first read that has not come back.
    pub fn index_state(&self, os: u64) -> Result<index::View, Missing> {
        if self.project_at(os).is_none() {
            return Err(Missing::NoProject);
        }
        if let Some(v) = self.index_at(os).get(&self.engine) {
            return Ok(v);
        }
        match self.link.as_ref().map(|l| l.hub().state()) {
            Some(s) if s.is_ready() => Err(Missing::NotRead),
            Some(s) => Err(Missing::Hub(s)),
            None => Err(Missing::NotRead),
        }
    }

    /// Run the index command ID (`index.pause`, `index.resume`, `index.stop`, `index.delete`) for the project of window
    /// OS, as the user. It waits for nothing: the hub's answer shows as a change of the index's state.
    pub fn index_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        let v = self
            .registry
            .run(id, serde_json::Value::Null, &mut bod::Cx::user())?;
        let verb = index::Verb::parse(&v)?;
        let root = self
            .project_at(os)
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
        self.open_projects.shown()
    }

    /// The recent projects, read from their file now (a test or a tool).
    pub fn recent(&self, b: &saman::Blocking) -> villa::Result<Vec<std::path::PathBuf>> {
        self.recent.list(b)
    }

    /// The title that a new window gets: the open project's name. [`App::sync_titles`] keeps it from then on.
    pub fn title(&self) -> String {
        self.root_here()
            .map_or_else(|| UNTITLED.into(), crate::restore::root_name)
    }

    /// Ask to open PATH, a folder or a file (a file opens its project), for window WINDOW. It reads no file: the file
    /// system is read off this thread, and the project opens when the answer comes ([`Msg::Opened`], taken by
    /// [`App::poll_hub`]). A newer request of the window ends an older one. A path that cannot be opened is a notice. It
    /// never waits for the hub.
    pub fn open_path(&mut self, window: u64, path: &Path) -> Changed {
        self.ask_open(window, "project.open", Wanted::Path(path.to_path_buf()))
    }

    /// [`App::open_path`] for a caller that may wait, with the project open when it returns: the editor's start, before
    /// its first window (the window's title is the project's, and a path that cannot be opened ends the start), and a
    /// test. Never in the run loop's turn.
    pub fn open_now(&mut self, b: &saman::Blocking, path: &Path) -> villa::Result<Changed> {
        let project = Project::open(b, path)?;
        Ok(self.opened(project))
    }

    /// PROJECT is open in every window, as it was there last, and its root is the newest recent project: the editor's
    /// start and a test. A window that asks for a project uses [`App::opened_as`].
    pub(crate) fn opened(&mut self, project: Project) -> Changed {
        self.opened_as(None, project, Comes::Asked);
        self.all_dirty()
    }

    /// Window ASKING (none: every window) has PROJECT open, which COMES so. The answer is the windows that show it from
    /// now on. One whose folder is not there is no newest recent project.
    pub(crate) fn opened_as(
        &mut self,
        asking: Option<u64>,
        project: Project,
        comes: Comes,
    ) -> Vec<u64> {
        let there = comes != Comes::Gone;
        // what those windows show for the project before goes away with it
        let (inside, shows) = self.change_places(asking, project.root(), comes);
        if there {
            // the list's file is read and written on the work pool: a failure is one notice
            // the page follows the file: each write tells what the file holds, in the writes' order
            let (recent, root) = (self.recent.clone(), project.root().to_path_buf());
            let post = self.post.clone();
            self.io.run("app:recent", move |b| {
                if let Some(roots) = recent.remember_canonical(b, &root)? {
                    post.send(Msg::Recent(roots));
                }
                Ok(())
            });
            // the start page lists the root first (the file's own rule, [`crate::start::after`])
            self.welcome
                .remember(project.root(), self.fixed.recent_projects);
        }
        self.end_pick();
        self.check_recent();
        self.open_projects.show_in(&shows, project);
        for (os, inside) in &inside {
            self.fill_window(*os, inside);
        }
        // the index of the project before it ends with it; the new one reads once and then follows the bus
        self.sync_project_states(there);
        self.open_explorer();
        self.open_agents(&shows);
        self.open_work();
        self.sync_chrome();
        self.all_dirty();
        shows
    }

    /// Take ROOT out of the recent list, off this thread; the page follows when the file is written ([`Msg::Forgot`]). Its
    /// remembered places go too.
    fn forget_recent(&mut self, root: std::path::PathBuf) -> Changed {
        self.forget_places_of(&root);
        let (recent, post) = (self.recent.clone(), self.post.clone());
        self.io.run("app:forget-recent", move |b| {
            let done = Arc::new(recent.forget(b, &root));
            post.send(Msg::Forgot { root, done });
            Ok(())
        });
        Changed::Nothing
    }

    /// Run the opening command ID (`project.open`, `project.open-recent`, `project.forget-recent`, `file.open`) with
    /// ARGS, as the user in window WINDOW. It reads and writes no file: what it asks for shows when its answer comes ([`App::poll_hub`]).
    pub fn open_command(
        &mut self,
        window: u64,
        id: &str,
        args: serde_json::Value,
    ) -> villa::Result<Changed> {
        let v = self.registry.run(id, args, &mut bod::Cx::user())?;
        Ok(match Open::parse(&v)? {
            Open::Path(p) => self.ask_open(window, id, Wanted::Path(p)),
            // the folder at that place now: the list moves when a folder opens, and the wait is for the folder
            Open::Recent(i) => {
                let wanted = match self.welcome.roots().get(i) {
                    Some(root) => Wanted::Path(root.clone()),
                    // a place that the page does not have: the file says what is there, or that nothing is
                    None => Wanted::Recent(i),
                };
                self.ask_open(window, id, wanted)
            }
            Open::Forget(root) => self.forget_recent(root),
        })
    }

    /// Start reading the render plan's cost model kept in STATE (or calibrating it, at the first start) on its own thread:
    /// the calibration measures on POOL, so it cannot run on one of the pool's workers. The model comes back as a
    /// message ([`App::take_cost_model`]); the first frame waits for none of it. The thread's handle is the caller's.
    pub fn start_render_model(
        &self,
        state: std::path::PathBuf,
        pool: Arc<saman::Executor>,
    ) -> villa::Result<std::thread::JoinHandle<()>> {
        let post = self.post.clone();
        saman::spawn_thread("app:render-model", move |b| {
            post.send(Msg::Model(Box::new(crate::render::cost_model(
                b, &state, &pool,
            ))));
        })
    }

    /// The cost model read or calibrated since the last call (never waits), for the render plan.
    pub fn take_cost_model(&mut self) -> Option<glitnir::plan::CostModel> {
        self.model.take()
    }

    /// Say the rolled-back update of the install under DATA, when there is one: the file is read on the work pool.
    pub fn say_last_update(&self, data: std::path::PathBuf) {
        let notices = self.notices.clone();
        self.io.run("app:last-update", move |b| {
            crate::install::say_last_update(b, &data, &notices);
            Ok(())
        });
    }

    /// Every window needs a frame.
    pub(crate) fn all_dirty(&mut self) -> Changed {
        for w in self.windows.values_mut() {
            w.dirty = true;
        }
        if self.windows.is_empty() {
            Changed::Nothing
        } else {
            Changed::Redraw(Marked(()))
        }
    }

    /// Window ID needs a frame. [`Changed::Redraw`] is made only where a window is marked, so it cannot say that one
    /// draws again when none does.
    pub(crate) fn dirty(&mut self, id: u64) -> Changed {
        match self.windows.get_mut(&id) {
            Some(w) => {
                w.dirty = true;
                Changed::Redraw(Marked(()))
            }
            None => Changed::Nothing,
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
        let index = self.index_here();
        Models {
            engine: &mut self.engine,
            workbench: self.workbench,
            rows: self.rows,
            hub: self.hub_state,
            index,
        }
    }

    /// The writer of the edits of this run.
    pub fn writer(&mut self) -> skra::WriterId {
        self.docs.documents().user_writer()
    }

    /// Open DOC as a text view in the app's documents.
    pub fn open_text_view(
        &mut self,
        doc: skjal::Document,
    ) -> villa::Result<tafl::Obj<mynd::view::ViewModel>> {
        let docs = self.docs.documents();
        let id = docs.open_text(doc);
        docs.open_view(&mut self.engine, id)
    }

    /// Run `file.save` for view V: the file is written on the work pool and its receipt lands when the loop hears of it
    /// ([`App::poll_hub`]), so a failed write is a notice then; a refusal is a notice at once.
    pub fn save_view(&mut self, v: tafl::Obj<mynd::view::ViewModel>) -> villa::Result<()> {
        mynd::save::run(
            &self.registry,
            self.docs.documents(),
            &mut self.engine,
            v,
            &self.notices,
        )
    }

    /// How many saves are on the pool, their receipts not landed.
    pub fn saves_pending(&mut self) -> usize {
        self.docs.documents().saves_pending()
    }

    /// Wait for the saves on the pool. The messages that say so are not taken: for a test.
    #[doc(hidden)]
    pub fn settle_saves(&mut self) {
        self.docs.documents().settle_saves(&self.notices);
    }

    /// The state of the text DOC, for a test.
    #[doc(hidden)]
    pub fn state_of(&self, doc: skra::DocId) -> villa::Result<skjal::DocState> {
        self.docs.docs().store().doc_state(doc)
    }

    /// Turns readable while an override of a chrome part changed on disk (none: nothing is watched).
    pub fn chrome_watch_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.docs.watch_fd()
    }

    /// Turns readable while the hub link has something for the UI thread.
    pub fn inbox_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.inbox.wake_fd()
    }

    /// Wait until the hub link has something for the UI thread, at most BOUND; whether it has. For a scene, which has no run
    /// loop.
    pub(crate) fn wait_told(
        &self,
        b: &saman::Blocking,
        bound: std::time::Duration,
    ) -> villa::Result<bool> {
        self.inbox.wait(b, bound)
    }

    /// Take what the hub link posted (never waits): the settings it read again show at once.
    pub fn poll_hub(&mut self, b: &saman::Blocking) -> villa::Result<Changed> {
        self.poll_hub_told(b).map(|(changed, _)| changed)
    }

    /// [`App::poll_hub`], and the messages it took, in the order the link posted them (a test waits for the exact one).
    pub fn poll_hub_told(&mut self, b: &saman::Blocking) -> villa::Result<(Changed, Vec<Msg>)> {
        // a settings message only says to read them again (the settings' own watch says what changed); an index message
        // carries a read, and this is the one place that decides which read is the newer one
        let told = self.inbox.take();
        let settings = self.poll_settings()?;
        // an override of a chrome part that changed on disk is in at once
        let mut shown = self.docs.reload(b, &mut self.engine);
        for m in &told {
            match m {
                // the settings' own watch says what changed, and `App::due` looks at the notices; the setting of the
                // packs is read from the hub, which reads the project's files too
                Msg::Settings => {
                    self.read_packs();
                    self.settings_changed();
                    shown = true;
                }
                // the turn takes the answer (`App::colours_sync`)
                Msg::Notice | Msg::Called | Msg::Colours => {}
                Msg::Code(number) => {
                    shown |= self.code_came(b, *number) != Changed::Nothing;
                }
                Msg::Problems => self.code_stale(),
                Msg::Saved => {
                    self.save_ended();
                    self.code_stale();
                    shown = true;
                }
                // the chrome says it (`App::say_trouble`)
                Msg::Trouble => shown = true,
                Msg::Unsaved { root, found } => shown |= self.unsaved_found(root, found),
                Msg::Private(told) => self.private_told(told),
                // the turn reads them (`App::sync_pictures`)
                Msg::Pictures => {}
                Msg::Loses(doc, word) => shown |= self.loses_told(*doc, *word),
                Msg::Copied(told) => self.copies_told(told),
                Msg::Offered(number) => self.offer_came(*number),
                Msg::Closed(path) => self.journals_left([path.clone()]),
                Msg::Probed(doc, probe) => self.docs.documents().probed(*doc, *probe),
                Msg::Pasted(number) => {
                    shown |= self.text_came(b, *number) != Changed::Nothing;
                    self.mark_places(false);
                }
                Msg::Matched(number) => {
                    shown |= self.matches_came(*number) != Changed::Nothing;
                    self.mark_places(false);
                }
                Msg::ServerWords(number) => {
                    shown |= self.server_rows_came(b, *number) != Changed::Nothing;
                }
                Msg::AiText(number) => {
                    shown |= self.ai_came(*number) != Changed::Nothing;
                }
                Msg::AiModel(got) => shown |= self.ai_model_told(got.as_ref().as_ref()),
                Msg::ServerSignature(number) => {
                    shown |= self.signature_came(b, *number) != Changed::Nothing;
                }
                Msg::Words(number) => {
                    shown |= self.words_came(b, *number) != Changed::Nothing;
                }
                Msg::Found(number) => {
                    shown |= self.find_came(*number) != Changed::Nothing;
                }
                Msg::Proved(of) => self.proved(*of),
                Msg::Folder(os, root) => self.root_moved(*os, root),
                Msg::Pieces => self.pieces.answers(),
                Msg::Clipboard => shown |= self.take_clip_finds(),
                Msg::LookEnded(look) => {
                    shown |= self.look_ended(*look);
                }
                Msg::Opened { flight, project } => {
                    shown |= self.open_answered(*flight, project) != Changed::Nothing;
                }
                Msg::Recent(roots) => {
                    self.welcome.relist(roots.clone());
                    shown = true;
                }
                Msg::Forgot { root, done } => match done.as_ref() {
                    Ok(roots) => {
                        match roots {
                            Some(roots) => self.welcome.relist(roots.clone()),
                            None => self.welcome.forget(root),
                        }
                        shown = true;
                    }
                    Err(e) => {
                        shown |=
                            self.command_failed("project.forget-recent", e) != Changed::Nothing;
                    }
                },
                Msg::Pane => {
                    self.take_read();
                    self.ask_for_read_files();
                    shown = true;
                }
                Msg::Gone(root, gone) => {
                    self.folder_looked(root, *gone);
                    shown = true;
                }
                Msg::Model(m) => self.model = Some(**m),
                // a read of a project that no window shows now is dropped
                Msg::Index(read) => shown |= self.index_came((**read).clone()),
                Msg::Hub => {
                    if let Some(l) = &self.link {
                        let state = l.hub().state();
                        // the embedder is read each time the link becomes ready, and is not known while it is not
                        if state.is_ready() {
                            crate::embedder::read(l);
                        } else if self.embedder.take().is_some() {
                            shown = true;
                        }
                        shown |= self.hub_state.set(&mut self.engine, state);
                    }
                    shown |= self.explorer_away();
                    shown |= self.explorer_hub();
                    shown |= self.agents_hub();
                    self.quick_hub();
                    self.terms_hub();
                    self.ask_private();
                    shown |= self.pictures_hub();
                    self.ask_copies();
                    self.forget_typing();
                    self.past.hub_changed();
                    self.read_packs();
                }
                Msg::Embedder(read) => {
                    // the answer of a link that is down again is dropped: the line is only for a hub that answers
                    let up = self
                        .link
                        .as_ref()
                        .is_some_and(|l| l.hub().state().is_ready());
                    if up && self.embedder != **read {
                        self.embedder = (**read).clone();
                        shown = true;
                    }
                }
                Msg::Packs => {
                    if let Err(e) = self.read_grammars() {
                        tracing::warn!("the grammars were not read again: {e}");
                    }
                    self.read_packs();
                    // an install or a removal, by any window or the command line, changes what a project lacks
                    if !self.extensions_tabs().is_empty()
                        || self.languages_coming()
                        || self.languages_asked()
                    {
                        self.read_shelf();
                    }
                }
                Msg::PackRows(number, rows) => shown |= self.rows_came(*number, rows),
                Msg::Refused(number, root, value) => {
                    shown |= self.refused_came(*number, root, value);
                }
                Msg::ProjectTab(root, value) => shown |= self.project_tab_came(root, value),
                Msg::Files(told) => shown |= self.quick_told(b, told) != Changed::Nothing,
                Msg::Agents(told) => shown |= self.agents_told(b, told),
                Msg::Rules(told) => shown |= self.rules_told(told),
                Msg::Term(told) => shown |= self.term_told(told),
                Msg::Scm(told) => shown |= self.scm_told(&told.0, &told.1),
                Msg::Debug(told) => {
                    shown |= self.debug_tip_told(b, &told.0, &told.1);
                    shown |= self.debug_told(&told.0, &told.1);
                }
                Msg::Extensions(told) => shown |= self.extensions_told(told),
                Msg::SettingsPage(told) => shown |= self.settings_told(told),
                Msg::Work(told) => shown |= self.work_told(told),
                Msg::Cards(told) => shown |= self.cards_told(told),
                Msg::Listed(_) | Msg::Folders(_) | Msg::FoldersResync => {
                    shown |= self.explorer_told(m);
                    // the files that quick open shows from the Explorer are these
                    self.quick.listed();
                    self.quick_sync();
                }
                Msg::Chosen {
                    window,
                    number,
                    answer,
                } => shown |= self.chosen(*window, *number, answer) != Changed::Nothing,
                Msg::LessMotion(less) => shown |= self.less_motion_told(*less),
                // the file is made; a window that closed meanwhile opens nothing
                Msg::Created { window, .. } if !self.windows.contains_key(window) => {}
                Msg::Created { window, path } => {
                    let got = self.open_for_user(*window, path, smidja::How::Pin);
                    shown |= got.unwrap_or_else(|e| self.command_failed("file.new", &e))
                        != Changed::Nothing;
                }
            }
        }
        // the index's and the hub's state show in the status bar: its window draws again
        if shown {
            self.sync_chrome();
            if self.all_dirty().redraws() {
                return Ok((Changed::Redraw(Marked(())), told));
            }
        }
        Ok((settings, told))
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

    /// Window ID's size in device pixels, at the output scale that the compositor prefers for it.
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
                out = Changed::Redraw(Marked(()));
            }
        }
        out
    }

    /// Run the zoom command CMD (`zoom.pane-in`, …) for WINDOW. The app level is the setting `ui.zoom`: the command
    /// changes it through the settings (to the hub, which writes it, or in memory with no hub), and the watch applies it,
    /// so the setting stays the one owner.
    pub fn command(
        &mut self,
        b: &saman::Blocking,
        window: u64,
        cmd: &str,
    ) -> villa::Result<Changed> {
        let a = zoom::run(&self.registry, cmd)?;
        if a.level == Level::App {
            let cur: f64 = self.settings.skipan().get(SETTING)?;
            let new = f64::from(a.next(cur as f32));
            return self.change_setting(b, SETTING, serde_json::json!(new));
        }
        let changes = self.displays.zoom(window, a);
        self.mark_places(false);
        Ok(self.scaled(&changes))
    }

    /// The setting KEY gets VALUE.
    pub(crate) fn change_setting(
        &mut self,
        b: &saman::Blocking,
        key: &str,
        value: serde_json::Value,
    ) -> villa::Result<Changed> {
        match self.settings.change(b, key, value)? {
            // the hub writes it and announces it: it shows when the bus says so
            Applied::Sent => Ok(Changed::Nothing),
            Applied::InMemory => self.poll_settings(),
        }
    }

    /// The views wrap as the settings say now; whether that changed.
    fn take_wrap_setting(&mut self) -> villa::Result<bool> {
        let skipan = self.settings.skipan();
        let rule = mynd::WrapRule {
            all: skipan.get(WRAP_ALL)?,
            languages: skipan.get(WRAP_LANGUAGES)?,
        };
        Ok(self.docs.documents().set_wrap_rule(rule))
    }

    /// The text views and the input get their values of [`crate::fixed::Fixed`].
    fn give_rules(&mut self) {
        let f = &self.fixed;
        let rules = mynd::Rules {
            line_numbers: f.line_numbers,
            cursor_blinks: self.cursor_blinks(),
            blink_time: f.blink_time,
            cursor_width: f.cursor_width,
            cursors_most: f.cursors_most,
            copy_most: f.copy_most,
            drag_px: f.drag_px,
            message_rows: f.message_rows,
        };
        let tab = f.tab_size;
        let docs = self.docs.documents();
        docs.set_rules(&mut self.engine, rules);
        docs.set_tab(tab);
        self.retab();
    }

    /// Each part gets the values that were fixed numbers as the settings have them now; whether one changed.
    fn take_fixed(&mut self) -> villa::Result<bool> {
        let now = crate::fixed::read(self.settings.skipan())?;
        if now == self.fixed {
            return Ok(false);
        }
        if now.chord_wait != self.fixed.chord_wait {
            self.chord.1 = lykill::Session::new(now.chord_wait);
        }
        self.fixed = now;
        self.give_rules();
        self.keep_bounds();
        self.recent.keep(self.fixed.recent_projects);
        self.rows.limit(
            &mut self.engine,
            self.fixed.notices_listed,
            self.fixed.notices_shown,
        );
        self.remake_compares();
        self.take_limits();
        Ok(true)
    }

    /// Follow the desktop's ask for less motion on POOL: each change wakes the UI thread.
    pub(crate) fn follow_less_motion(&self, pool: &saman::Executor) {
        let post = self.post.clone();
        pool.spawn("app:less-motion", async move {
            skel::less_motion::follow(move |less| post.send(Msg::LessMotion(less))).await;
        })
        .detach("it ends with the desktop's portal or with the editor");
    }

    /// The desktop asks for less motion, or no longer does; whether the windows are to be drawn again.
    #[doc(hidden)]
    pub fn less_motion_told(&mut self, less: bool) -> bool {
        if self.less_motion == less {
            return false;
        }
        self.less_motion = less;
        self.give_rules();
        true
    }

    /// Whether a cursor blinks: the setting says so and the desktop does not ask for less motion.
    #[doc(hidden)]
    pub fn cursor_blinks(&self) -> bool {
        self.fixed.cursor_blinks && !self.less_motion
    }

    /// Take the settings' changes: a new `ui.zoom` is every window's new app zoom, with one layout.
    pub fn poll_settings(&mut self) -> villa::Result<Changed> {
        let (mut zoomed, mut font_changed, mut limited) = (false, false, false);
        let (mut keyed, mut wraps, mut fixed) = (false, false, false);
        for c in self.changes.try_iter() {
            zoomed |= c.key == SETTING;
            fixed |= crate::fixed::is_one(&c.key);
            keyed |= c.key == crate::keys::KEY_PROFILE;
            wraps |= c.key == WRAP_ALL || c.key == WRAP_LANGUAGES;
            limited |= c.key.starts_with(crate::clipboard::owner::PREFIX);
            font_changed |=
                c.key.starts_with(fonts::PREFIX) || c.key.starts_with(fonts::TEXT_PREFIX);
        }
        if limited {
            let limits = crate::clipboard::owner::limits(self.settings.skipan())?;
            self.pieces.take(Act::Limits(limits));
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
                out = Changed::Redraw(Marked(()));
            }
        }
        if keyed && self.take_key_setting()? {
            self.keys_changed();
            if self.all_dirty().redraws() {
                out = Changed::Redraw(Marked(()));
            }
        }
        if wraps && self.take_wrap_setting()? && self.all_dirty().redraws() {
            out = Changed::Redraw(Marked(()));
        }
        if fixed && self.take_fixed()? && self.all_dirty().redraws() {
            out = Changed::Redraw(Marked(()));
        }
        // a new theme draws every window again at once; a name that is no theme keeps the current one
        match self.theme.poll() {
            Ok(true) if self.all_dirty().redraws() => out = Changed::Redraw(Marked(())),
            Ok(_) => {}
            Err(e) => tracing::warn!("ui.theme: {e}"),
        }
        Ok(out)
    }

    /// The theme the windows draw in (read only: `poll_settings` applies a change).
    pub fn theme(&self) -> &mot::Theme {
        self.theme.current()
    }

    /// Window `id` was made, `size` logical pixels (until the compositor says otherwise) at scale `scale120`, with
    /// [`App::title`] as its title; it draws at its first configure.
    pub fn add_window(&mut self, id: u64, size: (i32, i32), scale120: u32) {
        self.displays.add_window(id, scale120);
        let title = self.title();
        self.windows.insert(
            id,
            Win {
                size,
                plain: size,
                ack: None,
                drawn_ack: None,
                suspended: false,
                dirty: false,
                flight: Flight::Free,
                recent_drawn: Vec::new(),
                recent_seen: Vec::new(),
                ask_drawn: None,
                ask_seen: None,
                ask_seen_at: None,
                review_drawn: 0,
                review_seen: 0,
                commits: 0,
                configured: false,
                states: 0,
                had_keyboard: 0,
                title,
            },
        );
        // the workbench's window and the window's documents (a failure is said, and the window stays empty)
        if let Err(e) = self.open_window_docs(id, size) {
            tracing::error!("window {id} has no chrome: {e}");
        }
        // the title rows of the others have a number now
        for (_, w) in self.windows.iter_mut().filter(|(other, _)| **other != id) {
            w.dirty = true;
        }
        self.show_unsaved();
        // its first picture has its panel and its tasks
        self.sync_agents();
        self.sync_work();
    }

    pub fn window(&self, id: u64) -> Option<&Win> {
        self.windows.get(&id)
    }

    /// The open windows: what the raster keeps scenes for ([`crate::raster::Raster::windows`]).
    pub fn window_ids(&self) -> BTreeSet<u64> {
        self.windows.keys().copied().collect()
    }

    /// Window ID is closed: its documents go too. [`Changed::Quit`] when it was the last one. Nothing asks the user: text
    /// that is not saved is kept, and another window says so.
    pub fn window_closed(&mut self, id: u64) -> Changed {
        self.close_menu_of(id, Why::Window);
        // before its tabs go
        self.place_closes(id);
        let unsaved = self.unsaved_only_in(id);
        if self.pick_window() == Some(id) {
            self.end_pick();
        }
        self.end_chooser(id);
        self.end_open(id);
        self.end_composition(id);
        self.close_clipboards(id);
        self.close_forgets(id);
        self.close_rules(id);
        self.close_terms(id);
        self.close_settings(id);
        self.close_work(id);
        self.close_cards(id);
        self.close_reviews(id);
        self.close_pasts(id);
        self.unbind_agents(id);
        self.end_view_drag(id);
        self.motion.end(id);
        self.presses.remove(&id);
        self.pointer = self.pointer.filter(|(os, _)| *os != id);
        self.palette.window_gone(id);
        if self.projects.at == Some(id) {
            self.projects.at = None;
        }
        self.windows.remove(&id);
        self.status_words.remove(&id);
        self.said.remove(&id);
        self.close_window_docs(id);
        self.abandon_closed_reads();
        self.say_held();
        if self.windows.is_empty() {
            Changed::Quit
        } else {
            // the title row of the window that is left says no number
            self.sync_chrome();
            self.say_window_unsaved(id, unsaved);
            self.all_dirty()
        }
    }

    /// Take one event. No I/O, no waits.
    pub fn step(&mut self, ev: Record) -> villa::Result<Changed> {
        if matches!(ev.event, ShellEvent::Disconnected) {
            self.places_end(skra::places::Ended::Desktop);
            return Ok(Changed::Quit);
        }
        // the keys that wait for a paste go in first: the turn closes the window after them
        if matches!(ev.event, ShellEvent::Close) && self.holds_in(ev.window) {
            self.shell_acts.push((ev.window, WindowAct::Close));
            return Ok(self.all_dirty());
        }
        // the desktop asks for the close; a window that stays keeps its scale
        if matches!(ev.event, ShellEvent::Close) && self.stays_open(ev.window) {
            return Ok(self.all_dirty());
        }
        // the keys that are held are the keyboard's, whichever window has it
        if let ShellEvent::Modifiers { mods } = ev.event {
            self.mods = mods;
        }
        // windows made again on a new connection: the old compositor's frame callbacks never come, and its configures
        // are no longer to be acked (the editor does not get here today: `Disconnected` ends it)
        if matches!(ev.event, ShellEvent::Reconnected) {
            for w in self.windows.values_mut() {
                if w.flight == Flight::Shown {
                    w.flight = Flight::Free;
                }
                w.ack = None;
                w.drawn_ack = None;
            }
        }
        // the clipboard is no window's: the turn asks the desktop what it has now
        if let ShellEvent::Selection(s) = ev.event
            && s.kind == skel::api::NHSHELL_SEL_CLIPBOARD
        {
            self.copies.moved = true;
        }
        // outputs are no window's: the displays hear every record
        let changes = self.displays.on_event(&ev);
        let scaled = self.scaled(&changes);
        let later = self.windows.values().map(|w| w.had_keyboard).max();
        let later = later.unwrap_or(0) + 1;
        let Some(w) = self.windows.get_mut(&ev.window) else {
            return Ok(scaled);
        };
        let mut resized = None;
        let redraw = match ev.event {
            ShellEvent::Configure(c) => {
                if c.w > 0 && c.h > 0 {
                    if w.size != (c.w, c.h) {
                        resized = Some((c.w, c.h));
                    }
                    w.size = (c.w, c.h);
                    if c.states & (NHSHELL_STATE_MAXIMIZED | NHSHELL_STATE_FULLSCREEN) == 0 {
                        w.plain = w.size;
                    }
                }
                if crate::restore::configure_marks(w.states, c.states, resized.is_some()) {
                    self.restore.mark(true);
                }
                // a configure is acked by the frame drawn for it
                w.ack = Some(c.serial);
                w.configured = true;
                w.suspended = c.states & NHSHELL_STATE_SUSPENDED != 0;
                let was = w.maximised();
                if c.states & !w.states & NHSHELL_STATE_ACTIVATED != 0 {
                    w.had_keyboard = later;
                }
                w.states = c.states;
                let moved = w.maximised() != was;
                w.dirty = true;
                if moved {
                    self.sync_chrome();
                }
                true
            }
            // the shell's device px become the window's place here, and nowhere else. The place is kept, because the
            // wheel says none of its own.
            ShellEvent::PointerEnter(p) | ShellEvent::PointerMotion(p) => {
                let at = self.window_pos(ev.window, p.at());
                self.pointer = Some((ev.window, at));
                let got = self.pointer_move(ev.window, at);
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::Button(p) => {
                // a click or a key stops what still moves
                self.motion.end(ev.window);
                let at = self.window_pos(ev.window, p.at());
                self.pointer = Some((ev.window, at));
                // a menu lies over all of the window
                let menu = match (p.button, p.state) {
                    (BTN_LEFT, NHSHELL_BUTTON_PRESSED) => self.menu_pressed(ev.window, at),
                    (BTN_LEFT, NHSHELL_BUTTON_RELEASED) => self.menu_released(ev.window, at),
                    _ => None,
                };
                if let Some(got) = menu {
                    return Ok(if got == Changed::Nothing { scaled } else { got });
                }
                if p.button == BTN_MIDDLE {
                    let down = p.state == NHSHELL_BUTTON_PRESSED;
                    let got = self.middle_button(ev.window, at, down);
                    if got != Changed::Nothing {
                        return Ok(got);
                    }
                }
                if p.button == BTN_LEFT && p.state == NHSHELL_BUTTON_PRESSED {
                    // a press ends the resize mode and the letters; one on the letters does nothing else
                    let letters = self.docs.layer(ev.window).map(|(k, _)| k)
                        == Some(crate::chrome::LayerKind::Letters);
                    if self.end_tiles() && letters {
                        return Ok(self.all_dirty());
                    }
                    // a press ends what the status bar said of the last key
                    let scaled = if self.hush(ev.window) {
                        self.dirty(ev.window)
                    } else {
                        scaled
                    };
                    self.pressed = Some((ev.window, self.block_at(ev.window, at)));
                    // the window's own frame first: its edges, and the title row
                    if let Some(got) = self.frame_press(ev.window, at, ev.time_ns) {
                        return Ok(if got == Changed::Nothing { scaled } else { got });
                    }
                    self.pointer_press(ev.window, at);
                    if let Some(got) = self.term_press(ev.window, at) {
                        return Ok(if got == Changed::Nothing { scaled } else { got });
                    }
                    let got = self.view_press(ev.window, at, ev.time_ns);
                    return Ok(match got {
                        Some(got) if got != Changed::Nothing => got,
                        _ => scaled,
                    });
                }
                if p.state == NHSHELL_BUTTON_RELEASED {
                    self.mark_places(false);
                }
                // a drag that started ends in its command; any other release is a click
                if p.button == BTN_LEFT && p.state == NHSHELL_BUTTON_RELEASED {
                    if let Some(got) = self.term_release(ev.window, at) {
                        self.pressed = None;
                        return Ok(if got == Changed::Nothing { scaled } else { got });
                    }
                    let got = match self.pointer_release(ev.window, at) {
                        Some(dropped) => dropped,
                        // a press on one block and a release on another is no click
                        None => match self.pressed.take() {
                            Some((os, on)) if os == ev.window && on != self.block_at(os, at) => {
                                Changed::Nothing
                            }
                            _ => self.click(ev.window, at),
                        },
                    };
                    // a drop asks for a file command too
                    let got = match self.do_intents(ev.window) {
                        Changed::Nothing => got,
                        done => done,
                    };
                    return Ok(if got == Changed::Nothing { scaled } else { got });
                }
                if p.button == BTN_RIGHT && p.state == NHSHELL_BUTTON_PRESSED {
                    // beside the list of completions it ends it, as the primary button does
                    self.complete_pressed(ev.window, at);
                    if let Some(got) = self.frame_menu(ev.window, at) {
                        self.close_menu(Why::Replaced);
                        return Ok(got);
                    }
                    // while a command waits for a file, a click only answers it
                    if self.docs.docs().picking().is_none() {
                        self.menu_wanted(ev.window, at);
                    }
                    return Ok(scaled);
                }
                if p.button == BTN_RIGHT && p.state == NHSHELL_BUTTON_RELEASED {
                    let at = self.lp_at(ev.window, at);
                    self.queue_menu(ev.window, Ask::Up(at));
                    return Ok(scaled);
                }
                false
            }
            // a key waits for the run loop's turn (no I/O here): [`App::run_keys`]. It can move what is under the
            // pointer (a list scrolls), so the hover surface goes until the pointer moves again
            ShellEvent::Key(k) => {
                self.motion.end(ev.window);
                w.dirty |= self.docs.documents().hover(ev.window, None);
                // a key that is held writes where it began and where it ended
                if k.repeat == 0 {
                    self.restore.mark(false);
                }
                // a held Enter activates nothing: each press of a row or a button is a press of the key
                if let Some(key) = lykill::KeyEvent::from_skel(&k)
                    && !(k.repeat != 0 && key.key == lykill::KeyCode::Named(lykill::Named::Enter))
                {
                    self.queue_key_of(ev.window, key, k.repeat != 0);
                }
                return Ok(scaled);
            }
            // another window, or another program, has the keys
            ShellEvent::Focus(f) if f.r#in == 0 => {
                self.close_menu_of(ev.window, Why::Window).redraws()
            }
            // an input method's text waits for the turn as a key does: the turn reads it from the shell
            ShellEvent::Preedit(t) => {
                self.keys_in.push((
                    ev.window,
                    Input::Composed {
                        id: t.id,
                        commit: false,
                        cursor: (t.cursor_begin, t.cursor_end),
                        enable: t.enable,
                    },
                ));
                return Ok(scaled);
            }
            ShellEvent::CommitText(t) => {
                self.keys_in.push((
                    ev.window,
                    Input::Composed {
                        id: t.id,
                        commit: true,
                        cursor: (t.cursor_begin, t.cursor_end),
                        enable: t.enable,
                    },
                ));
                return Ok(scaled);
            }
            ShellEvent::DeleteSurrounding(t) => {
                let delete = Input::Delete {
                    before: t.before,
                    enable: t.enable,
                };
                self.keys_in.push((ev.window, delete));
                return Ok(scaled);
            }
            // a tab of this editor that the desktop carries ([`crate::tiles::drag`]); another program's drag is not taken
            ShellEvent::DndEnter(d) if d.own == 1 => {
                let got = self.tab_over(ev.window, DevicePos { x: d.x, y: d.y }, true);
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::DndMotion(d) if d.own == 1 => {
                let got = self.tab_over(ev.window, DevicePos { x: d.x, y: d.y }, false);
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::DndLeave(_) => {
                let got = self.tab_away();
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::DndDrop(d) if d.own == 1 => {
                let got = self.tab_dropped(ev.window, DevicePos { x: d.x, y: d.y });
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::DragDone(_) => {
                let got = self.tab_drag_done();
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::Scroll(s) => {
                // of a touchpad only the end of the movement counts
                if s.v120y != 0 || s.stop != 0 {
                    self.mark_places(false);
                }
                let over = self.pointer.filter(|(os, _)| *os == ev.window);
                // the text moves under the pointer: the card of a value there goes
                let ended = self.rest_card_ends(ev.window);
                let cards = over.and_then(|(_, at)| self.graph_scroll(ev.window, at, &s));
                let moved =
                    cards.or_else(|| over.and_then(|(_, at)| self.term_scroll(ev.window, at, &s)));
                let got = match moved {
                    Some(got) => got,
                    None => self.scroll(ev.window, &s),
                };
                let got = if got == Changed::Nothing { ended } else { got };
                return Ok(if got == Changed::Nothing { scaled } else { got });
            }
            ShellEvent::PointerLeave(_) => {
                let gone = self.docs.documents().hover(ev.window, None);
                w.dirty |= gone;
                self.pointer = self.pointer.filter(|(os, _)| *os != ev.window);
                self.end_view_drag(ev.window);
                gone
            }
            // the run loop passes on only one that lets the window draw: its frame callback came, so its frame is on the
            // screen (presentation feedback is no such event: a compositor may discard it or send none)
            ShellEvent::FrameReady => {
                w.dirty |= self.motion.active(ev.window);
                let dirty = w.dirty;
                if w.flight == Flight::Shown {
                    w.flight = Flight::Free;
                    let shown = w.commits;
                    w.recent_seen.clone_from(&w.recent_drawn);
                    w.ask_shows();
                    w.review_seen = w.review_drawn;
                    self.docs.documents().shown(ev.window);
                    self.restore.shown(ev.window, shown);
                    let due = self.say_waits(ev.window, shown) || dirty;
                    // a drag beyond a view's edge goes one step for each frame callback
                    self.drag_tick(ev.window).redraws() || due
                } else {
                    w.flight == Flight::Free && dirty
                }
            }
            // presentation feedback: statistics only, a compositor may discard it or send none
            ShellEvent::FrameDone(_) => {
                if !self.presented {
                    self.presented = true;
                    trace(Trace::FirstPresented);
                }
                false
            }
            ShellEvent::Close => {
                return Ok(match self.window_closed(ev.window) {
                    Changed::Nothing => scaled,
                    got => got,
                });
            }
            _ => false,
        };
        if let Some(size) = resized {
            // the workbench's window is the size of the OS window: its docks fold and unfold by the one rule
            self.resize_workbench(ev.window, size);
            self.close_menu_of(ev.window, Why::Window);
        }
        Ok(if redraw || scaled.redraws() {
            Changed::Redraw(Marked(()))
        } else {
            Changed::Nothing
        })
    }

    /// Whether window OS has no frame on its way and none to draw.
    pub(crate) fn idle(&self, os: u64) -> bool {
        self.windows
            .get(&os)
            .is_some_and(|w| w.flight == Flight::Free && !w.dirty)
    }

    /// The scale of window OS: the output scale that the compositor prefers for it, and its zooms.
    pub(crate) fn scale_of(&self, os: u64) -> kvardi::Scale {
        self.displays.scale(os).unwrap_or_default()
    }

    /// The shell's pointer place AT of window OS, as the window keeps it.
    fn window_pos(&self, os: u64, at: kvardi::DevicePos) -> kvardi::WindowPos {
        self.scale_of(os).window_pos(at)
    }

    /// The documents' logical place of the pointer AT in window OS.
    pub(crate) fn lp_at(&self, os: u64, at: kvardi::WindowPos) -> (kvardi::Lp, kvardi::Lp) {
        self.scale_of(os).lp_at(at)
    }

    /// The block that a click at AT in window OS acts on.
    fn block_at(&self, os: u64, at: kvardi::WindowPos) -> Option<mynd::BlockId> {
        self.docs.docs().acts_at(os, self.lp_at(os, at))
    }

    /// The windows with a frame to draw: each one that changed, is configured and shown, and is not waiting for its last
    /// frame (from its submit until it is committed, and then until its frame callback when the commit asked for one,
    /// [`App::committed`]).
    pub fn due(&mut self) -> Vec<u64> {
        // a chrome build's problem since the last frame is a notice, which shows in this one
        self.docs.report_problems();
        // a notice posted since the last frame (from any thread) shows in this one
        if self.rows.sync(&mut self.engine, &self.notices) {
            self.all_dirty();
        }
        self.windows
            .iter()
            .filter(|(_, w)| w.dirty && w.configured && !w.suspended && w.flight == Flight::Free)
            .map(|(&id, _)| id)
            .collect()
    }

    /// The next window's frame ([`App::due`], [`App::draw`]); `None`: nothing to draw. A frame that failed is in the log.
    pub fn commit(&mut self, b: &saman::Blocking) -> Option<Frame> {
        self.due().into_iter().find_map(|id| {
            self.draw(b, id).unwrap_or_else(|e| {
                annall::log_error(&e);
                None
            })
        })
    }

    /// Window ID asked for something after its frame COMMITS, and no frame since was given to the compositor.
    fn unsaid(&self, id: u64, commits: u64) -> bool {
        self.opens.unsaid(id, commits) || self.panes_unsaid(id, commits)
    }

    /// Window ID showed its frame SHOWN: what it asked before that frame and has no answer yet is said now ("Opening",
    /// "Waiting for"). A fast answer is never preceded by the words. A question of the History stands at its place from
    /// that frame on. Whether anything is said now.
    fn say_waits(&mut self, id: u64, shown: u64) -> bool {
        let opens = self.opens.say(id, shown);
        let tabs = self.say_tabs(id, shown);
        let asks = self.follow_questions(id);
        if opens || tabs || asks {
            self.sync_chrome();
            self.all_dirty();
        }
        opens || tabs || asks
    }

    /// Window ID has a frame that is not committed, or one whose frame callback has not come ([`App::committed`] and
    /// `FRAME_READY` clear it): [`App::commit`] draws no frame of it until then, whatever changed.
    pub fn frame_in_flight(&self, id: u64) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|w| w.flight != Flight::Free)
    }

    /// Window ID's frame, when its scene changed (or a configure waits for its ack), for a window that is due
    /// ([`App::due`]). The frame is the window's documents' own ([`Documents::frame`], the one `drgnx scene` draws too): the
    /// content layer, one floating layer per notice card, each with its scene and exact damage when it changed. A change
    /// that draws the same scene is no frame, unless a configure waits for its ack.
    ///
    /// An error: the frame could not be made. It is not asked for again by itself (it would fail each time), but it is not
    /// forgotten: what changed is drawn with the window's next change, which draws all of the window.
    pub fn draw(&mut self, b: &saman::Blocking, id: u64) -> villa::Result<Option<Frame>> {
        let scale = self.displays.scale(id).unwrap_or_default();
        // a frame that an ask waits for must be shown, though nothing of the picture changed
        let waited = self
            .windows
            .get(&id)
            .is_some_and(|w| self.unsaid(id, w.commits));
        let Some(w) = self.windows.get_mut(&id) else {
            return Ok(None);
        };
        w.dirty = false;
        // what still moves is where the time of this frame says
        self.step_motion(id);
        let Some(w) = self.windows.get_mut(&id) else {
            return Ok(None);
        };
        let size = w.size_px(scale.output);
        let acked = w.ack.is_some();
        let mut commits = match self.frame_layers(b, id, size, scale, None) {
            Ok(c) => c,
            Err(e) => {
                // the layers took a part of the changes already
                self.docs.documents().repaint(id);
                return Err(e);
            }
        };
        self.count_again(id);
        // the frame callback comes only for a frame with damage, and Enter waits for the frame that shows a given focus on
        // its new block
        // a motion goes on by the frame callbacks: each frame of it asks for one, also a frame that moved under a device px
        if (waited || self.motion.active(id) || self.docs.docs().focus_unseen(id))
            && commits.iter().all(|c| c.damage.is_empty())
            && let Some(content) = commits.iter_mut().find(|c| c.kind == LayerKind::Content)
        {
            content.damage.push(Rect::new(Px(0), Px(0), Px(1), Px(1)));
        }
        // a floating layer commits its place each time (it is cheap, and a move has no scene)
        let idle = commits
            .iter()
            .all(|c| c.damage.is_empty() && c.scene.is_none() && c.kind != LayerKind::Floating);
        if idle && !acked {
            return Ok(None);
        }
        let asks = self.agents_asks(id);
        let review = self.reviews.revision();
        if let Some(w) = self.windows.get_mut(&id) {
            w.commits += 1;
            (w.ask_drawn, w.review_drawn) = (asks, review);
            w.recent_drawn = self.welcome.roots().to_vec();
            w.flight = Flight::Composing;
            // the picture answers the configure that it is drawn for; a later one is the next frame's
            w.drawn_ack = w.ack.take().or(w.drawn_ack);
        }
        self.commits += 1;
        if self.commits == 1 {
            trace(Trace::FirstCommit);
        }
        Ok(Some(Frame {
            window: id,
            scale_gen: self.displays.generation(id),
            layers: commits,
        }))
    }

    /// The frame of window ID was made, so its text may show other rows (a wheel, another size) and a parse that ran past
    /// its time may have been taken: the status bar's count of the cursors outside the view and its word that the file has
    /// no colour are made again, for the next frame. The frame alone takes a parse's result, so no message says it.
    fn count_again(&mut self, id: u64) {
        let Some(said) = self.status_words.get(&id) else {
            return;
        };
        let outside = (!said.cursors.is_empty()).then(|| said.outside.clone());
        let coloured = !said.language.ends_with(crate::nav::NO_COLOUR);
        let Some((tab, view)) = self.shown_view(id) else {
            return;
        };
        let stopped = coloured
            && self
                .doc_of_tab(tab)
                .is_some_and(|d| self.docs.documents().colour_stopped(d).is_some());
        let moved = outside.is_some_and(|o| {
            crate::nav::cursor_words(self.docs.documents().count_cursors(view)).1 != o
        });
        if stopped || moved {
            self.sync_chrome();
            self.dirty(id);
        }
    }

    /// Window ID's layer commits at SIZE (device px) and SCALE: the engine's own frame first (landed jobs, the clock),
    /// then the documents'. The finished saves land after it, once per frame, with the app's one list of notices.
    fn frame_layers(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        size: (i32, i32),
        scale: Scale,
        theme_over: Option<&mot::Theme>,
    ) -> villa::Result<Vec<LayerCommit>> {
        self.engine.frame(&[], FRAME_BUDGET);
        let eff = scale.effective();
        let rows = self.rows.toast_rows(&mut self.engine);
        let toasts = crate::chrome::toasts_height(b, &self.fonts, &scale, &rows);
        let right = self.views.right_of_editor(id);
        self.docs.place(
            id,
            (size.0 as f32 / eff, size.1 as f32 / eff),
            toasts,
            right,
        );
        let roots = self.docs.roots(id);
        let App {
            engine,
            docs,
            fonts,
            lines,
            theme,
            ..
        } = self;
        let theme = theme_over.unwrap_or_else(|| theme.current());
        let docs = docs.documents();
        let commits = glitnir::atlas::with_shared(|atlases| {
            docs.frame(
                b,
                WindowFrame {
                    engine,
                    window: id,
                    scale,
                    fonts,
                    cache: lines,
                    atlases,
                    theme,
                },
                &roots,
            )
        })?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next) {
            return Err(villa::Error::internal("The test's frame failed."));
        }
        Ok(commits)
    }

    /// Window ID's layer commits in THEME, whatever the app's theme is, at the window's size and scale: what `drgnx scene`
    /// draws (it is the live window's frame function).
    pub fn scene_frame(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        theme: &mot::Theme,
    ) -> villa::Result<Vec<LayerCommit>> {
        // as `commit` does: a notice posted since the last frame shows in this one
        if self.rows.sync(&mut self.engine, &self.notices) {
            self.all_dirty();
        }
        let scale = self.displays.scale(id).unwrap_or_default();
        let size = self
            .windows
            .get(&id)
            .ok_or_else(|| villa::Error::not_found("There is no such window."))?
            .size_px(scale.output);
        let layers = self.frame_layers(b, id, size, scale, Some(theme))?;
        // no compositor answers here: a scene's frame is seen as soon as it is made
        let review = self.reviews.revision();
        if let Some(w) = self.windows.get_mut(&id) {
            (w.review_drawn, w.review_seen) = (review, review);
        }
        Ok(layers)
    }

    /// Window `id`'s submitted frame is committed; ASKED: the commit asked the compositor for a frame callback, and the
    /// window waits for it ([`skel::shell::Window::commit`]). Without one, the window waits for nothing.
    pub fn committed(&mut self, id: u64, asked: bool) {
        if let Some(w) = self.windows.get_mut(&id)
            && w.flight == Flight::Composing
        {
            w.flight = if asked { Flight::Shown } else { Flight::Free };
            if !std::mem::replace(&mut self.given, true) {
                tracing::info!("the start: the compositor has the first picture");
            }
            if !asked {
                // nothing of the picture changed, so what it holds is on the screen already
                w.recent_seen.clone_from(&w.recent_drawn);
                w.ask_shows();
                w.review_seen = w.review_drawn;
            }
        }
    }

    /// Whether a picture was given to the compositor: before it, the user can see nothing of the editor.
    pub fn has_shown(&self) -> bool {
        self.given
    }
    /// Window `id`'s frame is not shown (it was dropped, or its connection went): it is drawn again at the next chance, all
    /// of it (the compositor never saw that frame's damage).
    pub fn uncommitted(&mut self, id: u64) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.dirty = true;
            w.flight = Flight::Free;
        }
        // what the layers drew last is forgotten: the next frame's damage is the whole window
        self.docs.documents().repaint(id);
    }

    /// The window actions the clicks asked for since the last call: the run loop does them (it owns the shell).
    pub fn take_shell_acts(&mut self) -> Vec<(u64, WindowAct)> {
        std::mem::take(&mut self.shell_acts)
    }

    /// The configure that the picture drawn last for window `id` acks, taken.
    pub fn take_ack(&mut self, id: u64) -> Option<u32> {
        self.windows.get_mut(&id).and_then(|w| w.drawn_ack.take())
    }
}

#[cfg(test)]
mod tests;
