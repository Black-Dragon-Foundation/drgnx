//! `drgnx-term --socket PATH [--cols N] [--rows N] [--cell W,H] [--window N] [--dir DIR] -- PROGRAM [ARGS...]`
//!
//! Runs PROGRAM on a new PTY with this process's environment and serves the hub on PATH (a Unix socket it creates).
//! The hub starts it (docs/develop/terminal.md, "The worker"); it is not meant to be run by hand. Logs go to stderr at
//! `DRGNX_TERM_LOG` (error, warn, info, debug or trace; default info) and never carry the program's bytes.

#[cfg(not(feature = "ghostty"))]
fn main() -> std::process::ExitCode {
    if let Err(e) =
        annall::cli_err("drgnx-term: built without the terminal engine (feature `ghostty`)")
    {
        tracing::debug!(error = %e, "stderr is gone");
    }
    std::process::ExitCode::from(78)
}

#[cfg(feature = "ghostty")]
fn main() {
    saman::entry(|b| match serve(b) {
        Ok((code, signal)) => annall::end(b, code.unwrap_or(128 + signal.unwrap_or(0))),
        Err(e) => {
            let said = match e.detail() {
                Some(d) => format!("drgnx-term: {e} ({d})"),
                None => format!("drgnx-term: {e}"),
            };
            if let Err(e) = annall::cli_err(&said) {
                tracing::debug!(error = %e, "stderr is gone");
            }
            annall::end(b, 1);
        }
    })
    .unwrap_or_else(|e| panic!("{e}"));
}

#[cfg(feature = "ghostty")]
fn serve(b: &saman::Blocking) -> villa::Result<glugg::run::Exit> {
    use glugg::{pty, worker};

    let level = match stig::var("DRGNX_TERM_LOG").as_deref() {
        Some("error") => tracing::Level::ERROR,
        Some("warn") => tracing::Level::WARN,
        Some("debug") => tracing::Level::DEBUG,
        Some("trace") => tracing::Level::TRACE,
        _ => tracing::Level::INFO,
    };
    // the hub keeps a worker's stderr in a log of its own: the events go there, not to the state log
    let _log = annall::init(
        b,
        annall::LogConfig {
            level,
            sink: annall::Sink::Stderr,
        },
    )?;
    ghostty_vt_sys::ghostty_vt_check()?;

    let mut args = std::env::args().skip(1);
    let mut opts = worker::Opts::default();
    let (mut socket, mut dir) = (None, ".".to_owned());
    let mut command = Vec::new();
    while let Some(a) = args.next() {
        let bad = |what: &str| villa::Error::invalid(format!("{what}."));
        let mut val = || {
            args.next()
                .ok_or_else(|| villa::Error::invalid(format!("{a} needs a value.")))
        };
        match a.as_str() {
            "--socket" => socket = Some(val()?),
            "--cols" => opts.cols = val()?.parse().map_err(|_| bad("--cols needs a number"))?,
            "--rows" => opts.rows = val()?.parse().map_err(|_| bad("--rows needs a number"))?,
            "--window" => {
                opts.window = val()?.parse().map_err(|_| bad("--window needs a number"))?;
                opts.scrollback = opts.window;
            }
            "--cell" => {
                let v = val()?;
                let (w, h) = v.split_once(',').ok_or_else(|| bad("--cell needs W,H"))?;
                opts.cell_px = (
                    w.parse().map_err(|_| bad("--cell needs W,H"))?,
                    h.parse().map_err(|_| bad("--cell needs W,H"))?,
                );
            }
            "--dir" => dir = val()?,
            "--" => {
                command = args.by_ref().collect();
                break;
            }
            _ => return Err(villa::Error::invalid(format!("Unknown argument {a}."))),
        }
    }
    let socket = socket.ok_or_else(|| villa::Error::invalid("--socket is required."))?;
    let (program, rest) = command
        .split_first()
        .ok_or_else(|| villa::Error::invalid("There is no program after --."))?;
    let listener = glugg::run::listen(b, std::path::Path::new(&socket))
        .map_err(|e| villa::Error::from(e).with_detail(socket.clone()))?;
    // `std::env::vars` panics on a non-UTF-8 pair; this keeps the pairs that are text
    let env: Vec<(String, String)> = stig::vars()
        .into_iter()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let size = pty::winsize(opts.cols, opts.rows, opts.cell_px);
    let pty = pty::Pty::spawn(b, program, rest, &dir, &env, size)
        .map_err(|e| villa::Error::from(e).with_detail(program.clone()))?;
    // the canvases beside the socket, in the user's own term directory: `<id>.img/`
    opts.img_dir = Some(std::path::Path::new(&socket).with_extension("img"));
    let worker = worker::Worker::new(b, &opts)?;
    let exit = glugg::run::run(b, worker, pty, None, Some(listener)).map_err(villa::Error::from);
    glugg::removed(eitri::fs::remove_file(b, &socket), "the worker's socket");
    exit
}
