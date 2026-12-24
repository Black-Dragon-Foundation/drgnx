//! The view's program where there is no view.

use std::process::ExitCode;

pub fn main() -> ExitCode {
    annall::eline!("drgnx view: a view needs Linux's mount namespaces");
    ExitCode::from(1)
}
