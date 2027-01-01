//! The UI thread's loop: it drains the shell's events into the [`App`], hands the frames the app commits to the raster
//! thread ([`Raster`]), presents the pictures the raster composed, and otherwise sleeps on the shell's and the raster's
//! wake descriptors. There is no timer: with nothing changing, it never wakes.
//!
//! The first frame is drawn before anything else is waited on: no hub, no font beyond the UI's, and one file, the remembered
//! places ([`crate::restore`]), which say the size of the window and its tabs. A frame is presented only whole: the app
//! commits it complete, and its root layer's buffer changes in one `Window::commit`. A window waits for its frame callback
//! only when that commit asked for one. The callback is what frees it: the shell's pacer says `FRAME_READY` then.
//! Presentation feedback is statistics only.

use crate::args::Args;
use crate::chooser::Request;
use crate::chrome::Mode;
use crate::frame::{App, Changed, WindowAct};
use crate::paste::{Clip, Pasted};
use crate::raster::{Composed, Raster, Scenes};
use crate::settings::Files;
use crate::trace::{Trace, start_step, trace};
use crate::turn::Desktop;
use glitnir::layer::LayerKind;
use glitnir::pool::Leases;
use skel::api::{
    Asked, NHSHELL_ACK_CONTENT, NHSHELL_READY_CONTENT, NHSHELL_READY_OWED, ShellBackend,
    ShellError, ShellResult, WindowDesc,
};
use skel::event::ShellEvent;
use skel::shell::{Native, Shell};
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::BorrowedFd;
use std::process::ExitCode;

/// The size a window takes until the compositor gives it one (logical pixels): the approved look's. The shell keeps it
/// inside the compositor's bounds.
pub(crate) const DEFAULT_SIZE: (i32, i32) = (1440, 900);

