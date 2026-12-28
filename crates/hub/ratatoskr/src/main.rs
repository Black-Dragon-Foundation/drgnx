//! `ratatoskr`: drgnx's agent runtime (docs/develop/hub.md).  The tokio runtime is built by hand, after the command
//! line is read (the commands that only talk to a hub never build one): multi-thread, two workers.  The same binary
//! answers to any name (`rtsk`), with one exception: started as `gleipnir-trace` (the link Gleipnir puts beside the
//! inner helper for per-step tracing, `gleipnir::TRACE_INSIDE`) it is that wrapper and nothing else.
//!
//! The command line and every command that needs no hub code are `kvedja`'s (`kvedja::run_client`); what is left here
//! needs the hub's own crates: `serve`, `status`, `doctor`, `restart`, the sandbox helpers and Hrafn's workers.

use holl::cli::{self, Command, Supervisor};
use holl::route::Route;
use holl::{doctor, idle, server, version};
use runstav::paths::Env;
use std::process::ExitCode;
use std::time::Duration;
use stofn::exit::Exit;

fn code(c: i32) -> ExitCode {
    ExitCode::from(u8::try_from(c).unwrap_or(1))
}

fn main() -> ExitCode {
    // the per-step wrapper of a traced shell step: before anything else, with no runtime and no thread
    let argv0 = std::env::args_os().next().unwrap_or_default();
    if std::path::Path::new(&argv0).file_name()
        == Some(std::ffi::OsStr::new(gleipnir::trace::WRAPPER_NAME))
    {
        return match saman::entry(|b| {
            gleipnir::trace::wrapper_main(b, std::env::args_os().collect())
        }) {
            Ok(c) => code(c),
            Err(e) => {
                annall::err_line(&format!("drgnx: cannot start: {e}"));
                ExitCode::from(Exit::CannotStart as u8)
            }
        };
    }
    let command = match holl::route::route(std::env::args_os().nth(1).as_deref()) {
        // no command word: a file, a folder, an option of the editor or nothing at all
        Route::Editor => return editor(),
        Route::Help => {
            annall::out_line(cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Route::Version => Command::Version { json: false },
        Route::Command => match cli::parse(std::env::args_os().skip(1)) {
            Ok(c) => c,
            Err(e) => {
                annall::err_line(&format!("drgnx: {e}\n{}", cli::USAGE));
                return ExitCode::from(Exit::Usage as u8);
            }
        },
    };
    // a long-lived process keeps few arenas, set before its first thread ([`draugr::heap`])
    if matches!(command, Command::Serve(_) | Command::Service { .. })
        && let Err(e) = draugr::heap::limit_arenas()
        && e.kind() != villa::Kind::Unavailable
    {
        annall::err_line(&format!("drgnx: {}", e.message()));
    }
    // no runtime owns this thread yet: the commands get its token
    match saman::entry(|b| run(b, command)) {
        Ok(c) => c,
        Err(e) => {
            annall::err_line(&format!("drgnx: cannot start: {e}"));
            ExitCode::from(Exit::CannotStart as u8)
        }
    }
}

/// The editor, the `drgnx-editor` beside this program, takes this process over with the same arguments.
fn editor() -> ExitCode {
    if let Ok(exe) = std::env::current_exe() {
        let editor = exe.with_file_name(holl::update::editor::BIN);
        let err = draugr::exec(&draugr::Spec {
            program: editor.clone(),
            args: std::env::args_os().skip(1).collect(),
            env: stig::vars(),
            cwd: None,
            stdin_null: false,
            pass_fds: Vec::new(),
            new_session: false,
        });
        if err.kind() != std::io::ErrorKind::NotFound {
            annall::err_line(&format!("drgnx: cannot run {}: {err}", editor.display()));
            return ExitCode::from(Exit::CannotStart as u8);
        }
    }
    annall::err_line("drgnx: this build has no editor");
    ExitCode::FAILURE
}

/// COMMAND on the main thread, B its token: `kvedja`'s commands, then the ones that need the hub's crates.
fn run(b: &saman::Blocking, command: Command) -> ExitCode {
    let command = match kvedja::run_client(b, command, version::build_id()) {
        Ok(done) => return done,
        Err(command) => *command,
    };
    match command {
        Command::Status { json } => code(doctor::status(b, &Env::process(), json)),
        Command::Doctor { json } => code(doctor::doctor(b, &Env::process(), json)),
        Command::SandboxCheck(args) => code(holl::sandbox::check_command(b, args)),
        Command::Restart => code(doctor::restart(b, &Env::process())),
        // Before any thread or runtime exists: the helper asserts it is single-threaded. Not Linux: it exits 125 with
        // "the inner helper is Linux only" (Android: no backend; apps get no user namespaces; fails closed).
        Command::SandboxInner { args } => code(gleipnir::inner::inner_main(args.into_iter())),
        // The relay builds its own single-threaded runtime; it refuses to start under another parent than its
        // `--parent-pid`.
        Command::Relay { args } => code(gleipnir::net::relay::main(args.into_iter())),
        // Hrafn's embed worker: threads of its own (stdin, the CPU path's pool), never a tokio runtime.
        // A fetched pack's grammar in its own process: stdin and stdout are the whole interface.
        Command::HrafnParse {
            lib,
            grammar,
            sha256,
        } => code(hrafn::chunk::worker::serve(
            b,
            &lib,
            &grammar,
            &sha256,
            &mut std::io::stdin().lock(),
            &mut annall::raw_out(),
        )),
        Command::EmbedWorker(args) => code(muninn::search::worker::run(b, args)),
        Command::Service {
            name,
            dir,
            socket,
            stores,
        } => match holl::service_child::run(&name, &dir, &socket, stores) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                annall::err_line(&format!("drgnx service: {}", e.message()));
                ExitCode::from(Exit::Usage as u8)
            }
        },
        // Test builds only: one command under the sandbox, judged by its --result file.
        #[cfg(feature = "test-hooks")]
        Command::SandboxRun(args) => code(holl::sandbox::run(b, args)),
        // Test builds only: the mock language server for the lsp-command debug rows.
        #[cfg(feature = "test-hooks")]
        Command::DebugLspMock { mode, arg } => {
            code(holl::debug::lsp_mock::main(&mode, arg.as_deref()))
        }
        // Test builds only: the mock debug adapter on stdio.
        #[cfg(feature = "test-hooks")]
        Command::DebugMock { script } => holl::debug::mock_main(b, &script),
        Command::Serve(args) => serve(args),
        // `kvedja::run_client` ran every other command: none is left to reach this arm
        other => {
            annall::err_line(&format!("drgnx: no way to run {other:?}"));
            ExitCode::from(Exit::Usage as u8)
        }
    }
}

