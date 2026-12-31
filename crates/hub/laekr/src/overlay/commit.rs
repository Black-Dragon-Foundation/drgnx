//! `tx commit` (spec §5.4, plan Task 12): the overlay's texts become the files on the disk, exactly the ones `check` saw.
//!
//! The order, and a refusal at each step that writes nothing before it:
//! 1. the token equals the overlay's hash now, else `StaleToken`;
//! 2. the user's editor holds no unsaved text of these files that is not the disk's, else `Unsaved`, naming them;
//! 3. for each file, the disk's text still has the hash that the overlay was made on (`base`), else `DiskDiffers`, naming
//!    the files, and not one file is written;
//! 4. each file is written through [`Files::write`] (production: the safe write, `eitri::safe`), which takes the text that
//!    step 3 saw and refuses a file that holds another;
//! 5. each file is read back and compared with the overlay's text, else `NotWritten`, naming the files: never success.
//!
//! The report, the index rows, the optional git commit and the end of the overlay are the caller's (`streams::overlay`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stofn::user_env::UserEnv;

/// The files of the worktree, as `commit` reaches them. Production is [`Disk`]; a test replaces it to make a disk that loses
/// bytes.
pub trait Files {
    /// The bytes of PATH under ROOT; none for a file that is not there.
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>>;
    /// PATH under ROOT made equal to BYTES (none: removed), only when it holds EXPECTED (none: no file): the files that
    /// hold a text which the write set aside.
    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        expected: Option<eitri::safe::Id>,
        bytes: Option<&[u8]>,
    ) -> villa::Result<Vec<PathBuf>>;
}

/// The disk, through `eitri`.
pub struct Disk;

/// The most bytes of a file that a commit reads back or compares.
const FILE_MAX: u64 = 64 << 20;

impl Files for Disk {
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
        match eitri::read_file(b, &root.join(path), FILE_MAX) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        expected: Option<eitri::safe::Id>,
        bytes: Option<&[u8]>,
    ) -> villa::Result<Vec<PathBuf>> {
        let abs = root.join(path);
        if bytes.is_some()
            && let Some(dir) = abs.parent()
        {
            eitri::fs::create_dir_all(b, dir)?;
        }
        let request = eitri::safe::Request {
            path: &abs,
            expected,
            new: bytes,
            mode: None,
            op: "tx-commit",
            root: Some(root),
        };
        Ok(eitri::safe::write(b, &request)?.into_parts().1)
    }
}

/// What a commit is asked to write.
pub struct Request<'a> {
    pub root: &'a Path,
    /// The token that `check` gave.
    pub token: &'a str,
    /// The overlay's texts (none: the file is deleted).
    pub texts: &'a BTreeMap<String, Option<String>>,
    /// For each path, the hash of the disk's text when the overlay first touched it (`spor::overlay::ABSENT`: no file).
    pub base: &'a BTreeMap<String, String>,
    /// The texts that the user's editor holds and has not saved.
    pub unsaved: &'a [(String, Arc<[u8]>)],
    /// The journal ids of the editor's unsaved documents that have no path.
    pub unplaced: &'a [u64],
    /// The files whose text in the editor the hub does not know, with why.
    pub unknown: &'a [(String, muninn::host::WhyNotKnown)],
}