/// Run the editor: open the window, draw its first frame, then follow events until the last window closes.
pub fn run(b: &saman::Blocking, args: Args) -> villa::Result<ExitCode> {
    if let Some(scene) = &args.scene {
        return crate::scene::run(b, scene);
    }
    if args.self_check {
        return Ok(crate::self_check::run(b));
    }
    if let Some(p) = &args.profile {
        stig::use_profile(p)?;
    }
    // the GPU driver's shader cache goes in the editor's cache folder, never `~/.cache/mesa_shader_cache`
    // SAFETY: nothing has started a thread yet (the log, the pool and the shell come after).
    unsafe { stig::own_driver_cache() };
    let _log = annall::init(b, annall::LogConfig::default())?;
    // a detached editor has no terminal: a panic stays in the log
    annall::log_panics();
    // the hub of this editor's profile: `--profile` is no variable of the process, so the environment is told it
    let env = stig::Env::process().with_profile(stig::profile());
    // the languages of this install, before any view asks for one (a release has none in the binary)
    skald::builtin::open(
        b,
        &runstav::paths::data_dir(&env),
        &runstav::paths::config_dir(&env),
        skald::builtin::release_folder().as_deref(),
    );
    // one editor runs for each profile: a second start gives its path to it, and ends here
    let mut first = match crate::single::start(b, &env, &args)? {
        crate::single::Start::First(first) => first,
        crate::single::Start::Second(second) => {
            say_open(&mut { args.announce_window }, args.detach_output);
            return second.finish();
        }
    };
    trace(Trace::ProcessStart);
    let fill = mot::Theme::builtin()
        .first()
        .map(|t| t.colour(mot::Token::Gap))
        .ok_or_else(|| villa::Error::internal("The editor has no built-in theme."))?;
    let shell = start_step("the display", || {
        skel::wayland::WaylandShell::open(b, None)
            .map_err(|e| skel::shell::error(e, "connect to the display"))
    })?;
    let mut shell = Native::new(shell);
    // the hub link dials in the background: the first frame waits for nothing of it
    let pool = std::sync::Arc::new(saman::Executor::new(2)?);
    let hub = start_step("the hub link", || {
        let opts = hub_opts(b, args.no_ensure);
        Ok(erindi::Hub::open(b, &env, opts, &pool.handle()))
    })?;
    let mut files = Files::in_dir(stig::config()).recent_in(stig::state());
    files.backups = Some(runstav::paths::data_dir(&env).join("backup"));
    let mut app = start_step("the settings and the models", || {
        App::open(b, &files, hub, pool.handle())
    })?;
    // the chrome's parts: the shipped ones, and the user's overrides in the config folder (`--default-chrome`: no override)
    let chrome = if args.default_chrome {
        Mode::Shipped
    } else {
        Mode::Overrides(stig::config().join("chrome"))
    };
    start_step("the chrome", || app.start_chrome(b, chrome))?;
    // what `ratatoskr update` did to the install: a rolled-back update now, a new hub version whenever the link says
    app.say_last_update(runstav::paths::data_dir(&env));
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| crate::install::own_commit(b, &exe));
    app.watch_hub_version(own.as_deref());
    // no modal yet: a question is answered with its default (`index.delete` keeps the index) until the UI presents one
    app.set_ask(spurn::Ask::headless(pool.clone()));
    // there is no window yet, so this may wait for the disk of the state folder and of the path that was named; it waits for
    // nothing of the hub, and reads no file of a tab
    let start = start_step("the places", || {
        let dir = crate::single::folder(&runstav::paths::state_dir(&env));
        app.start_places(b, &dir, args.path.as_deref())
    })?;
    start_step("the grammars", || app.load_grammars(&env))?;
    let size = start.size;
    let id = start_step("the window", || {
        shell.window(&WindowDesc {
            w: size.0,
            h: size.1,
            title: start.title,
            app_id: "drgnx".into(),
            flags: start.flags,
        })
    })?;
    // a window's scale is 1 until the compositor says otherwise
    let scale = shell.backend().window_scale(id).unwrap_or(120);
    app.add_window(id, size, scale);
    start_step("the named path", || app.begin_places(id))?;
    app.take_calls_of(&mut first)?;
    shell
        .window_mut(id)
        .ok_or_else(|| villa::Error::internal("The new window is gone."))?
        .layer(LayerKind::Root, None)?;
    // the render plan picks the unit per change; the GPU wakes only when the plan asks for it
    let clock: std::sync::Arc<dyn stund::Provider> = std::sync::Arc::new(crate::displays::Clock);
    // the plan starts on the default model; the file (or the first start's calibration) is read off the UI thread, and the
    // plan has the model from the frame after it came
    let mut plan = glitnir::plan::Plan::new(glitnir::plan::CostModel::default(), clock.clone());
    drop(app.start_render_model(stig::state().to_path_buf(), pool.clone())?);
    app.follow_less_motion(&pool);
    let mut mode = crate::raster::gpu_mode(app.settings());
    plan.set_mode(mode);
    let raster = start_step("the raster", || {
        let gpu = logi::Gpu::new(pool.clone(), clock, app.notices().clone());
        let units = crate::raster::Units::new(plan, gpu);
        Raster::start(Scenes::with_units(fill.to_argb(), units))
    })?;
    tracing::info!("the start: the compositor's first configure is next");
    // the loop's every way out (the last window closing, an error) ends the raster thread where the loop was
    let outcome = (|| -> villa::Result<ExitCode> {
        let mut idle_said = false;
        let mut announce = args.announce_window;
        // the file chooser's requests whose window the compositor has not given a handle yet, by window
        let mut dialog = BTreeMap::new();
        loop {
            let mut pointed = false;
            while let Some(rec) = shell.next_event() {
                if matches!(rec.event, ShellEvent::FrameReady) {
                    let bits = shell.backend().window_ready(rec.window).unwrap_or(0);
                    // what the pacer owes goes now, as a commit with no buffer: an ack, surface state, or a new frame
                    // callback in place of one that the compositor may never answer
                    if bits & NHSHELL_READY_OWED != 0 {
                        shell
                            .backend()
                            .present_bare(rec.window)
                            .map_err(|e| skel::shell::error(e, "send what its window owes"))?;
                    }
                    // only one that lets the window draw says that the frame callback came
                    if bits & NHSHELL_READY_CONTENT == 0 {
                        continue;
                    }
                }
                let window = rec.window;
                pointed |= matches!(
                    rec.event,
                    ShellEvent::PointerEnter(_)
                        | ShellEvent::PointerMotion(_)
                        | ShellEvent::Button(_)
                );
                if app.step(rec)? == Changed::Quit {
                    return Ok(ExitCode::SUCCESS);
                }
                // a window that starts hidden gets no frame until it shows: it is open all the same
                if announce
                    && app
                        .window(window)
                        .is_some_and(|w| w.configured && w.suspended)
                {
                    say_open(&mut announce, args.detach_output);
                }
            }
            // the pointer moved: it has its new shape before the turn's work and before any frame
            if pointed {
                crate::pointer::show(&mut app, shell.backend());
            }
            // what the hub link posted, and a setting that changed (`ui.zoom`), show with the next frame
            app.poll_hub(b)?;
            // the keys of the step, then what a key or a click asked, of the app and of the desktop
            let mut desk = ShellDesk {
                shell: &mut shell,
                dialog: &mut dialog,
            };
            if app.turn(b, &mut desk)? == Changed::Quit {
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(m) = app.take_cost_model() {
                raster.set_cost_model(m);
            }
            let now = crate::raster::gpu_mode(app.settings());
            if now != mode {
                raster.set_gpu_mode(now);
                mode = now;
            }
            submit(b, &mut app, &raster, &mut shell)?;
            // a window whose commit asked for no callback is free now, and so is one whose picture was not shown: nothing
            // else wakes the loop for what changed while the picture was painted
            let mut free = false;
            for pic in raster.composed() {
                let shown = present(&mut shell, &mut app, pic)?;
                free |= shown.is_none_or(|s| !s.asked);
                if shown.is_some() {
                    say_open(&mut announce, args.detach_output);
                }
                idle_said = false;
            }
            if free {
                submit(b, &mut app, &raster, &mut shell)?;
            }
            // what is under a pointer that stays still can be another thing now (a scroll, a tab, the palette)
            crate::pointer::show(&mut app, shell.backend());
            if app.presented && !idle_said {
                trace(Trace::Idle);
                idle_said = true;
            }
            // asked last: the answer to the export is an event, which wakes the wait below
            for request in std::mem::take(&mut dialog).into_values() {
                if let Some(waits) = start_chooser(&mut shell, &pool, request) {
                    dialog.insert(waits.window, waits);
                }
            }
            // SAFETY: the shell keeps its wake descriptor open while it lives, which is past this wait.
            let fd = unsafe { BorrowedFd::borrow_raw(shell.wake_fd()) };
            // an override of a chrome part that is edited wakes the loop too
            let mut fds = vec![fd, raster.wake_fd(), app.inbox_fd()];
            fds.extend(app.chrome_watch_fd());
            saman::ui::wait_readable(&fds)?;
        }
    })();
    // what was typed is on the disk before the editor ends
    if let Err(e) = app.keep_unsaved(b) {
        annall::log_error(&e);
    }
    app.end_places(b);
    app.end_calls();
    app.end_pieces(b);
    app.end_history(b);
    raster.end();
    shell.backend().close();
    if app.saves_pending() > 0 {
        // the disk of a file does not answer. The end of the pool would wait for it, and the process ends without that:
        // the file is whole, old or new, and the text is in the journal
        tracing::warn!("the editor ends while a file is written");
        std::mem::forget(app);
    }
    outcome
}

