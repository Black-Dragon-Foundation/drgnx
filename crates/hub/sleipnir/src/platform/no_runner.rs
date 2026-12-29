//! The modes that need the `runner` feature, in a build without it: each says so and exits.

use std::process::ExitCode;

pub fn setup_io(_b: &saman::Blocking, _root: &str) -> ExitCode {
    refuse("setup io")
}

pub fn serve(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    refuse("serve")
}

pub fn watchdog(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    refuse("watchdog")
}

pub fn bench(_b: &saman::Blocking, _root: &str, _image: &str) -> ExitCode {
    refuse("bench")
}

pub fn tools(_b: &saman::Blocking, _root: &str, _pins: &[&str]) -> ExitCode {
    refuse("tools")
}

fn refuse(mode: &str) -> ExitCode {
    annall::eline!("sleipnir {mode}: built without the runner feature");
    ExitCode::from(2)
}
