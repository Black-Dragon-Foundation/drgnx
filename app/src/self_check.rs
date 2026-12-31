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
    languages(b)?;
    list(b)
}

/// The line of a release that has no list: the one who installs looks for it in the bundle's log.
const NO_LIST: &str = "no signed list in this build";

fn list(b: &saman::Blocking) -> villa::Result<()> {
    let Some(release) = skald::builtin::release_folder()
        .filter(|r| eitri::fs::is_dir(b, skald::builtin::download_texts(r)))
    else {
        return Ok(());
    };
    if !list_of(b, &release, skald::signature::RELEASE_KEYS)? {
        annall::cli_err(NO_LIST).unwrap_or_default();
    }
    Ok(())
}

/// A release with a list of extensions has one that drgnx takes: signed by one of KEYS, each text of the download has a
/// row, and each row of ours names the files that come with this download. False: the release has no list.
fn list_of(
    b: &saman::Blocking,
    release: &std::path::Path,
    keys: &[skald::signature::PublicKey],
) -> villa::Result<bool> {
    if !eitri::fs::is_file(b, release.join(skald::store::LIST)) {
        return Ok(false);
    }
    let refused = |why: String| {
        villa::Error::unavailable(format!(
            "the list of extensions that comes with the download is refused: {why}"
        ))
    };
    let taken = skald::store::open_list(b, release, keys, skald::list::Seen::default())
        .map_err(|e| refused(e.to_string()))?;
    let io = |e: std::io::Error| refused(e.to_string());
    for entry in eitri::fs::read_dir(b, skald::builtin::download_texts(release)).map_err(io)? {
        let text = entry.map_err(io)?.path();
        let id = text.file_name().unwrap_or_default().to_string_lossy();
        let Some(row) = taken.list.rows.iter().find(|r| r.id == id) else {
            return Err(refused(format!(
                "{id} comes with the download and has no row in the list"
            )));
        };
        if row.withdrawn.is_none()
            && skald::job::tree_hash(b, &text).ok().as_ref() != Some(&row.hash)
        {
            return Err(refused(format!("{id} has other files than the list names")));
        }
    }
    Ok(true)
}

/// A release brings its languages with the download: an editor that reads none from there is not kept. It reads the
/// download only, with no record of the user's (a user may have removed any language).
fn languages(b: &saman::Blocking) -> villa::Result<()> {
    let Some(release) = skald::builtin::release_folder()
        .filter(|r| eitri::fs::is_dir(b, skald::builtin::download_texts(r)))
    else {
        return Ok(());
    };
    let no_record = release.join("no-record");
    skald::builtin::open(b, &no_record, &no_record, Some(&release));
    if skald::builtin::file("rust", "queries/highlights.scm").is_none() {
        return Err(villa::Error::unavailable(
            "the languages that come with the download do not read",
        ));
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
    fn a_release_takes_only_a_list_that_names_all_its_texts() {
        use skald::signature::testkey;
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let release = d.path();
            let text = skald::builtin::download_texts(release).join("made-up");
            eitri::fs::create_dir_all(b, &text).unwrap();
            eitri::fs::write(b, text.join("pack.toml"), "x").unwrap();
            let hash = skald::job::tree_hash(b, &text).unwrap();
            let keys = [testkey::key()];
            assert!(!list_of(b, release, &keys).unwrap());
            let signed = |rows: &str| {
                let list = format!("schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n{rows}");
                eitri::fs::write(b, release.join(skald::store::LIST), &list).unwrap();
                let signature = testkey::sign(list.as_bytes());
                eitri::fs::write(b, release.join(skald::store::SIGNATURE), signature).unwrap();
            };
            let row = format!("[[extension]]\nid = \"made-up\"\nhash = \"{hash}\"\n");
            signed(&row);
            assert!(list_of(b, release, &keys).unwrap());
            // not one of our keys
            assert!(list_of(b, release, skald::signature::RELEASE_KEYS).is_err());
            signed("");
            let why = list_of(b, release, &keys).unwrap_err().to_string();
            assert!(why.contains("made-up comes with the download"), "{why}");
            signed(&row);
            eitri::fs::write(b, text.join("pack.toml"), "other").unwrap();
            assert!(list_of(b, release, &keys).is_err());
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
