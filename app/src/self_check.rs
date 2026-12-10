//! `drgnx --self-check`: what `ratatoskr update` runs on a new editor before it keeps the update. It is headless (no
//! window, no hub, no settings file): `stafr` finds a face for every text role of the shipped fonts, and `mot` reads a
//! built-in theme. It ends with exit 0, or exit 1 and one line that names the part that failed. (The grammars are the
//! hub's: its own check covers them.)

use kvardi::Scale;
use stafr::{FontSettings, Fonts, Role};
use std::process::ExitCode;

/// Run the check: the exit code, with the one line of a failure on stderr.
pub fn run(b: &saman::Blocking) -> ExitCode {
    match check(b) {
        Ok(()) => ExitCode::SUCCESS,
        Err(line) => {
            annall::cli_err(&format!("drgnx: self-check failed: {line}")).unwrap_or_default();
            ExitCode::FAILURE
        }
    }
}

/// The parts, in order; the first that fails names itself.
pub fn check(b: &saman::Blocking) -> villa::Result<()> {
    let settings = FontSettings::default();
    let fonts = Fonts::open(&settings)?;
    let scale = Scale::default();
    if let Some(line) = missing_face(|r| fonts.metrics(b, r, &scale).ascent.0) {
        return Err(villa::Error::unavailable(line));
    }
    if mot::Theme::builtin().is_empty() {
        return Err(villa::Error::internal("The editor has no built-in theme."));
    }
    Ok(())
}

/// The line for the first role of ROLES whose ASCENT is not above 0 (no face was found for it).
fn missing_face(ascent: impl Fn(Role) -> i32) -> Option<String> {
    Role::ALL
        .into_iter()
        .find(|r| ascent(*r) <= 0)
        .map(|r| format!("no font was found for the {} role", r.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_check_exits_0_headless_and_opens_no_window() {
        saman::entry(|b| {
            // no display, no hub and no settings here: the check needs none of them
            check(b).unwrap();
        })
        .unwrap();
    }

    #[test]
    fn self_check_names_a_missing_font_role() {
        let line = missing_face(|r| if r == Role::Code { 0 } else { 12 }).unwrap();
        assert!(line.contains("code"), "{line}");
        assert_eq!(missing_face(|_| 12), None);
    }
}
