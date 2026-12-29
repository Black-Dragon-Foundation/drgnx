//! The names of the hidden files that the hub writes beside a mirror, a record file of the user: the swap file of a render
//! (`.NAME.mirror-swap`) and the saves of the user that it keeps (`.NAME.mirror-save-1`, `-2` and so on).  Each holds a
//! text of its file, so the deny list judges it by its file too ([`crate::deny::DenyList::check`]).  Only the mirrors
//! write, move and remove these files (`stjorn::records::mirror`).

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const SWAP: &str = ".mirror-swap";
/// Its number follows.
const SAVE: &str = ".mirror-save-";

/// The swap file of the file at PATH.
pub fn swap(path: &Path) -> PathBuf {
    beside(path, SWAP)
}

/// The file of the Nth save that is kept beside the file at PATH.
pub fn save(path: &Path, n: u32) -> PathBuf {
    beside(path, &format!("{SAVE}{n}"))
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(end);
    path.with_file_name(name)
}

/// The file whose text the hidden file at PATH holds; none when PATH has no such name.
pub fn file_of(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.as_bytes().strip_prefix(b".")?;
    let file = before(name, SWAP).or_else(|| {
        let digits = name.iter().rev().take_while(|c| c.is_ascii_digit()).count();
        let numbered = (digits > 0).then(|| &name[..name.len() - digits])?;
        before(numbered, SAVE)
    })?;
    (!file.is_empty()).then(|| path.with_file_name(OsStr::from_bytes(file)))
}

/// NAME without END; the case does not count, because it does not on every disk.
fn before<'a>(name: &'a [u8], end: &str) -> Option<&'a [u8]> {
    let (file, tail) = name.split_at(name.len().checked_sub(end.len())?);
    tail.eq_ignore_ascii_case(end.as_bytes()).then_some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pattern A. A hidden name leads back to its file, whatever the file's name is, and no other name does.
    #[test]
    fn a_hidden_name_leads_back_to_its_file() {
        for name in [
            "a.md",
            ".a",
            "a b",
            "a.mirror-save-3",
            ".a.md.mirror-swap",
            "9",
        ] {
            let file = Path::new("/o/docs").join(name);
            for hidden in [swap(&file), save(&file, 1), save(&file, 120)] {
                assert_eq!(file_of(&hidden), Some(file.clone()), "{hidden:?}");
            }
        }
        let odd = Path::new("/o/docs").join(OsStr::from_bytes(b"a\xff.md"));
        assert_eq!(file_of(&swap(&odd)), Some(odd));
        assert_eq!(
            save(Path::new("/o/a.md"), 2),
            Path::new("/o/.a.md.mirror-save-2")
        );
        for other in [
            "/o/a.md",
            "/o/a.md.mirror-swap",
            "/o/.a.md.mirror-save-",
            "/o/.a.md.mirror-save-1b",
            "/o/.mirror-swap",
            "/o/.mirror-save-1",
            "/o/..mirror-swap",
            "/o/..mirror-save-1",
            "/",
        ] {
            assert_eq!(file_of(Path::new(other)), None, "{other}");
        }
    }
}
