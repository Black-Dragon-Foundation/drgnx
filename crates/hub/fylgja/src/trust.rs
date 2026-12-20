//! The folders the user trusted (`trusted-folders.toml`, in the state dir; docs/guide/agents.md), as the hub reads
//! them: a chat's `git status` and its kin count as reads only inside one. Git runs what the repository's own config
//! names (`core.fsmonitor`, `diff.external`, textconv drivers, the pager), so outside a trusted folder it stays an
//! edit.
//!
//! Fail closed: a file that is missing, cannot be read, does not parse or is of another schema trusts nothing, and
//! says why once per change of the file ([`Answer::problem`]).  Folders are compared by canonical path (a symlink or
//! `..` cannot climb into a trusted root); `/`, the home folder, the temp dirs and their ancestors are never trusted;
//! a root the user untrusted although a trusted one holds it (`untrusted`) is not trusted.  The file is read again
//! when its modification time changes; [`Trust::set`], the file's one writer, replaces the cached answer itself.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The file format this hub reads.
const SCHEMA: i64 = 1;

/// Folders anyone may write to, whatever the temp dir is.
const SHARED: [&str; 3] = ["/tmp", "/var/tmp", "/dev/shm"];

/// The file: `schema = 1`, `folders = [...]` and `untrusted = [...]`. A key it does not have is an error.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: i64,
    folders: Vec<String>,
    #[serde(default)]
    untrusted: Vec<String>,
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
    pub fn parse(b: &saman::Blocking, bytes: &[u8], home: &Path) -> villa::Result<Trusted> {
        let file: File = std::str::from_utf8(bytes)
            .map_err(|e| villa::Error::invalid(format!("does not read: {e}")))
            .and_then(|text| {
                toml::from_str(text)
                    .map_err(|e| villa::Error::invalid(format!("does not read: {e}")))
            })?;
        if file.schema != SCHEMA {
            return Err(villa::Error::invalid(format!(
                "has schema {}: this hub reads schema {SCHEMA}",
                file.schema
            )));
        }
        Ok(Trusted::from_names(b, &file.folders, &file.untrusted, home))
    }

    /// The canonical roots of FOLDERS (less the broad ones) and of UNTRUSTED.
    fn from_names(
        b: &saman::Blocking,
        folders: &[String],
        untrusted: &[String],
        home: &Path,
    ) -> Trusted {
        let roots = |names: &[String]| -> Vec<PathBuf> {
            names
                .iter()
                .filter_map(|n| absolute(n, home))
                .filter_map(|p| eitri::fs::canonicalize(b, &p).ok())
                .collect()
        };
        let folders = roots(folders)
            .into_iter()
            .filter(|f| !broad(b, f, home))
            .collect();
        Trusted {
            folders,
            untrusted: roots(untrusted),
        }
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
    /// Held by [`Trust::set`] for its read, change and write, so two changes never lose one another.
    writing: saman::Serial,
}

/// The answer for one folder: whether it is trusted, and the file's problem when it is new since the last answer.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub trusted: bool,
    pub problem: Option<String>,
}

/// The names a trust file holds, as written: `folders` and `untrusted`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub folders: Vec<String>,
    pub untrusted: Vec<String>,
}

/// The first line of a file the writer makes.
const HEADER: &str =
    "# drgnx: the folders you trusted (ratatoskr trust add|remove; docs/guide/agents.md)\n";

/// FILE's names as written, or none when it is missing. A file that does not read, or is of another schema, is an
/// error: the writer never writes over it.
fn read_file(b: &saman::Blocking, file: &Path) -> villa::Result<File> {
    let bytes = match eitri::fs::read(b, file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(File {
                schema: SCHEMA,
                folders: Vec::new(),
                untrusted: Vec::new(),
            });
        }
        Err(e) => {
            return Err(villa::Error::io(format!(
                "{} cannot be read: {e}",
                file.display()
            )));
        }
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| villa::Error::invalid(format!("{} does not read: {e}", file.display())))?;
    let read: File = toml::from_str(text)
        .map_err(|e| villa::Error::invalid(format!("{} does not read: {e}", file.display())))?;
    if read.schema != SCHEMA {
        return Err(villa::Error::invalid(format!(
            "{} has schema {}: this hub reads and writes schema {SCHEMA}",
            file.display(),
            read.schema
        )));
    }
    Ok(read)
}

impl Trust {
    /// The names FILE holds; a missing file holds none. A file that does not read is an error.
    pub fn list(&self, b: &saman::Blocking, file: &Path) -> villa::Result<Listed> {
        read_file(b, file).map(|f| Listed {
            folders: f.folders,
            untrusted: f.untrusted,
        })
    }

