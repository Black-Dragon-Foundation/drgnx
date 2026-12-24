//! Repository tasks, run as `cargo xtask <task>` (alias in `.cargo/config.toml`).

mod crate_alone;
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
    // a command line: no runtime owns this thread, so its tasks may block
    let result = saman::entry(|b| match args.next().as_deref() {
        Some("crate-alone") => crate_alone::run(b, args.collect()),
        Some("doc-summary") => standards::doc_summary(b),
        Some("fix") => fix::cli(b, args.collect()),
        Some("measure") => measure::run(b, args.collect()),
        Some("standards") => standards::run(b, args.collect()),
        Some("test-sandbox") => sandbox::run(b, args.collect()),
        Some("wit-check") => wit::run(b, args.collect()),
        Some(other) => Err(villa::Error::invalid(format!(
            "unknown task `{other}`\n{USAGE}"
        ))),
        None => Err(villa::Error::invalid(USAGE)),
    })
    .and_then(|r| r);
    match result {
        Ok(code) => code,
        Err(e) => {
            // the detail says where (the file and line that stopped a fix, the stderr of a tool that failed)
            match e.detail() {
                Some(detail) => annall::err_line(&format!("xtask: {e}\n{detail}")),
                None => annall::err_line(&format!("xtask: {e}")),
            }
            ExitCode::from(2)
        }
    }
}

const USAGE: &str = "usage:
  cargo xtask crate-alone [-p PACKAGE]...
  cargo xtask doc-summary
  cargo xtask fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run]
  cargo xtask measure <scenario> --out FILE [--base FILE] (--pid PID | --spawn CMD [ARGS])
  cargo xtask measure records_org_scale [--reps N] [--out FILE]
  cargo xtask standards [--write] [--changed FILE…] [--commit-msg MSGFILE FILE…]
  cargo xtask test-sandbox [NEXTEST ARGS…]
  cargo xtask wit-check [--root DIR] [--base REF]";
