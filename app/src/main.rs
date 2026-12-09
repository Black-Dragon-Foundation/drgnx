//! The drgnx editor's binary: `drgnx [PATH] [--profile NAME]`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let ran = saman::entry(|b| {
        drgnx::Args::parse(std::env::args_os().skip(1)).and_then(|args| drgnx::run(b, args))
    })
    .and_then(|r| r);
    match ran {
        Ok(code) => code,
        Err(e) => {
            annall::log_error(&e);
            annall::cli_err(&format!("drgnx: {e}")).unwrap_or_default();
            ExitCode::FAILURE
        }
    }
}
