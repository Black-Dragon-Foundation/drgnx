//! The command line: `drgnx [PATH] [--profile NAME] [--no-ensure] [--default-chrome]`, and `drgnx scene NAME --out DIR`.

use crate::scene::SceneArgs;
use std::ffi::OsString;
use std::path::PathBuf;

/// What the command line asked for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// The folder or file to open: a file opens its project (`drgnx::project`).
    pub path: Option<PathBuf>,
    /// The profile (`dev`, `test`): its folders instead of the installed editor's (`stig`).
    pub profile: Option<String>,
    /// `--no-ensure`: do not start a hub when none runs (the editor uses one that does).
    pub no_ensure: bool,
    /// `drgnx scene NAME --out DIR`: draw a look scene and end, with no window.
    pub scene: Option<SceneArgs>,
    /// `--self-check`: test the parts a new editor needs (fonts, themes) with no window, and end.
    pub self_check: bool,
    /// `--default-chrome`: run only the chrome parts the editor ships, whatever the overrides folder holds.
    pub default_chrome: bool,
    /// `--announce-window`, which `drgnx` adds: write [`runstav::editor::WINDOW_OPEN`] on stdout when the window is open.
    pub announce_window: bool,
    /// `--detach-output`, which `drgnx` adds when it does not wait: after that line, stdout and stderr go to `/dev/null`.
    pub detach_output: bool,
    /// `--wait`: when an editor runs already, this process ends when the tab of its file closes there.
    pub wait: bool,
}

impl Args {
    /// The arguments after the program's name.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<Args> {
        let mut out = Args::default();
        let mut it = args.into_iter().peekable();
        if it.next_if(|a| a == "scene").is_some() {
            out.scene = Some(SceneArgs::parse(it)?);
            return Ok(out);
        }
        while let Some(a) = it.next() {
            if a == "--profile" {
                let name = it
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| villa::Error::invalid("--profile needs a profile's name."))?;
                out.profile = Some(name);
            } else if a == "--no-ensure" {
                out.no_ensure = true;
            } else if a == "--self-check" {
                out.self_check = true;
            } else if a == "--default-chrome" {
                out.default_chrome = true;
            } else if a == runstav::editor::ANNOUNCE_FLAG {
                out.announce_window = true;
            } else if a == runstav::editor::DETACH_FLAG {
                out.detach_output = true;
            } else if a == runstav::editor::WAIT_FLAG {
                out.wait = true;
            } else if a.to_str().is_some_and(|s| s.starts_with("--")) {
                return Err(villa::Error::invalid(format!(
                    "{} is not an option drgnx knows.",
                    a.to_string_lossy()
                )));
            } else if out.path.replace(PathBuf::from(&a)).is_some() {
                return Err(villa::Error::invalid("drgnx opens one file at a time."));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(a: &[&str]) -> villa::Result<Args> {
        Args::parse(a.iter().map(OsString::from))
    }

    #[test]
    fn a_path_and_a_profile() {
        let a = parse(&["notes.md", "--profile", "dev", "--no-ensure"]).unwrap();
        assert_eq!(a.path, Some(PathBuf::from("notes.md")));
        assert_eq!(a.profile.as_deref(), Some("dev"));
        assert!(a.no_ensure);
        assert_eq!(parse(&[]).unwrap(), Args::default());
    }

    #[test]
    fn the_self_check_flag() {
        assert!(parse(&["--self-check"]).unwrap().self_check);
        assert!(!parse(&[]).unwrap().self_check);
    }

    #[test]
    fn unknown_options_and_two_paths_are_refused() {
        assert!(parse(&["--frobnicate"]).is_err());
        assert!(parse(&["a", "b"]).is_err());
        assert!(parse(&["--profile"]).is_err());
    }
}
