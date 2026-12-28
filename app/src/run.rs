//! The UI thread's loop: it drains the shell's events into the [`App`], hands the frames the app commits to the raster
//! thread ([`Raster`]), presents the pictures the raster composed, and otherwise sleeps on the shell's and the raster's
//! wake descriptors. There is no timer: with nothing changing, it never wakes.
//!
//! The first frame is drawn before anything else is waited on (no hub, no file, no font beyond the UI's). A frame is
//! presented only whole: the app commits it complete, and its root layer's buffer changes in one `Window::commit`. A
//! window waits for its frame callback only when that commit asked for one. The callback is what frees it: the shell's
//! pacer says `FRAME_READY` then. Presentation feedback is statistics only.

use crate::args::Args;
use crate::chooser::Request;
use crate::chrome::Mode;
use crate::frame::{App, Changed, ROOT, WindowAct};
use crate::raster::{Composed, Raster, Scenes};
use crate::settings::Files;
use crate::trace::{Trace, trace};
use crate::turn::Desktop;
use glitnir::geom::Rect;
use glitnir::layer::LayerKind;
use kvardi::Px;
use skel::api::{
    NHSHELL_ACK_CONTENT, NHSHELL_READY_CONTENT, NHSHELL_READY_OWED, NhShellBuffer, ShellBackend,
    ShellResult, WindowDesc,
};
use skel::event::ShellEvent;
use skel::shell::{Native, Shell};
use std::collections::BTreeMap;
use std::os::fd::BorrowedFd;
use std::process::ExitCode;

/// The size a window takes until the compositor gives it one (logical pixels): the approved look's. The shell keeps it
/// inside the compositor's bounds.
const DEFAULT_SIZE: (i32, i32) = (1440, 900);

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
    trace(Trace::ProcessStart);
    let fill = mot::Theme::builtin()
        .first()
        .map(|t| t.colour(mot::Token::Gap))
        .ok_or_else(|| villa::Error::internal("The editor has no built-in theme."))?;
    let shell = skel::wayland::WaylandShell::open(b, None)
        .map_err(|e| skel::shell::error(e, "connect to the display"))?;
    let mut shell = Native::new(shell);
    // the hub link dials in the background: the first frame waits for nothing of it
    let pool = std::sync::Arc::new(saman::Executor::new(2)?);
    // the hub of this editor's profile: `--profile` is no variable of the process, so the environment is told it
    let env = stig::Env::process().with_profile(stig::profile());
    let hub = erindi::Hub::open(b, &env, hub_opts(b, args.no_ensure), &pool.handle());
    let files = Files::in_dir(stig::config()).recent_in(stig::state());
    let mut app = App::open(b, &files, hub, pool.handle())?;
    // the chrome's parts: the shipped ones, and the user's overrides in the config folder (`--default-chrome`: no override)
    app.start_chrome(
        b,
        if args.default_chrome {
            Mode::Shipped
        } else {
            Mode::Overrides(stig::config().join("chrome"))
        },
    )?;
    // what `ratatoskr update` did to the install: a rolled-back update now, a new hub version whenever the link says
    app.say_last_update(runstav::paths::data_dir(&env));
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| crate::install::own_commit(b, &exe));
    app.watch_hub_version(own.as_deref());
    // no modal yet: a question is answered with its default (`index.delete` keeps the index) until the UI presents one
    app.set_ask(spurn::Ask::headless(pool.clone()));
    app.load_grammars(&env)?;
    if let Some(path) = &args.path {
        // opening is local: it waits for nothing of the hub. There is no window yet, so it may wait for the disk
        app.open_now(b, path)?;
    }
    let id = shell.window(&WindowDesc {
        w: DEFAULT_SIZE.0,
        h: DEFAULT_SIZE.1,
        title: app.title(),
        app_id: "drgnx".into(),
        flags: 0,
    })?;
    // a window's scale is 1 until the compositor says otherwise
    let scale = shell.backend().window_scale(id).unwrap_or(120);
    app.add_window(id, DEFAULT_SIZE, scale);
    app.open_named_file(id)?;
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
    let mut mode = crate::raster::gpu_mode(app.settings());
    plan.set_mode(mode);
    let gpu = logi::Gpu::new(pool.clone(), clock, app.notices().clone());
    let raster = Raster::start(Scenes::with_units(
        fill.to_argb(),
        crate::raster::Units::new(plan, gpu),
    ))?;
    // the loop's every way out (the last window closing, an error) ends the raster thread where the loop was
    let outcome = (|| -> villa::Result<ExitCode> {
        let mut idle_said = false;
        let mut announce = args.announce_window;
        // the file chooser's requests whose window the compositor has not given a handle yet, by window
        let mut dialog = BTreeMap::new();
        loop {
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
            submit(b, &mut app, &raster);
            // a window whose commit asked for no callback is free now: nothing else wakes the loop for what changed
            // while its picture was composed
            let mut free = false;
            for pic in raster.composed() {
                if let Some(shown) = present(&mut shell, &mut app, &pic)? {
                    free |= !shown.asked;
                    say_open(&mut announce, args.detach_output);
                }
                idle_said = false;
            }
            if free {
                submit(b, &mut app, &raster);
            }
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
    raster.end();
    shell.backend().close();
    outcome
}

/// Say on stdout, once (ANNOUNCE), that the window is open: `drgnx` waits for this line to let the terminal go. With
/// DETACH, leave its pipes then: what starts from here on must not inherit a pipe that it closed.
fn say_open(announce: &mut bool, detach: bool) {
    if !std::mem::take(announce) {
        return;
    }
    annall::out_line(runstav::editor::WINDOW_OPEN);
    if detach && let Err(e) = annall::detach_output() {
        annall::log_error(&e);
    }
}

/// Tell the raster which windows show, and hand it every frame the app commits now.
pub fn submit(b: &saman::Blocking, app: &mut App, raster: &Raster) {
    raster.windows(app.on_screen());
    while let Some(frame) = app.commit(b) {
        if let Some(size) = app.size_px(frame.window) {
            raster.submit(frame, size);
        }
    }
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

/// The desktop of the run loop: the shell, and the place where a request of the file chooser waits to be asked.
struct ShellDesk<'a> {
    shell: &'a mut Native,
    dialog: &'a mut BTreeMap<u64, Request>,
}

impl Desktop for ShellDesk<'_> {
    fn act(&mut self, window: u64, act: &WindowAct) -> villa::Result<()> {
        let backend = self.shell.backend();
        let done = match act {
            WindowAct::Close => backend.window_destroy(window),
            WindowAct::Minimise => backend.minimize(window),
            WindowAct::Maximise(on) => backend.set_maximized(window, *on),
            WindowAct::Copy(text) | WindowAct::CopyText(text) => {
                let bytes = text.as_bytes();
                backend.selection_own(
                    skel::api::NHSHELL_SEL_CLIPBOARD,
                    &[
                        ("text/plain;charset=utf-8", bytes),
                        ("text/plain", bytes),
                        ("UTF8_STRING", bytes),
                    ],
                )
            }
        };
        done.map_err(|e| skel::shell::error(e, "do what the window asked"))
    }

    fn choose(&mut self, request: Request) {
        self.dialog.insert(request.window, request);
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
        ..erindi::Opts::default()
    }
}

/// What showing a picture did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presented {
    /// The commit asked for a frame callback: the window waits for it.
    pub asked: bool,
    /// The bytes of the picture that went into the window's buffer.
    pub copied_bytes: u64,
}