/// The hub, on the process's runtime: built here, at the program's top, where no runtime owns the thread (so it takes no
/// token: nothing under it is a blocking step of a caller's).
fn serve(args: cli::ServeArgs) -> ExitCode {
    let supervisor = args.supervisor;
    let runtime = match saman::Executor::tuned(2, |_builder| {
        // the virtual clock's look at the workers: a parked worker holds no deferred wake
        #[cfg(feature = "test-hooks")]
        _builder
            .on_thread_park(holl::clock::worker_parks)
            .on_thread_unpark(holl::clock::worker_unparks);
    }) {
        Ok(r) => r,
        Err(e) => {
            annall::err_line(&format!("drgnx: cannot start: no async runtime: {e}"));
            return ExitCode::from(Exit::CannotStart as u8);
        }
    };
    let exit = runtime.block_on(server::run(args));
    runtime.shutdown_timeout(Duration::from_secs(1));
    match (exit, supervisor) {
        // nothing supervises this hub: run the binary at the path resolved at start again
        (Exit::Restart, Supervisor::SelfDetached) => reexec(),
        // launchd restarts on every non-zero exit, so only 75 and a crash may reach it
        (Exit::CannotStart | Exit::Usage | Exit::AnotherHub, Supervisor::Launchd) => {
            annall::err_line(&format!(
                "drgnx: exit {} mapped to 0 for launchd (the reason is in the hub's log)",
                exit as u8
            ));
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(exit as u8),
    }
}

/// Replace this process with the binary at the path resolved at start, the same arguments.  The lock was kept open
/// across this call and goes with the exec (every descriptor is close-on-exec); only a failed exec returns.
fn reexec() -> ExitCode {
    let Some(exe) = idle::start_exe() else {
        annall::err_line("drgnx: cannot restart: no resolved executable path");
        return ExitCode::from(Exit::CannotStart as u8);
    };
    let mut env: Vec<_> = stig::vars()
        .into_iter()
        .filter(|(k, _)| k != holl::lock::RESTARTED)
        .collect();
    env.push((holl::lock::RESTARTED.into(), "1".into()));
    let err = draugr::exec(&draugr::Spec {
        program: exe.to_path_buf(),
        args: std::env::args_os().skip(1).collect(),
        env,
        cwd: None,
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    });
    annall::err_line(&format!(
        "drgnx: cannot execute {} again: {err}",
        exe.display()
    ));
    ExitCode::from(Exit::CannotStart as u8)
}
