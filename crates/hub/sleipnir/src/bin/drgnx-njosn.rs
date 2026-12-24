//! `drgnx-njosn`: the shim of the runner's recorder. The recorder is Linux's (seccomp): `linux/njosn.rs` is the program
//! there, and every other system refuses it by name.

#[cfg(target_os = "linux")]
#[path = "linux/njosn.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported/njosn.rs"]
mod imp;

fn main() -> std::process::ExitCode {
    imp::main()
}