/// Say on stdout, once (ANNOUNCE), that the window is open: `drgnx` waits for this line to let the terminal go. With
/// DETACH, leave its pipes then: what starts from here on must not inherit a pipe that it closed.
pub(crate) fn say_open(announce: &mut bool, detach: bool) {
    if !std::mem::take(announce) {
        return;
    }
    annall::out_line(runstav::editor::WINDOW_OPEN);
    if detach && let Err(e) = annall::detach_output() {
        annall::log_error(&e);
    }
}

/// Who has the buffers of the windows: the shell, or a test.
pub trait Targets {
    /// The leases for the next picture of WINDOW, SIZE device pixels, or `None` while no buffer is free
    /// ([`skel::shell::Window::target`]).
    fn target(&mut self, window: u64, size: (i32, i32)) -> villa::Result<Option<Leases>>;
    /// There is no picture for LEASES of WINDOW.
    fn give_back(&mut self, window: u64, leases: Leases);
}

impl Targets for Native {
    fn target(&mut self, window: u64, (w, h): (i32, i32)) -> villa::Result<Option<Leases>> {
        self.window_mut(window)
            .ok_or_else(|| villa::Error::not_found("There is no such window."))?
            .target(w, h)
    }

    fn give_back(&mut self, window: u64, leases: Leases) {
        if let Some(win) = self.window_mut(window) {
            win.give_back(leases);
        }
    }
}