    /// The one writer of FILE: DIR trusted (TRUSTED) or not, HOME the user's home. Trusting DIR drops the untrusted
    /// marks at or inside it and adds DIR unless a trusted folder holds it already; `/`, the home folder, a temp dir and
    /// their ancestors are refused. Untrusting DIR drops the trusted folders at or inside it, and marks DIR untrusted
    /// when a trusted folder still holds it. Names are compared by canonical path; a new name is DIR's canonical path
    /// with a slash at the end. The file is replaced whole (mode 0600), and this hub's cached answer for it is replaced
    /// in the same call (write-through), so the next answer is the new one even within the same clock tick. A file that
    /// does not read is left as it is and the change is refused. The answer is the file's names after the change.
    pub fn set(
        &self,
        b: &saman::Blocking,
        file: &Path,
        home: &Path,
        dir: &Path,
        trusted: bool,
    ) -> villa::Result<Listed> {
        let dir = eitri::fs::canonicalize(b, dir)
            .map_err(|e| villa::Error::invalid(format!("{}: {e}", dir.display())))?;
        if trusted && broad(b, &dir, home) {
            return Err(villa::Error::invalid(format!(
                "{} is `/`, the home folder, a temp folder or one that holds them: never trusted as a whole",
                dir.display()
            )));
        }
        // one change at a time: the read, the change and the write are one step
        let _turn = self.writing.enter(b);
        let mut f = read_file(b, file)?;
        let canonical =
            |name: &String| absolute(name, home).and_then(|p| eitri::fs::canonicalize(b, &p).ok());
        let at_or_inside = |name: &String| canonical(name).is_some_and(|p| p.starts_with(&dir));
        let holds = |names: &[String]| {
            names
                .iter()
                .filter_map(&canonical)
                .any(|p| dir.starts_with(&p))
        };
        let name = format!("{}/", dir.display());
        if trusted {
            f.untrusted.retain(|n| !at_or_inside(n));
            if !holds(&f.folders) {
                f.folders.push(name);
            }
        } else {
            f.folders.retain(|n| !at_or_inside(n));
            if holds(&f.folders) && !holds(&f.untrusted) {
                f.untrusted.push(name);
            }
        }
        let text = toml::to_string(&f)
            .map_err(|e| villa::Error::internal(format!("trusted folders: {e}")))?;
        if let Some(parent) = file.parent() {
            eitri::fs::create_dir_all(b, parent)
                .map_err(|e| villa::Error::io(format!("{}: {e}", parent.display())))?;
        }
        eitri::replace_file_mode(b, file, format!("{HEADER}{text}").as_bytes(), 0o600)
            .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))?;
        let stamp = eitri::fs::metadata(b, file).and_then(|m| m.modified()).ok();
        let read = Ok(Trusted::from_names(b, &f.folders, &f.untrusted, home));
        saman::lock(&self.files).insert(
            file.to_path_buf(),
            Cached {
                stamp,
                read,
                told: false,
            },
        );
        Ok(Listed {
            folders: f.folders,
            untrusted: f.untrusted,
        })
    }
}

