//! `drgnx-njosn`: the shim of the runner's recorder (docs/develop/njosn.md, "The shim"). The runner mounts it read-only into
//! a traced job's container, and the stage's command runs behind it:
//!
//! ```text
//! drgnx-njosn record [--sock PATH] [--nonce N] -- CMD…   install the filter, hand its fd to the helper, become CMD
//! ```
//!
//! Without a helper's socket CMD runs untraced; a filter that the helper did not take ends it with 125 and CMD does not
//! run. Errors are `annall`'s and the exec is `draugr`'s; the static build (musl) starts in any image.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use sleipnir::linux::podman::trace::SOCK_INSIDE;

const USAGE: u8 = 64;

/// `record [--sock PATH] [--nonce N] -- CMD…` as (socket, nonce, command); none: not that form.
fn parse(args: &[OsString]) -> Option<(PathBuf, u64, Vec<OsString>)> {
    let (first, mut rest) = args.split_first()?;
    if first != "record" {
        return None;
    }
    let (mut sock, mut nonce) = (PathBuf::from(SOCK_INSIDE), 0u64);
    while let Some((opt, tail)) = rest.split_first() {
        rest = tail;
        match opt.to_str()? {
            "--" => return (!rest.is_empty()).then(|| (sock, nonce, rest.to_vec())),
            "--sock" => {
                let (v, tail) = rest.split_first()?;
                sock = PathBuf::from(v);
                rest = tail;
            }
            "--nonce" => {
                let (v, tail) = rest.split_first()?;
                nonce = v.to_str()?.parse().ok()?;
                rest = tail;
            }
            _ => return None,
        }
    }
    None
}

pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // the process's main thread takes the token; the filter is installed on it and the command is exec'd from it
    saman::entry(|b| match parse(&args) {
        Some((sock, nonce, cmd)) => {
            let features = njosn::probe::kernel();
            let code = njosn::record::record_main(b, &sock, nonce, &features, &cmd);
            ExitCode::from(code.clamp(0, 255) as u8)
        }
        None => {
            annall::eline!("usage: drgnx-njosn record [--sock PATH] [--nonce N] -- CMD...");
            ExitCode::from(USAGE)
        }
    })
    .unwrap_or(ExitCode::from(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_record_form_names_a_command_after_the_dashes() {
        let (sock, nonce, cmd) =
            parse(&os(&["record", "--nonce", "7", "--", "cargo", "build"])).unwrap();
        assert_eq!(sock, PathBuf::from(SOCK_INSIDE));
        assert_eq!((nonce, cmd), (7, os(&["cargo", "build"])));
        assert!(parse(&os(&["record", "--", "x"])).is_some());
        assert!(parse(&os(&["record", "--nonce", "x", "--", "y"])).is_none());
        assert!(parse(&os(&["record", "--"])).is_none());
        assert!(parse(&os(&["run", "--", "x"])).is_none());
    }
}
