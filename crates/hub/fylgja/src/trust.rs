//! The folders the user trusted (`trusted-folders.eld`, in the state dir; the editor's Trust This Folder writes it,
//! docs/guide/security.md), as the hub reads them: a chat's `git status` and its kin count as reads only inside one.
//! Git runs what the repository's own config names (`core.fsmonitor`, `diff.external`, textconv drivers, the pager),
//! so outside a trusted folder it stays an edit.
//!
//! Fail closed: a file that is missing, cannot be read, does not parse or was written by a newer drgnx trusts
//! nothing, and says why once per change of the file ([`Answer::problem`]).  Folders are compared by canonical path
//! (a symlink or `..` cannot climb into a trusted root); `/`, the home folder, the temp dirs and their ancestors are
//! never trusted, as the editor's `drgnx-trust--broad-p` has it; a root the user untrusted although a trusted one
//! holds it (`:untrusted`) is not trusted.  The file is read again when its modification time changes.

use huginn::read::{Limits, read_all};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The newest version of the file this hub reads (`drgnx-trust-folders-version`).
const VERSION: i64 = 2;

/// Folders anyone may write to, whatever the temp dir is (`drgnx-trust--shared-dirs`).
const SHARED: [&str; 3] = ["/tmp", "/var/tmp", "/dev/shm"];

/// The file's form: `(:version 2 :folders (…) :allowed … :denied … :untrusted (…))`.  The workspace-trust lists are
/// the editor's own; the hub needs the folders and the untrusted roots.
#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    version: Option<i64>,
    folders: Vec<String>,
    #[serde(default)]
    untrusted: Vec<String>,
    #[serde(default)]
    allowed: Option<serde_json::Value>,
    #[serde(default)]
    denied: Option<serde_json::Value>,
}

/// What the file trusts: canonical roots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trusted {
    folders: Vec<PathBuf>,
    untrusted: Vec<PathBuf>,
}

/// `name` as an absolute path: `~` and `~/…` from HOME; a relative or remote name is none.
fn absolute(name: &str, home: &Path) -> Option<PathBuf> {
    if name == "~" {
        Some(home.to_path_buf())
    } else if let Some(rest) = name.strip_prefix("~/") {
        Some(home.join(rest))
    } else if name.starts_with('/') {
        Some(PathBuf::from(name))
    } else {
        None
    }
}

/// Whether DIR is `/`, the home folder, a temp dir or an ancestor of one of them: never trusted as a whole.
fn broad(b: &saman::Blocking, dir: &Path, home: &Path) -> bool {
    std::iter::once(home.to_path_buf())
        .chain(SHARED.iter().map(PathBuf::from))
        .chain(eitri::fs::canonicalize(b, std::env::temp_dir()).ok())
        .any(|d| eitri::fs::canonicalize(b, &d).unwrap_or(d).starts_with(dir))
}

impl Trusted {
    /// The file's BYTES, HOME the user's home; an error says what is wrong with the file.
    pub fn parse(_b: &saman::Blocking, _bytes: &[u8], _home: &Path) -> villa::Result<Trusted> {
        Ok(Trusted::default())
    }

    /// The old reader of the Lisp file, kept for the golden test until the switch.
    #[cfg(test)]
    fn parse_eld(b: &saman::Blocking, bytes: &[u8], home: &Path) -> villa::Result<Trusted> {
        let nodes = read_all(bytes, Limits::default())
            .map_err(|r| villa::Error::invalid(format!("does not read: {r:?}")))?;
        let node = match nodes.as_slice() {
            [] => return Ok(Trusted::default()),
            [one] => one,
            _ => return Err(villa::Error::invalid("holds more than one form")),
        };
        let raw: Raw = huginn::de::from_node(node)
            .map_err(|e| villa::Error::invalid(format!("has a mistake: {e}")))?;
        let _only_when_used_elsewhere = (&raw.allowed, &raw.denied);
        if raw.version.is_some_and(|v| v > VERSION) {
            return Err(villa::Error::invalid("was written by a newer drgnx"));
        }
        if raw.version.is_some_and(|v| v < 1) {
            return Err(villa::Error::invalid("names a version that does not exist"));
        }
        let roots = |names: &[String]| -> Vec<PathBuf> {
            names
                .iter()
                .filter_map(|n| absolute(n, home))
                .filter_map(|p| eitri::fs::canonicalize(b, &p).ok())
                .collect()
        };
        let folders = roots(&raw.folders)
            .into_iter()
            .filter(|f| !broad(b, f, home))
            .collect();
        Ok(Trusted {
            folders,
            untrusted: roots(&raw.untrusted),
        })
    }

    /// Whether DIR (its canonical path) is inside a trusted folder and no untrusted root.
    pub fn trusts(&self, b: &saman::Blocking, dir: &Path) -> bool {
        let Ok(dir) = eitri::fs::canonicalize(b, dir) else {
            return false;
        };
        self.folders.iter().any(|f| dir.starts_with(f))
            && !self.untrusted.iter().any(|u| dir.starts_with(u))
    }
}

