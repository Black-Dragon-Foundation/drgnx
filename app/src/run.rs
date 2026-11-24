//! The UI thread's loop: it drains the shell's events into the [`App`], presents the frames the app commits, and
//! otherwise sleeps on the shell's wake descriptor. There is no timer: with nothing changing, it never wakes.
//!
//! The first frame is drawn before anything else is waited on (no hub, no file, no font beyond the UI's). A frame is
//! presented only whole: the app commits it complete, and its root layer's buffer changes in one `Window::commit`.

use crate::args::Args;
use crate::frame::{App, Changed, ROOT};
use crate::trace::{Trace, trace};
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerKind};
use skel::api::{NHSHELL_ACK_CONTENT, NhShellBuffer, ShellBackend, WindowDesc};
use skel::shell::{Native, Shell};
use std::os::fd::BorrowedFd;
use std::process::ExitCode;

/// The size a window takes until the compositor gives it one (logical pixels).
const DEFAULT_SIZE: (i32, i32) = (1024, 768);

/// Run the editor: open the window, draw its first frame, then follow events until the last window closes.
pub fn run(args: Args) -> villa::Result<ExitCode> {
    if let Some(p) = &args.profile {
        stig::use_profile(p)?;
    }
    let _log = annall::init(annall::LogConfig::default())?;
    trace(Trace::ProcessStart);
    let fill = mot::Theme::builtin()
        .first()
        .map(|t| t.colour(mot::Token::Gap))
        .ok_or_else(|| villa::Error::internal("The editor has no built-in theme."))?;
    let shell = skel::wayland::WaylandShell::open(None)
        .map_err(|e| skel::shell::error(e, "connect to the display"))?;
    let mut shell = Native::new(shell);
    let mut app = App::new();
    let id = shell.window(&WindowDesc {
        w: DEFAULT_SIZE.0,
        h: DEFAULT_SIZE.1,
        title: "drgnx".into(),
        app_id: "drgnx".into(),
        flags: 0,
    })?;
    // a window's scale is 1 until the compositor says otherwise
    let scale = shell.backend().window_scale(id).unwrap_or(120);
    app.add_window(id, DEFAULT_SIZE, scale);
    shell
        .window_mut(id)
        .ok_or_else(|| villa::Error::internal("The new window is gone."))?
        .layer(LayerKind::Root, None)?;
    let mut idle_said = false;
    loop {
        while let Some(rec) = shell.next_event() {
            if app.step(rec)? == Changed::Quit {
                return Ok(ExitCode::SUCCESS);
            }
        }
        while let Some(frame) = app.commit() {
            present(&mut shell, &mut app, &frame, fill)?;
            idle_said = false;
        }
        if app.presented && !idle_said {
            trace(Trace::Idle);
            idle_said = true;
        }
        // SAFETY: the shell keeps its wake descriptor open while it lives, which is past this wait.
        let fd = unsafe { BorrowedFd::borrow_raw(shell.wake_fd()) };
        saman::ui::wait_readable(fd)?;
    }
}

/// Draw FRAME into its window's root buffer and show it.
fn present(shell: &mut Native, app: &mut App, frame: &Frame, fill: mot::Rgba) -> villa::Result<()> {
    let id = frame.window;
    let Some((w, h)) = app.window(id).map(|w| w.size_px()) else {
        return Ok(());
    };
    if let Some(serial) = app.take_ack(id) {
        shell
            .backend()
            .ack_configure(id, serial, NHSHELL_ACK_CONTENT)
            .map_err(|e| skel::shell::error(e, "acknowledge its size"))?;
    }
    let Some(win) = shell.window_mut(id) else {
        return Ok(());
    };
    let (b, buf) = match win.buffer(ROOT, w, h) {
        Ok(b) => b,
        Err(e) => {
            // every buffer is still the compositor's: the frame is drawn again when one comes back
            tracing::debug!(error = %e, "no buffer free");
            app.uncommitted(id);
            return Ok(());
        }
    };
    let damage: Vec<Rect> = frame
        .layers
        .iter()
        .flat_map(|l| l.damage.iter().copied())
        .collect();
    paint(&buf, &damage, fill);
    win.set_buffer(ROOT, b, &damage)?;
    win.commit()
}

/// Fill DAMAGE (clipped to the buffer) with COLOUR, premultiplied ARGB as the buffer holds it.
fn paint(buf: &NhShellBuffer, damage: &[Rect], colour: mot::Rgba) {
    let a = u32::from(colour.a);
    let pre = |c: u8| (u32::from(c) * a + 127) / 255;
    let px = (a << 24) | (pre(colour.r) << 16) | (pre(colour.g) << 8) | pre(colour.b);
    let (Ok(stride), Ok(h)) = (usize::try_from(buf.stride), usize::try_from(buf.h)) else {
        return;
    };
    // SAFETY: the shell hands out `stride * h` writable bytes, which nothing else touches until the commit.
    let bytes = unsafe { std::slice::from_raw_parts_mut(buf.pixels, stride * h) };
    for r in damage {
        let x0 = r.x.clamp(0, buf.w) as usize;
        let x1 = r.x.saturating_add(r.w).clamp(0, buf.w) as usize;
        let y0 = r.y.clamp(0, buf.h) as usize;
        let y1 = r.y.saturating_add(r.h).clamp(0, buf.h) as usize;
        for row in bytes.chunks_exact_mut(stride).take(y1).skip(y0) {
            for p in row[x0 * 4..x1 * 4].as_chunks_mut::<4>().0 {
                *p = px.to_le_bytes();
            }
        }
    }
}