/// Put the raster's picture PIC into its window's root buffer and show it. `None`: nothing was committed.
pub fn present(
    shell: &mut Native,
    app: &mut App,
    pic: &Composed,
) -> villa::Result<Option<Presented>> {
    let id = pic.window;
    let (w, h) = pic.size;
    if app.window(id).is_none() {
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
    let (b, buf) = match win.buffer(ROOT, w, h) {
        Ok(b) => b,
        Err(e) => {
            // every buffer is still the compositor's: the frame is drawn again when one comes back
            tracing::debug!(error = %e, "no buffer free");
            app.uncommitted(id);
            return Ok(None);
        }
    };
    // a buffer that shows the last frame takes the damage; any other (new, or older) takes the whole picture
    let whole = [Rect::new(Px(0), Px(0), Px(w), Px(h))];
    let fill: &[Rect] = if buf.age == 1 { &pic.damage } else { &whole };
    let copied_bytes = copy(&buf, pic, fill);
    win.set_buffer(ROOT, b, &pic.damage)?;
    let asked = win.commit()?;
    app.committed(id, asked);
    Ok(Some(Presented {
        asked,
        copied_bytes,
    }))
}

/// Copy PIC's pixels in RECTS (clipped to the buffer and the picture) into BUF; the bytes copied.
fn copy(buf: &NhShellBuffer, pic: &Composed, rects: &[Rect]) -> u64 {
    let (Ok(stride), Ok(h)) = (usize::try_from(buf.stride), usize::try_from(buf.h)) else {
        return 0;
    };
    let (pw, ph) = pic.size;
    let src_stride = pw.max(0) as usize;
    let mut copied = 0;
    // SAFETY: the shell hands out `stride * h` writable bytes, which nothing else touches until the commit.
    let bytes = unsafe { std::slice::from_raw_parts_mut(buf.pixels, stride * h) };
    for r in rects {
        let x0 = r.x.clamp(0, buf.w.min(pw)) as usize;
        let x1 = r.x.saturating_add(r.w).clamp(0, buf.w.min(pw)) as usize;
        let y0 = r.y.clamp(0, buf.h.min(ph)) as usize;
        let y1 = r.y.saturating_add(r.h).clamp(0, buf.h.min(ph)) as usize;
        for (y, row) in bytes.chunks_exact_mut(stride).enumerate().take(y1).skip(y0) {
            let src = &pic.pixels[y * src_stride + x0..y * src_stride + x1];
            copied += std::mem::size_of_val(src) as u64;
            for (p, s) in row[x0 * 4..x1 * 4]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src)
            {
                *p = s.to_le_bytes();
            }
        }
    }
    copied
}