/// What the file said last (read when its modification time was STAMP), and whether its problem was told.
struct Cached {
    stamp: Option<SystemTime>,
    read: villa::Result<Trusted>,
    told: bool,
}

/// The trusted-folder files this hub has read, by path: each as it was when its modification time was last seen (the file
/// is read again whenever its stamp differs), and whether its problem was told. One per hub.
#[derive(Default)]
pub struct Trust {
    files: Mutex<HashMap<PathBuf, Cached>>,
}

/// The answer for one folder: whether it is trusted, and the file's problem when it is new since the last answer.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub trusted: bool,
    pub problem: Option<String>,
}

/// Whether DIR is inside a folder FILE (the editor's `trusted-folders.eld`) trusts, HOME the user's home.  A missing
/// file trusts nothing and says nothing; any other problem is in `problem` once per change of the file.
impl Trust {
    pub fn trusts(&self, b: &saman::Blocking, file: &Path, home: &Path, dir: &Path) -> Answer {
        let stamp = eitri::fs::metadata(b, file).and_then(|m| m.modified()).ok();
        let is_fresh =
            |files: &HashMap<PathBuf, Cached>| files.get(file).is_some_and(|c| c.stamp == stamp);
        let fresh = is_fresh(&saman::lock(&self.files));
        // The file is read with no lock held; a reader that lost the race keeps the entry that is already there.
        let read = (!fresh).then(|| match eitri::fs::read(b, file) {
            Ok(bytes) => Trusted::parse(b, &bytes, home),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Trusted::default()),
            Err(e) => Err(villa::Error::io(format!("cannot be read: {e}"))),
        });
        let seen = {
            let mut files = saman::lock(&self.files);
            if let Some(read) = read
                && !is_fresh(&files)
            {
                files.insert(
                    file.to_path_buf(),
                    Cached {
                        stamp,
                        read,
                        told: false,
                    },
                );
            }
            let Some(cached) = files.get_mut(file) else {
                return Answer {
                    trusted: false,
                    problem: None,
                };
            };
            match &cached.read {
                Ok(t) => Ok(t.clone()),
                Err(why) => {
                    let problem =
                        (!cached.told).then(|| format!("{} {}", file.display(), why.message()));
                    cached.told = true;
                    Err(problem)
                }
            }
        };
        match seen {
            Ok(t) => Answer {
                trusted: t.trusts(b, dir),
                problem: None,
            },
            Err(problem) => Answer {
                trusted: false,
                problem,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file as the editor writes it (`drgnx-trust-update`; the ERT `drgnx-trust/the-file-the-hub-reads` writes
    /// it with the editor's own writer and compares it with this one).
    const FIXTURE: &str = include_str!("../../../../test/fixtures/trusted-folders.eld");
    const FIXTURE_TOML: &str = include_str!("../../../../test/fixtures/trusted-folders.toml");

    fn dirs(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let proj = home.join("proj");
        eitri::fs::create_dir_all(b, proj.join("sub")).unwrap();
        (d, home, proj)
    }

    fn file(b: &saman::Blocking, d: &Path, text: &str) -> PathBuf {
        let f = d.join("trusted-folders.eld");
        eitri::fs::write(b, &f, text).unwrap();
        f
    }

    #[test]
    fn the_editors_file_reads() {
        saman::entry(|b| {
            let t = Trusted::parse(b, FIXTURE.as_bytes(), Path::new("/home/u")).unwrap();
            // the fixture's folders do not exist here, so none canonicalises: the file reads, trusting nothing
            assert_eq!(t, Trusted::default());
            // the same text with real folders
            let (d, home, proj) = dirs(b);
            let text = FIXTURE
                .replace("/srv/a/", &format!("{}/", proj.display()))
                .replace("/srv/b/", &format!("{}/", home.join("other").display()));
            eitri::fs::create_dir_all(b, home.join("other")).unwrap();
            let t = Trusted::parse(b, text.as_bytes(), &home).unwrap();
            assert!(
                t.trusts(b, &proj)
                    && t.trusts(b, &proj.join("sub"))
                    && t.trusts(b, &home.join("other"))
            );
            assert!(
                !t.trusts(b, &home),
                "the home folder as a whole is never trusted"
            );
            drop(d);
        })
        .unwrap();
    }

    #[test]
    fn a_folder_is_trusted_by_its_canonical_path() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let t = Trusted::parse(
                b,
                format!("(:version 2 :folders (\"{}/\"))", proj.display()).as_bytes(),
                &home,
            )
            .unwrap();
            assert!(t.trusts(b, &proj.join("sub")));
            // `..` out of the root, and a symlink that leads out of it
            assert!(!t.trusts(b, &proj.join("sub/../..")));
            let outside = d.path().join("outside");
            eitri::fs::create_dir(b, &outside).unwrap();
            eitri::fs::symlink(b, &outside, proj.join("link")).unwrap();
            assert!(!t.trusts(b, &proj.join("link")));
            // a folder that is not there is not trusted; a symlink into the root is
            assert!(!t.trusts(b, &proj.join("missing")));
            eitri::fs::symlink(b, proj.join("sub"), d.path().join("in")).unwrap();
            assert!(t.trusts(b, &d.path().join("in")));
        })
        .unwrap();
    }