/// Tell the raster which windows there are, and hand it a frame of each window that has one to draw now. The buffer is asked
/// for first: a window with no free buffer builds no picture. It stays as it is, and the compositor's next release brings
/// the draw back.
///
/// A window that gets no buffer for another reason, or no frame, is an error in the log, and the editor goes on: it draws
/// that window at a later chance. But an editor that has shown no picture yet has no window that the user can see, so the
/// error is the answer, and the editor ends with it.
pub fn submit(
    b: &saman::Blocking,
    app: &mut App,
    raster: &Raster,
    targets: &mut impl Targets,
) -> villa::Result<()> {
    raster.windows(app.window_ids());
    let mut refused = BTreeSet::new();
    while let Some(id) = app.due().into_iter().find(|id| !refused.contains(id)) {
        let size = app.size_px(id).unwrap_or_default();
        let failed = match targets.target(id, size) {
            Ok(Some(leases)) => match app.draw(b, id) {
                Ok(Some(frame)) => {
                    raster.submit(frame, leases);
                    continue;
                }
                Ok(None) => {
                    targets.give_back(id, leases);
                    continue;
                }
                Err(e) => {
                    targets.give_back(id, leases);
                    e
                }
            },
            Ok(None) => {
                refused.insert(id);
                continue;
            }
            Err(e) => e,
        };
        if !app.has_shown() {
            return Err(failed);
        }
        tracing::error!(window = id, error = ?failed, "a window has no new picture: {failed}");
        refused.insert(id);
    }
    Ok(())
}

/// What a request of the file chooser is asked over.
pub enum Parent {
    /// The compositor has not answered for the window yet: ask again after the next events.
    Waits(Request),
    /// The request ended meanwhile (its window closed): it asks nothing.
    Gone,
    /// Ask over this parent; empty when the compositor gives the window no handle.
    Is(String, Request),
}

/// What REQUEST is asked over, from EXPORT's word about its window (`ShellBackend::window_export`). It waits for
/// nothing.
pub fn chooser_parent(
    request: Request,
    export: impl FnOnce(u64) -> ShellResult<Option<String>>,
) -> Parent {
    if request.stop.is_cancelled() {
        return Parent::Gone;
    }
    match export(request.window) {
        Ok(Some(handle)) => Parent::Is(format!("wayland:{handle}"), request),
        Ok(None) => Parent::Waits(request),
        Err(e) => {
            tracing::debug!("the file chooser has no parent window: {e:?}");
            Parent::Is(String::new(), request)
        }
    }
}

/// Ask the desktop's chooser for REQUEST over its window, off the UI thread; the request comes back while it waits for
/// the window's handle.
fn start_chooser(shell: &mut Native, pool: &saman::Executor, request: Request) -> Option<Request> {
    let (parent, request) =
        match chooser_parent(request, |window| shell.backend().window_export(window)) {
            Parent::Waits(request) => return Some(request),
            Parent::Gone => return None,
            Parent::Is(parent, request) => (parent, request),
        };
    pool.spawn("app:file-chooser", async move {
        let answer =
            skel::dialog::choose(&parent, request.ask.clone(), request.stop.cancelled()).await;
        request.answer(answer);
    })
    .detach(
        "the dialog ends with its answer, with its window (the request's stop) or with the editor",
    );
    None
}

/// The text of the clipboard's BYTES.
fn clip_text(bytes: Vec<u8>) -> villa::Result<String> {
    String::from_utf8(bytes)
        .map_err(|_| villa::Error::invalid("The text on the clipboard is not UTF-8."))
}