/// Why a commit wrote nothing, or not all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The overlay changed since `check` (or no check).
    StaleToken,
    /// The editor holds text of these files that is not saved: nothing was written.
    Unsaved { files: Vec<String> },
    /// The hub does not know the editor's text of these files (each with why): nothing was written.
    NotKnown { files: Vec<String> },
    /// The disk's text of these files is not the text the overlay was made on: nothing was written.
    DiskDiffers { files: Vec<String> },
    /// These FILES were not written, or do not read back as the overlay's text; WRITTEN were. WHY says for a file what
    /// the write refused.
    NotWritten {
        files: Vec<String>,
        written: Vec<String>,
        why: Vec<String>,
    },
    /// A commit of this overlay is running.
    Running,
    /// A file is one that the hub never writes for an agent, or is on the deny list: nothing was written. The words name
    /// it.
    Denied(String),
    /// These files are written and read back, and git did not take the commit: they are on the disk, not committed, and the
    /// overlay is over.
    GitFailed { files: Vec<String>, why: String },
    /// The write of these files ended with an error: they are written, or can be.
    Unsure { files: Vec<String>, why: String },
    /// These files are written and read back, GIT is what git did, and the hub's store did not take the end of the
    /// commit: the overlay can still hold them.
    NotRecorded {
        files: Vec<String>,
        git: String,
        why: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::StaleToken => {
                f.write_str("stale token: no check saw these texts, run `tx check` again with `paths` of your own files")
            }
            Refusal::Unsaved { files } => write!(
                f,
                "the editor has unsaved text of {}: save or drop it",
                files.join(", ")
            ),
            Refusal::NotKnown { files } => write!(
                f,
                "the editor's text of these files is not known: {}",
                files.join("; ")
            ),
            Refusal::DiskDiffers { files } => write!(f, "the disk changed: {}", files.join(", ")),
            Refusal::NotWritten {
                files,
                written,
                why,
            } => {
                write!(
                    f,
                    "not written: {}; written to the disk and not committed: {}",
                    files.join(", "),
                    if written.is_empty() {
                        "no file".to_owned()
                    } else {
                        written.join(", ")
                    }
                )?;
                if why.is_empty() {
                    return Ok(());
                }
                write!(f, ". {}", why.join("; "))
            }
            Refusal::Running => f.write_str("a commit of this overlay is running"),
            Refusal::Denied(why) => f.write_str(why),
            Refusal::GitFailed { files, why } => write!(
                f,
                "written to the disk and not committed ({}): git did not make the commit: {why}",
                files.join(", ")
            ),
            Refusal::Unsure { files, why } => write!(
                f,
                "these files are written, or can be written: {}. The write ended with an error: {why}",
                files.join(", ")
            ),
            Refusal::NotRecorded { files, git, why } => write!(
                f,
                "these files are written to the disk: {}; {git}. The hub could not record it: {why}",
                files.join(", ")
            ),
        }
    }
}

/// The files that a commit wrote, in path order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub files: Vec<String>,
    /// The files that hold a text which is not at its path ([`eitri::safe::Done::kept`]).
    pub kept: Vec<PathBuf>,
}

/// The paths of TEXTS whose UNSAVED text in the editor is not the text on disk.
pub fn unsaved_over(
    b: &saman::Blocking,
    files: &dyn Files,
    root: &Path,
    texts: &BTreeMap<String, Option<String>>,
    unsaved: &[(String, Arc<[u8]>)],
    unplaced: &[u64],
) -> Vec<String> {
    // a disk text that cannot be read is no proof that the editor holds the same
    let mut held: BTreeSet<String> = unsaved
        .iter()
        .filter(|(path, held)| {
            texts.contains_key(path)
                && !matches!(files.read(b, root, path), Ok(Some(disk)) if disk == held.as_ref())
        })
        .map(|(path, _)| path.clone())
        .collect();
    // a document without a path is known by its journal id only, which is that of its file
    held.extend(
        texts
            .keys()
            .filter(|path| unplaced.contains(&skra::doc_id_of(&root.join(path)).0))
            .cloned(),
    );
    held.into_iter().collect()
}

/// The steps 1 to 3: whether a commit of REQ may write now. Nothing is written.
pub fn verify(b: &saman::Blocking, files: &dyn Files, req: &Request<'_>) -> Result<(), Refusal> {
    // 1) the token is the hash of the texts as they are now
    if spor::overlay::overlay_hash(req.texts) != req.token {
        return Err(Refusal::StaleToken);
    }
    // 2) the editor's unsaved text of a file is the user's: it is not written over, and a file whose text in the editor
    // the hub does not know may hold some
    let unknown: Vec<String> = req
        .unknown
        .iter()
        .filter(|(path, _)| req.texts.contains_key(path))
        .map(|(path, why)| format!("{path}: {}", why.words))
        .collect();
    if !unknown.is_empty() {
        return Err(Refusal::NotKnown { files: unknown });
    }
    let held = unsaved_over(b, files, req.root, req.texts, req.unsaved, req.unplaced);
    if !held.is_empty() {
        return Err(Refusal::Unsaved { files: held });
    }
    // 3) the disk's text of each file is the text the overlay was made on: a text that cannot be read is no proof
    let differs: Vec<String> = req
        .texts
        .keys()
        .filter(|path| {
            // the disk may have the overlay's own text already (a commit that failed in part wrote it)
            may_write(b, files, req, path).is_none()
        })
        .cloned()
        .collect();
    if !differs.is_empty() {
        return Err(Refusal::DiskDiffers { files: differs });
    }
    Ok(())
}

