//! nh-recorder: a recording Wayland compositor for the client tests of the UI crates.  Test-only; never shipped.
mod clock;
mod control;
mod dnd;
mod extras;
mod input;
mod log;
mod render;
mod restart;
mod scale;
mod selection;
mod shell;
mod state;
mod touch;
mod vpointer;
mod wait;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use state::{Clock, Profile, State};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

struct Args {
    socket: String,
    control: PathBuf,
    profile: PathBuf,
    clock: Clock,
    output: (i32, i32, u32),
    refresh_mhz: i32,
    session_store: Option<PathBuf>,
}

/// A line on stderr; with stderr gone there is nowhere left to say it.
fn say(line: &str) {
    annall::cli_err(line).unwrap_or_default();
}

/// A line on stdout that the test harness waits for.
fn announce(line: &str) {
    annall::cli_out(line).unwrap_or_default();
}

fn usage() -> ! {
    say(
        "usage: nh-recorder --socket NAME --control PATH --profile FILE [--clock auto|manual] [--output WxH@SCALE120] [--refresh-mhz N] [--session-store FILE]\n       nh-recorder --virtual-pointer   (a client: a pointer on $WAYLAND_DISPLAY driven from stdin)"
    );
    std::process::exit(2)
}

fn parse_output(s: &str) -> Option<(i32, i32, u32)> {
    let (size, scale) = s.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, scale.parse().ok()?))
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1);
    let (mut socket, mut control, mut profile) = (None, None, None);
    let mut clock = Clock::Auto;
    let mut output = (1920, 1080, 120);
    let mut refresh_mhz = 60_000;
    let mut session_store = None;
    while let Some(a) = it.next() {
        // `--name=value` or `--name value`
        let (a, v) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), v.to_string()),
            _ => (a, it.next().unwrap_or_else(|| usage())),
        };
        match a.as_str() {
            "--socket" => socket = Some(v),
            "--control" => control = Some(PathBuf::from(v)),
            "--profile" => profile = Some(PathBuf::from(v)),
            "--clock" => {
                clock = match v.as_str() {
                    "auto" => Clock::Auto,
                    "manual" => Clock::Manual,
                    _ => usage(),
                }
            }
            "--output" => output = parse_output(&v).unwrap_or_else(|| usage()),
            "--refresh-mhz" => {
                refresh_mhz = v.parse().ok().filter(|n| *n > 0).unwrap_or_else(|| usage())
            }
            "--session-store" => session_store = Some(PathBuf::from(v)),
            _ => usage(),
        }
    }
    match (socket, control, profile) {
        (Some(socket), Some(control), Some(profile)) => Args {
            socket,
            control,
            profile,
            clock,
            output,
            refresh_mhz,
            session_store,
        },
        _ => usage(),
    }
}

fn die(msg: String) -> ! {
    say(&format!("nh-recorder: {msg}"));
    std::process::exit(1)
}