/// Why another program's text did not come.
fn no_text(e: ShellError) -> villa::Error {
    match e {
        ShellError::State => villa::Error::unavailable(
            "The clipboard changed before its program gave the text. Copy it again, then paste.",
        ),
        ShellError::NoMem => villa::Error::refused(format!(
            "The text on the clipboard is larger than {} MiB.",
            mynd::PASTE_MAX >> 20
        )),
        e => skel::shell::error(e, "read the clipboard"),
    }
}
/// The desktop of the run loop: the shell, and the place where a request of the file chooser waits to be asked.
struct ShellDesk<'a> {
    shell: &'a mut Native,
    dialog: &'a mut BTreeMap<u64, Request>,
}

impl Desktop for ShellDesk<'_> {
    fn act(&mut self, window: u64, act: &WindowAct) -> villa::Result<()> {
        let clipboard = skel::api::NHSHELL_SEL_CLIPBOARD;
        let ours = self.owns_clipboard();
        let backend = self.shell.backend();
        let done = match act {
            WindowAct::Close => backend.window_destroy(window),
            WindowAct::Minimise => backend.minimize(window),
            WindowAct::Maximise(on) => backend.set_maximized(window, *on),
            WindowAct::Move => backend.move_window(window),
            WindowAct::Resize(edges) => backend.resize(window, *edges),
            WindowAct::Menu { x, y } => backend.show_menu(window, *x, *y),
            WindowAct::Copy(text) => {
                backend.selection_own(clipboard, &skel::pasteboard::text_items(text, false))
            }
            WindowAct::CopyText { text, secret } => {
                backend.selection_own(clipboard, &skel::pasteboard::text_items(text, *secret))
            }
            WindowAct::Uncopy if ours => backend.selection_disown(clipboard),
            WindowAct::Uncopy => Ok(()),
            WindowAct::Activate(token) => backend.window_activate(window, token.as_deref()),
            // the turn makes it ([`Desktop::new_window`]): the app has to hear of it
            WindowAct::NewWindow | WindowAct::NewWindowOn(_) => Ok(()),
            WindowAct::DragTab => backend.drag_start(
                window,
                &[(crate::tiles::drag::MIME, b"tab")],
                skel::api::NHSHELL_DND_MOVE,
            ),
            WindowAct::DragAccept => backend.dnd_status(
                Some(crate::tiles::drag::MIME),
                skel::api::NHSHELL_DND_MOVE,
                skel::api::NHSHELL_DND_MOVE,
            ),
            WindowAct::DragFinish(ok) => backend.dnd_finish(*ok),
        };
        done.map_err(|e| skel::shell::error(e, "do what the window asked"))
    }

    fn new_window(&mut self, size: (i32, i32), title: &str) -> villa::Result<(u64, u32)> {
        let id = self.shell.window(&WindowDesc {
            w: size.0,
            h: size.1,
            title: title.to_owned(),
            app_id: "drgnx".into(),
            flags: 0,
        })?;
        let scale = self.shell.backend().window_scale(id).unwrap_or(120);
        self.shell
            .window_mut(id)
            .ok_or_else(|| villa::Error::internal("The new window is gone."))?
            .layer(LayerKind::Root, None)?;
        Ok((id, scale))
    }

    fn set_title(&mut self, window: u64, title: &str) -> villa::Result<()> {
        let done = self.shell.backend().set_title(window, title);
        done.map_err(|e| skel::shell::error(e, "name the window"))
    }

    fn choose(&mut self, request: Request) {
        self.dialog.insert(request.window, request);
    }

    fn paste(&mut self) -> villa::Result<Option<Pasted>> {
        const TEXT: &str = "text/plain;charset=utf-8";
        let clipboard = skel::api::NHSHELL_SEL_CLIPBOARD;
        let ours = self.owns_clipboard();
        let backend = self.shell.backend();
        let read = |e| skel::shell::error(e, "read the clipboard");
        let types = backend.selection_types(clipboard).map_err(read)?;
        let Some(mime) = [TEXT, "UTF8_STRING", "text/plain"]
            .into_iter()
            .find(|m| types.iter().any(|t| t == m))
        else {
            return Ok(None);
        };
        let clip = match backend.selection_ask(clipboard, mime).map_err(read)? {
            Asked::Now(bytes) => Clip::Now(clip_text(bytes)?),
            Asked::Later { read, stop } => Clip::Later {
                read: Box::new(move |b| {
                    read(b, mynd::PASTE_MAX)
                        .map_err(no_text)
                        .and_then(clip_text)
                }),
                stop,
            },
        };
        Ok(Some(Pasted {
            clip,
            secret: skel::pasteboard::is_secret(&types),
            ours,
        }))
    }

    fn owns_clipboard(&mut self) -> bool {
        let backend = self.shell.backend();
        backend
            .selection_owned(skel::api::NHSHELL_SEL_CLIPBOARD)
            .unwrap_or(false)
    }

    fn text(&mut self, id: u32) -> Option<String> {
        let text = self.shell.backend().take_text(id).ok()?;
        String::from_utf8(text).ok()
    }

    fn text_input(&mut self, window: u64, on: bool) -> u32 {
        self.shell
            .backend()
            .text_input_enable(window, on)
            .unwrap_or_else(|e| {
                tracing::debug!("the window {window} has no input method: {e:?}");
                0
            })
    }

    fn text_secret(&mut self, window: u64, secret: bool) {
        if let Err(e) = self.shell.backend().text_input_secret(window, secret) {
            tracing::debug!("the window {window}'s input method was not told of a password: {e:?}");
        }
    }

    fn text_surrounding(&mut self, window: u64, text: &str, cause: skel::ime::Cause) {
        let end = text.chars().count();
        let around = skel::ime::Surrounding {
            text: text.to_owned(),
            cursor: end,
            anchor: end,
        };
        // the text is what the user typed: the log gets the error only
        let sent = self
            .shell
            .backend()
            .text_input_surrounding(window, &around, cause);
        if let Err(e) = sent {
            tracing::debug!("the window {window}'s input method got no text: {e:?}");
        }
    }

    fn text_cursor(&mut self, window: u64, rect: [i32; 4]) {
        let [x, y, w, h] = rect;
        let sent = self.shell.backend().text_input_cursor(window, x, y, w, h);
        if let Err(e) = sent {
            tracing::debug!("the window {window}'s input method got no caret: {e:?}");
        }
    }
}