/// The steps 1 to 5 of the module's order, over FILES.
pub fn write_all(
    b: &saman::Blocking,
    files: &dyn Files,
    req: &Request<'_>,
) -> Result<Written, Refusal> {
    verify(b, files, req)?;
    // 4) every file is written, a failure is kept and the others go on (the answer names both). Each is compared again
    // just before its own write, and the write takes the text of that compare: a file that got another text since is
    // left as it is. Its path is judged again, so that a folder that became a link leads no write elsewhere
    let mut failed: BTreeSet<String> = BTreeSet::new();
    let mut why: Vec<String> = Vec::new();
    let mut kept: Vec<PathBuf> = Vec::new();
    for (path, text) in req.texts {
        if super::door::real_path(b, req.root, path).is_err() {
            failed.insert(path.clone());
            continue;
        }
        let Some(expected) = may_write(b, files, req, path) else {
            failed.insert(path.clone());
            continue;
        };
        let bytes = text.as_deref().map(str::as_bytes);
        match files.write(b, req.root, path, expected, bytes) {
            Ok(set_aside) => kept.extend(set_aside),
            Err(e) => {
                why.push(e.to_string());
                failed.insert(path.clone());
            }
        }
    }
    // 5) every file is read back: success is what the disk holds, never what the write said
    for (path, text) in req.texts {
        let held = files.read(b, req.root, path);
        let same = match (&held, text) {
            (Ok(Some(bytes)), Some(text)) => bytes == text.as_bytes(),
            (Ok(None), None) => true,
            _ => false,
        };
        if !same {
            failed.insert(path.clone());
        }
    }
    if !failed.is_empty() {
        let written = req
            .texts
            .keys()
            .filter(|p| !failed.contains(*p))
            .cloned()
            .collect();
        why.extend(
            kept.iter()
                .map(|p| format!("a text is kept in {}", p.display())),
        );
        return Err(Refusal::NotWritten {
            files: failed.into_iter().collect(),
            written,
            why,
        });
    }
    Ok(Written {
        files: req.texts.keys().cloned().collect(),
        kept,
    })
}

/// Whether the disk's text of PATH is the one the overlay was made on, or the overlay's own; if it is, its id (none: no
/// file), which the write then expects. A text that cannot be read is no proof.
fn may_write(
    b: &saman::Blocking,
    files: &dyn Files,
    req: &Request<'_>,
    path: &str,
) -> Option<Option<eitri::safe::Id>> {
    let bytes = files.read(b, req.root, path).ok()?;
    let now = match &bytes {
        Some(bytes) => spor::overlay::text_hash(&String::from_utf8_lossy(bytes)),
        None => spor::overlay::ABSENT.to_owned(),
    };
    let ours = match req.texts.get(path) {
        Some(Some(text)) => spor::overlay::text_hash(text),
        _ => spor::overlay::ABSENT.to_owned(),
    };
    (req.base.get(path) == Some(&now) || ours == now).then(|| bytes.as_deref().map(eitri::safe::id))
}

/// One git commit of exactly PATHS (under ROOT) with MESSAGE, the repository's hooks running; the commit's id, or none
/// when the commit is made and its id cannot be read. An error means that no commit is made. Never
/// `--no-verify`. The paths are staged first (a new file, a deletion) and committed with `--only`, so that the user's other
/// staged changes stay staged and out of the commit.
pub fn git_commit(
    b: &saman::Blocking,
    root: &Path,
    paths: &[String],
    message: &str,
    env: &UserEnv,
) -> villa::Result<Option<String>> {
    use stofn::git::{As, COMMIT, LOCAL, git};
    let with_paths = |head: &[&str]| -> Vec<String> {
        head.iter()
            .map(|s| (*s).to_owned())
            .chain(std::iter::once("--".to_owned()))
            .chain(paths.iter().map(|p| stofn::git::literal(p)))
            .collect()
    };
    let run = |args: Vec<String>, stdin: Option<&[u8]>, who: As, deadline| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        git(b, root, who, &args, stdin, deadline, None)
    };
    run(
        with_paths(&["add", "-A"]),
        None,
        As::User(env.clone()),
        None,
    )?;
    run(
        with_paths(&["commit", "-q", "-F", "-", "--only"]),
        Some(message.as_bytes()),
        As::User(env.clone()),
        Some(COMMIT),
    )?;
    let id = run(
        vec!["rev-parse".to_owned(), "HEAD".to_owned()],
        None,
        As::Reader,
        Some(LOCAL),
    );
    if let Err(e) = &id {
        tracing::warn!(error = %e, "a commit is made and its id was not read");
    }
    Ok(id
        .ok()
        .map(|id| String::from_utf8_lossy(&id).trim().to_owned()))
}

#[cfg(test)]
mod tests;