fn main() {
    saman::entry(|b| {
        if std::env::args().nth(1).as_deref() == Some("--virtual-pointer") {
            vpointer::run();
        }
        let args = parse_args();
        let profile = Profile::load(b, &args.profile).unwrap_or_else(|e| die(format!("{e:?}")));
        let mut event_loop: EventLoop<State> =
            EventLoop::try_new().unwrap_or_else(|e| die(e.to_string()));
        let handle = event_loop.handle();

        let display: Display<State> = Display::new().unwrap_or_else(|e| die(e.to_string()));
        let mut state = State::new(
            &display.handle(),
            &profile,
            args.clock,
            args.output,
            args.refresh_mhz,
            event_loop.get_signal(),
            handle.clone(),
        );
        if let Some(path) = args.session_store.clone() {
            state
                .extras
                .use_store(b, path)
                .unwrap_or_else(|e| die(format!("{e:?}")));
        }

        // the Wayland display and its listening socket; the display is shared with the restart's kick below
        let display = std::rc::Rc::new(std::cell::RefCell::new(display));
        let display_fd = {
            use std::os::fd::{AsFd, AsRawFd};
            display.borrow().as_fd().as_raw_fd()
        };
        let d = display.clone();
        handle
            .insert_source(
                // SAFETY: the display's poll descriptor lives as long as the display, which this source's closure keeps
                Generic::new(
                    unsafe { std::os::fd::BorrowedFd::borrow_raw(display_fd) },
                    Interest::READ,
                    Mode::Level,
                ),
                move |_, _, state| {
                    d.borrow_mut().dispatch_clients(state).unwrap();
                    crate::dnd::enter_origin(state);
                    Ok(PostAction::Continue)
                },
            )
            .unwrap_or_else(|e| die(e.to_string()));
        // a restart's killed clients are cleaned up (their sockets closed) at once, not at the next dispatch that some
        // client's request starts
        let (kick, kick_source) = calloop::ping::make_ping().unwrap_or_else(|e| die(e.to_string()));
        let d = display.clone();
        handle
            .insert_source(kick_source, move |_, _, state| {
                if let Some(id) = state.restart.killed.take() {
                    let _client_gone = d.borrow_mut().backend().dispatch_single_client(state, id);
                }
            })
            .unwrap_or_else(|e| die(e.to_string()));
        state.restart.kick = Some(kick);
        state.restart.configure(
            &args.socket,
            &args.profile,
            profile,
            args.output,
            args.refresh_mhz,
        );
        restart::listen(&mut state).unwrap_or_else(|e| die(format!("{e:?}")));

        // the control socket
        let _first_run = eitri::fs::remove_file(b, &args.control);
        let listener =
            eitri::socket::listen_unix(b, &args.control).unwrap_or_else(|e| die(e.to_string()));
        listener.set_nonblocking(true).unwrap();
        let conn_handle = handle.clone();
        handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                move |_, listener, _| {
                    while let Ok((stream, _)) = listener.accept() {
                        add_control_connection(&conn_handle, stream);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .unwrap_or_else(|e| die(e.to_string()));

        // SIGTERM / SIGINT end the loop
        let stop = event_loop.get_signal();
        handle
            .insert_source(
                Signals::new(&[Signal::SIGTERM, Signal::SIGINT])
                    .unwrap_or_else(|e| die(e.to_string())),
                move |_, _, _| stop.stop(),
            )
            .unwrap_or_else(|e| die(e.to_string()));

        // frame clock tick and ping timeouts
        // on a grid of the refresh period from the start: `ToDuration` counts from when the callback ran, so every wake-up's
        // latency added to the period and the stamps drifted slower than the refresh rate (more so under load)
        let frame = state.pacing.frame;
        let start = stund::Instant::now();
        let mono_start = std::time::Duration::from(
            smithay::utils::Clock::<smithay::utils::Monotonic>::new().now(),
        );
        let mut next = start + frame;
        // calloop's deadline timer wants a `std::time::Instant`, which no code reads the time from (the time standard):
        // each wake-up asks for the time left to the next grid point on the installed clock instead
        handle
            .insert_source(Timer::from_duration(frame), move |_, _, state| {
                state.tick(mono_start + (next - start));
                next += frame;
                TimeoutAction::ToDuration(next.saturating_duration_since(stund::Instant::now()))
            })
            .unwrap_or_else(|e| die(e.to_string()));

        announce("READY");

        event_loop
            .run(None, &mut state, |state| {
                wait::check(state);
                let _client_gone = state.display.flush_clients();
            })
            .unwrap_or_else(|e| die(e.to_string()));

        drop(event_loop);
        let runtime = stig::system_runtime_dir().unwrap_or_default();
        let _socket_may_be_gone = eitri::fs::remove_file(b, runtime.join(&args.socket));
        let _lock_may_be_gone =
            eitri::fs::remove_file(b, runtime.join(format!("{}.lock", args.socket)));
        let _control_may_be_gone = eitri::fs::remove_file(b, &args.control);
    })
    .unwrap_or_else(|e| panic!("{e}"));
}

fn add_control_connection(handle: &calloop::LoopHandle<'static, State>, stream: UnixStream) {
    if let Err(e) = stream.set_nonblocking(true) {
        annall::cli_err(&format!("nh-recorder: control connection: {e}")).unwrap_or_default();
    }
    let mut pending: Vec<u8> = Vec::new();
    let _registered = handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, state| {
            let mut buf = [0u8; 4096];
            loop {
                match (&**stream).read(&mut buf) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(n) => pending.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
            let stream_ref: &UnixStream = stream;
            while let Some(i) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                // the event loop's own thread, which no runtime owns: each command takes the blocking token
                match saman::entry(|b| control::handle(b, state, line, stream_ref)) {
                    Ok(Some(reply)) => control::write_reply(state, stream_ref, &reply),
                    Ok(None) => {}
                    Err(e) => {
                        annall::cli_err(&format!("nh-recorder: control command: {e}"))
                            .unwrap_or_default();
                    }
                }
            }
            Ok(PostAction::Continue)
        },
    );
}