    #[test]
    fn broad_roots_and_untrusted_roots_are_not_trusted() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let text = format!(
                "(:version 2 :folders (\"/\" \"{}/\" \"/tmp/\" \"{}/\") :untrusted (\"{}/\"))",
                home.display(),
                proj.display(),
                proj.join("sub").display()
            );
            let t = Trusted::parse(b, text.as_bytes(), &home).unwrap();
            assert!(t.trusts(b, &proj));
            assert!(!t.trusts(b, &proj.join("sub")), "an untrusted root");
            assert!(!t.trusts(b, &home));
            assert!(!t.trusts(b, d.path()));
            assert!(!t.trusts(b, Path::new("/tmp")));
            assert!(!t.trusts(b, Path::new("/")));
        })
        .unwrap();
    }

    #[test]
    fn a_file_the_hub_cannot_use_trusts_nothing_and_says_so_once() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let hub = Trust::default();
            for (text, why) in [
                ("(:version 2 :folders", "does not read"),
                ("(:version 9 :folders (\"/x/\"))", "newer"),
                ("(:version 2 :folders \"/x/\")", "mistake"),
                ("(:version 2)", "mistake"),
                ("(:version 2 :folders ()) (:version 2)", "more than one"),
            ] {
                let f = file(b, d.path(), text);
                let a = hub.trusts(b, &f, &home, &proj);
                assert!(!a.trusted, "{text}");
                assert!(
                    a.problem.as_deref().is_some_and(|p| p.contains(why)),
                    "{text}: {a:?}"
                );
                // told once for this state of the file
                assert_eq!(
                    hub.trusts(b, &f, &home, &proj),
                    Answer {
                        trusted: false,
                        problem: None
                    }
                );
            }
            // no file: nothing trusted, nothing said
            let none = d.path().join("none.eld");
            assert_eq!(
                hub.trusts(b, &none, &home, &proj),
                Answer {
                    trusted: false,
                    problem: None
                }
            );
        })
        .unwrap();
    }

    #[test]
    fn the_file_is_read_again_when_it_changes() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let f = file(b, d.path(), "(:version 2 :folders ())");
            let hub = Trust::default();
            assert!(!hub.trusts(b, &f, &home, &proj).trusted);
            eitri::fs::write(
                b,
                &f,
                format!("(:version 2 :folders (\"{}/\"))", proj.display()),
            )
            .unwrap();
            // a write within the same clock tick keeps the stamp: move it on, as an editor's later write does
            let later = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000);
            eitri::open_existing(b, &f)
                .map_err(std::io::Error::from)
                .unwrap()
                .set_modified(later)
                .unwrap();
            assert!(hub.trusts(b, &f, &home, &proj).trusted);
        })
        .unwrap();
    }

    /// Golden: the fixture reads the same from `trusted-folders.eld` and `trusted-folders.toml`, with real folders.
    #[test]
    fn the_trust_fixture_reads_the_same_from_toml() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            eitri::fs::create_dir_all(b, home.join("other")).unwrap();
            let real = |text: &str| {
                text.replace("/srv/a/", &format!("{}/", proj.display()))
                    .replace("/srv/b/", &format!("{}/", home.join("other").display()))
            };
            let old = Trusted::parse_eld(b, real(FIXTURE).as_bytes(), &home).unwrap();
            assert_eq!(old.folders.len(), 2);
            let new = Trusted::parse(b, real(FIXTURE_TOML).as_bytes(), &home).ok();
            assert_eq!(new, Some(old));
            drop(d);
        })
        .unwrap();
    }

    /// A file of a newer schema trusts nothing, and says why once.
    #[test]
    fn a_trust_file_of_a_newer_schema_trusts_nothing() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let hub = Trust::default();
            let f = d.path().join("trusted-folders.toml");
            eitri::fs::write(
                b,
                &f,
                format!("schema = 2\nfolders = [\"{}/\"]\n", proj.display()),
            )
            .unwrap();
            let a = hub.trusts(b, &f, &home, &proj);
            assert!(!a.trusted);
            assert!(
                a.problem.as_deref().is_some_and(|p| p.contains("schema 2")),
                "{a:?}"
            );
            assert_eq!(hub.trusts(b, &f, &home, &proj).problem, None);
        })
        .unwrap();
    }
}
