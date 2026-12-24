//! The recorder's shim where there is no recorder.

use std::process::ExitCode;

pub fn main() -> ExitCode {
    annall::eline!("drgnx-njosn: the recorder runs only on Linux (seccomp)");
    ExitCode::from(2)
}
