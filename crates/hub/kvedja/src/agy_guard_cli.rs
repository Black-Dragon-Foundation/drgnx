//! `agy-guard check` and `agy-guard serve`: the guard of the one keyring entry of an Antigravity CLI session
//! (`skyggna::agyguard`), a process of its own that the hub starts. Linux only.

use std::path::PathBuf;

/// `agy-guard …`.
#[derive(Debug, PartialEq, Eq)]
pub enum AgyGuardCommand {
    /// Print whether the entry can be served now.
    Check,
    /// Serve the entry on a socket of the session's own.
    Serve {
        socket: PathBuf,
        program: PathBuf,
        wrappers: Vec<PathBuf>,
    },
}

const USAGE: &str = "agy-guard takes check, or serve --socket S --program P [--wrapper W]...";

fn usage() -> villa::Error {
    villa::Error::invalid(USAGE)
}

/// The arguments after `agy-guard`.
pub fn parse(args: impl Iterator<Item = std::ffi::OsString>) -> villa::Result<AgyGuardCommand> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let mut p = lexopt::Parser::from_args(args);
    let sub = match p.next().map_err(e)? {
        Some(Value(v)) => v.string().map_err(e)?,
        _ => return Err(usage()),
    };
    let (mut socket, mut program, mut wrappers) = (None, None, Vec::new());
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("socket") => socket = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("program") => program = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("wrapper") => wrappers.push(PathBuf::from(p.value().map_err(e)?)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    match (sub.as_str(), socket, program) {
        ("check", None, None) if wrappers.is_empty() => Ok(AgyGuardCommand::Check),
        ("serve", Some(socket), Some(program)) => Ok(AgyGuardCommand::Serve {
            socket,
            program,
            wrappers,
        }),
        _ => Err(usage()),
    }
}

/// Run it.
#[cfg(target_os = "linux")]
pub fn run(b: &saman::Blocking, command: AgyGuardCommand) -> villa::Result<()> {
    match command {
        AgyGuardCommand::Check => {
            annall::out_line(skyggna::agyguard::process::check());
            Ok(())
        }
        AgyGuardCommand::Serve {
            socket,
            program,
            wrappers,
        } => skyggna::agyguard::process::run(b, &socket, &program, &wrappers),
    }
}

/// No Secret Service here.
#[cfg(not(target_os = "linux"))]
pub fn run(_: &saman::Blocking, _: AgyGuardCommand) -> villa::Result<()> {
    Err(villa::Error::invalid("agy-guard is Linux only"))
}
