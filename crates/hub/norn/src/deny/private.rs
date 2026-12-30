//! What is private for a door that gives out the text of a file, without git: a file with the name of a secret, judged
//! from its checkout, and a file of the user's deny list. `files/private` and the chats' reads both ask it
//! ([`why_private`]); there is no second rule.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Why PATH is private: its name is one of a secret file, or LISTED, the deny list's reason for it
/// ([`super::DenyList::refusal`]), says so. A caller with no list to ask gives none here and refuses by its own rule.
pub fn why_private(b: &saman::Blocking, path: &Path, listed: Option<String>) -> Option<String> {
    secret_name(b, path)
        .then(|| "a file with the name of a secret".to_owned())
        .or(listed)
}

/// Whether PATH, as written or as [`names`] gives it (a link leads to its file), has the name of a secret file. Where a
/// name is in a checkout, it is judged from the checkout's own folder.
fn secret_name(b: &saman::Blocking, path: &Path) -> bool {
    let mut all = vec![path.to_path_buf()];
    all.extend(names(b, path).unwrap_or_default());
    all.iter().any(|name| {
        let whole = stig::secret::named(&name.to_string_lossy());
        let file = name.file_name().unwrap_or_default().to_string_lossy();
        let configured = stig::secret::CONFIGURED.contains(&file.to_lowercase().as_str());
        let top = top_of(b, name);
        let from = |dir: Option<&Path>| dir.and_then(|d| name.strip_prefix(d).ok());
        match (from(top), from(top.and_then(Path::parent))) {
            // from the checkout's top (an `auth.json` there), and with its folder (a tool's settings folder); the
            // folders above that say nothing of a project's own data
            (Some(rel), Some(with)) => {
                [rel, with]
                    .iter()
                    .any(|p| stig::secret::named(&p.to_string_lossy()))
                    || (whole && !configured)
            }
            // in no checkout: nothing says that it is a project's data
            _ => whole || configured,
        }
    })
}

/// The nearest folder above NAME that holds a `.git`.
pub fn top_of<'a>(b: &saman::Blocking, name: &'a Path) -> Option<&'a Path> {
    name.ancestors()
        .skip(1)
        .find(|d| eitri::fs::present(b, d.join(".git")))
}

/// PATH as git may name it: in the true folder, and, when it is a link, the file that it leads to. An error when the disk
/// does not say.
pub fn names(b: &saman::Blocking, path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(Vec::new());
    };
    let truly = |p: &Path| match eitri::fs::canonicalize(b, p) {
        Ok(p) => Ok(Some(p)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    // a folder that is not there yet is named from the nearest one that is, with its links resolved
    let mut folder = dir.to_path_buf();
    for at in dir.ancestors() {
        if let Some(there) = truly(at)? {
            let rest = dir.strip_prefix(at).unwrap_or(Path::new(""));
            folder = there.components().chain(rest.components()).collect();
            break;
        }
    }
    let mut out = vec![folder.join(name)];
    out.extend(truly(path)?.filter(|p| *p != out[0]));
    Ok(out)
}
