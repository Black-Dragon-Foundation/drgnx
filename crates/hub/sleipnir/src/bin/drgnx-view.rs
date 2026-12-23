//! `drgnx-view`: what the runner puts in front of each test process of an output-keyed stage. A view is a Linux mount
//! namespace: `linux/view.rs` is the program there, and every other system refuses it by name.

#[cfg(target_os = "linux")]
#[path = "linux/view.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported/view.rs"]
mod imp;

fn main() -> std::process::ExitCode {
    imp::main()
}