/// Whether DIR is inside a folder FILE (`trusted-folders.toml`) trusts, HOME the user's home.  A missing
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

    /// The trust file fixture: two folders.
    const FIXTURE_TOML: &str = include_str!("../../../../test/fixtures/trusted-folders.toml");

    fn dirs(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let proj = home.join("proj");
        eitri::fs::create_dir_all(b, proj.join("sub")).unwrap();
        (d, home, proj)
    }

    fn file(b: &saman::Blocking, d: &Path, text: &str) -> PathBuf {
        let f = d.join("trusted-folders.toml");
        eitri::fs::write(b, &f, text).unwrap();
        f
    }

    #[test]
    fn the_fixture_file_reads() {
        saman::entry(|b| {
            let t = Trusted::parse(b, FIXTURE_TOML.as_bytes(), Path::new("/home/u")).unwrap();
            // the fixture's folders do not exist here, so none canonicalises: the file reads, trusting nothing
            assert_eq!(t, Trusted::default());
            // the same text with real folders
            let (d, home, proj) = dirs(b);
            let text = FIXTURE_TOML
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
                format!("schema = 1\nfolders = [\"{}/\"]\n", proj.display()).as_bytes(),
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
                "schema = 1\nfolders = [\"/\", \"{}/\", \"/tmp/\", \"{}/\"]\nuntrusted = [\"{}/\"]\n",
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
                ("schema = 1\nfolders = [", "does not read"),
                ("schema = 9\nfolders = [\"/x/\"]\n", "schema 9"),
                ("schema = 1\nfolders = \"/x/\"\n", "does not read"),
                ("schema = 1\n", "does not read"),
                ("schema = 1\nfolders = []\nallowed = []\n", "does not read"),
                ("(:version 2 :folders ())", "does not read"),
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
            let none = d.path().join("none.toml");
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
            let f = file(b, d.path(), "schema = 1\nfolders = []\n");
            let hub = Trust::default();
            assert!(!hub.trusts(b, &f, &home, &proj).trusted);
            eitri::fs::write(
                b,
                &f,
                format!("schema = 1\nfolders = [\"{}/\"]\n", proj.display()),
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

    /// The fixture, with real folders, trusts its two folders and no other.
    #[test]
    fn the_trust_fixture_reads_from_toml() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            eitri::fs::create_dir_all(b, home.join("other")).unwrap();
            let real = |text: &str| {
                text.replace("/srv/a/", &format!("{}/", proj.display()))
                    .replace("/srv/b/", &format!("{}/", home.join("other").display()))
            };
            let t = Trusted::parse(b, real(FIXTURE_TOML).as_bytes(), &home).unwrap();
            assert_eq!(t.folders.len(), 2);
            assert!(t.trusts(b, &proj.join("sub")));
            assert!(!t.trusts(b, &home));
            drop(d);
        })
        .unwrap();
    }

    /// The name the writer gives DIR: its canonical path with a slash at the end.
    fn named(b: &saman::Blocking, dir: &Path) -> String {
        format!("{}/", eitri::fs::canonicalize(b, dir).unwrap().display())
    }

    /// The user trusts a folder: the file is made (mode 0600, schema 1) and the next answer trusts it at once, though
    /// the write may fall in the same clock tick as the last read.
    #[test]
    fn trusting_a_folder_writes_the_file_and_is_seen_at_once() {
        use std::os::unix::fs::PermissionsExt;
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let hub = Trust::default();
            let f = d.path().join("state/trusted-folders.toml");
            assert!(!hub.trusts(b, &f, &home, &proj).trusted);
            let listed = hub.set(b, &f, &home, &proj, true).unwrap();
            assert_eq!(listed.folders, [named(b, &proj)]);
            assert!(hub.trusts(b, &f, &home, &proj.join("sub")).trusted);
            let bytes = eitri::fs::read(b, &f).unwrap();
            let t = Trusted::parse(b, &bytes, &home).unwrap();
            assert!(t.trusts(b, &proj));
            let mode = eitri::fs::metadata(b, &f).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            // trusting it again changes nothing
            assert_eq!(hub.set(b, &f, &home, &proj, true).unwrap(), listed);
        })
        .unwrap();
    }

    /// `/`, the home folder, a temp dir and an ancestor of one are refused, and no file is written.
    #[test]
    fn a_broad_folder_is_refused_and_nothing_is_written() {
        saman::entry(|b| {
            let (d, home, _) = dirs(b);
            let hub = Trust::default();
            let f = d.path().join("trusted-folders.toml");
            for dir in [Path::new("/"), &home, d.path(), Path::new("/tmp")] {
                let said = hub
                    .set(b, &f, &home, dir, true)
                    .map(|_| String::new())
                    .unwrap_or_else(|e| e.message().to_owned());
                assert!(said.contains("never trusted"), "{}: {said}", dir.display());
            }
            assert!(eitri::fs::metadata(b, &f).is_err());
        })
        .unwrap();
    }

    /// Removing a folder inside a trusted root marks it untrusted; removing the root drops it; trusting the folder
    /// again takes back its untrusted mark.
    #[test]
    fn removing_a_root_or_a_folder_inside_it() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let hub = Trust::default();
            let f = d.path().join("trusted-folders.toml");
            let sub = proj.join("sub");
            hub.set(b, &f, &home, &proj, true).unwrap();
            let listed = hub.set(b, &f, &home, &sub, false).unwrap();
            assert_eq!(listed.untrusted, [named(b, &sub)]);
            assert!(!hub.trusts(b, &f, &home, &sub).trusted);
            assert!(hub.trusts(b, &f, &home, &proj).trusted);
            let listed = hub.set(b, &f, &home, &sub, true).unwrap();
            assert!(listed.untrusted.is_empty(), "{listed:?}");
            assert!(hub.trusts(b, &f, &home, &sub).trusted);
            let listed = hub.set(b, &f, &home, &proj, false).unwrap();
            assert!(listed.folders.is_empty(), "{listed:?}");
            assert!(!hub.trusts(b, &f, &home, &proj).trusted);
            assert_eq!(hub.list(b, &f).unwrap(), listed);
        })
        .unwrap();
    }

    /// A file the hub cannot read is not written over: the change is refused and the file stays as it was.
    #[test]
    fn a_file_the_hub_cannot_read_is_left_as_it_is() {
        saman::entry(|b| {
            let (d, home, proj) = dirs(b);
            let hub = Trust::default();
            let text = "schema = 9\nfolders = []\n";
            let f = file(b, d.path(), text);
            assert!(hub.set(b, &f, &home, &proj, true).is_err());
            assert!(hub.list(b, &f).is_err());
            assert_eq!(eitri::fs::read_to_string(b, &f).unwrap(), text);
        })
        .unwrap();
    }

    /// The list is the file's names as written; no file is no names.
    #[test]
    fn the_list_is_the_files_names() {
        saman::entry(|b| {
            let (d, _, _) = dirs(b);
            let hub = Trust::default();
            assert_eq!(
                hub.list(b, &d.path().join("none.toml")).unwrap(),
                Listed::default()
            );
            let f = file(
                b,
                d.path(),
                "schema = 1\nfolders = [\"~/a/\"]\nuntrusted = [\"~/a/b/\"]\n",
            );
            assert_eq!(
                hub.list(b, &f).unwrap(),
                Listed {
                    folders: vec!["~/a/".into()],
                    untrusted: vec!["~/a/b/".into()],
                }
            );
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
