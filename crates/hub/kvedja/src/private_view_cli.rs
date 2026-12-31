//! `private-view serve`: the server of one chat's private view (`skyggna::private_view`), a process of its own that the
//! hub starts. Linux only.

use std::path::PathBuf;

/// `private-view …`.
#[derive(Debug, PartialEq, Eq)]
pub struct PrivateViewCommand {
    /// The folder that is served.
    pub root: PathBuf,
    /// The folder it is mounted on.
    pub at: PathBuf,
}

const USAGE: &str = "private-view takes serve --root R --at A";

fn usage() -> villa::Error {
    villa::Error::invalid(USAGE)
}

/// The arguments after `private-view`.
pub fn parse(args: impl Iterator<Item = std::ffi::OsString>) -> villa::Result<PrivateViewCommand> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let mut p = lexopt::Parser::from_args(args);
    match p.next().map_err(e)? {
        Some(Value(v)) if v == "serve" => {}
        _ => return Err(usage()),
    }
    let (mut root, mut at) = (None, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("root") => root = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("at") => at = Some(PathBuf::from(p.value().map_err(e)?)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    match (root, at) {
        (Some(root), Some(at)) => Ok(PrivateViewCommand { root, at }),
        _ => Err(usage()),
    }
}

/// Run it.
#[cfg(target_os = "linux")]
pub fn run(b: &saman::Blocking, command: &PrivateViewCommand) -> villa::Result<()> {
    skyggna::private_view::run(b, &command.root, &command.at)
}

/// No mount here: a chat on a Mac hides private files by its sandbox profile.
#[cfg(not(target_os = "linux"))]
pub fn run(_: &saman::Blocking, _: &PrivateViewCommand) -> villa::Result<()> {
    Err(villa::Error::invalid("private-view is Linux only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_view_takes_both_folders() {
        let args = |words: &[&str]| parse(words.iter().map(std::ffi::OsString::from));
        let got = args(&["serve", "--root", "/p", "--at", "/v"]).unwrap();
        assert_eq!((got.root, got.at), ("/p".into(), "/v".into()));
        assert!(args(&["serve", "--root", "/p"]).is_err());
        assert!(args(&["mount"]).is_err());
    }
}
