//! Repository tasks, run as `cargo xtask <task>` (alias in `.cargo/config.toml`).

mod fix;
mod measure;
#[cfg(test)]
mod product_names;
mod sandbox;
mod standards;
mod wit;

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match args.next().as_deref() {
        Some("fix") => fix::cli(args.collect()),
        Some("measure") => measure::run(args.collect()),
        Some("standards") => standards::run(args.collect()),
        Some("test-sandbox") => sandbox::run(args.collect()),
        Some("wit-check") => wit::run(args.collect()),
        Some(other) => Err(villa::Error::invalid(format!(
            "unknown task `{other}`\n{USAGE}"
        ))),
        None => Err(villa::Error::invalid(USAGE)),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            annall::err_line(&format!("xtask: {e}"));
            ExitCode::from(2)
        }
    }
}

const USAGE: &str = "usage:
  cargo xtask fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run]
  cargo xtask measure <scenario> --out FILE [--base FILE] (--pid PID | --spawn CMD [ARGS])
  cargo xtask measure records_org_scale [--reps N] [--out FILE]
  cargo xtask standards [--write] [--changed FILE…] [--commit-msg MSGFILE FILE…]
  cargo xtask test-sandbox [NEXTEST ARGS…]
  cargo xtask wit-check [--root DIR] [--base REF]";