/// The hub link's options: `drgnx ensure` is the `drgnx` beside this binary, when there is one and NO_ENSURE is not
/// set (`--no-ensure`).
fn hub_opts(b: &saman::Blocking, no_ensure: bool) -> erindi::Opts {
    let ensure = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("drgnx"))
        .filter(|p| !no_ensure && eitri::fs::is_file(b, p));
    erindi::Opts {
        ensure,
        // the hub draws an editor's terminals only for a connection that carries its session
        session: Some(format!("editor-{}", std::process::id())),
        ..erindi::Opts::default()
    }
}

/// What showing a picture did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presented {
    /// The commit asked for a frame callback: the window waits for it.
    pub asked: bool,
}

/// Show the raster's picture PIC, or give its buffer back. `None`: nothing was committed. A picture that is not shown (it
/// was dropped, it has an old scale, or its connection went) is drawn again whole: the window has a frame to draw then.
pub fn present(
    shell: &mut Native,
    app: &mut App,
    pic: Composed,
) -> villa::Result<Option<Presented>> {
    let id = pic.window;
    // a closed window's buffers went with it, and the memory of this picture goes with its leases
    if app.window(id).is_none() {
        return Ok(None);
    }
    let Some(win) = shell.window_mut(id) else {
        return Ok(None);
    };
    let new = pic.scale_gen >= app.displays().generation(id);
    let shown = match pic.painted.filter(|_| new) {
        Some(painted) => win.show(pic.leases, &painted.damage)?,
        None => {
            win.give_back(pic.leases);
            false
        }
    };
    if !shown {
        app.uncommitted(id);
        return Ok(None);
    }
    if let Some(serial) = app.take_ack(id) {
        shell
            .backend()
            .ack_configure(id, serial, NHSHELL_ACK_CONTENT)
            .map_err(|e| skel::shell::error(e, "acknowledge its size"))?;
    }
    let Some(win) = shell.window_mut(id) else {
        return Ok(None);
    };
    let asked = win.commit()?;
    app.committed(id, asked);
    Ok(Some(Presented { asked }))
}
