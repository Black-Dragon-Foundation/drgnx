//! `history/forget-text`: a text goes from every place of the hub that can be cleaned (`spor::forget`), and the places
//! that cannot are named: the commits and the snapshots of agents' steps that have it. User only.
//!
//! - The journals are read first, so typing that the hub did not take yet is found too.
//! - The text is a [`hulda::Secret`] on its way: no log, no `Debug` and no command line has it. Git gets only names of
//!   objects, and the bytes are compared here.
//! - A row of the quarantine is overwritten in the database file, and the log of the database is cut after it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use runstav::methods::history as w;
use runstav::wire::Error;
use skra::{DocId, WriterId};
use spor::{Found, Lost};

use super::methods::{invalid, service, wire};
use crate::git_actions::blob;
use crate::host::Host;
use crate::undo::revert::{checkpoints, user_only};
use einherjar::session::internal;
use stofn::caller::Caller;

/// The most commits of one file that are looked at, the newest.
const COMMITS: u32 = 200;

/// How many names one question to git has: its answer fits in a pipe.
const NAMES: usize = 500;

/// A text that git keeps: a file in a work tree.
struct Place {
    root: PathBuf,
    rel: String,
}

fn lost(p: &w::ForgetTextParams) -> Result<Lost, Error> {
    let text = p.text.expose();
    match (text.is_empty(), &p.writer) {
        (false, None) => Ok(Lost::Text(text.clone())),
        (true, Some(writer)) if writer.len() == 32 => {
            let id = u128::from_str_radix(writer, 16)
                .map_err(|_| invalid("writer", "a writer in hex"))?;
            Ok(Lost::Typed {
                writer: WriterId(id.to_be_bytes()),
                from: p.from_seq.unwrap_or(0),
            })
        }
        _ => Err(invalid(
            "text",
            "a text, or a writer in hex, and one of them",
        )),
    }
}

fn id_of(doc: DocId) -> String {
    format!("{:016x}", doc.0)
}

/// The work tree of the repository that a stream names: the folder that its git folder is in.
fn tree_of(repo: &Path) -> &Path {
    match (repo.file_name(), repo.parent()) {
        (Some(name), Some(top)) if name == ".git" => top,
        _ => repo,
    }
}

fn has(bytes: &[u8], text: &[u8]) -> bool {
    bytes.windows(text.len()).any(|w| w == text)
}

/// The names of git objects of `rel` at each of `names` (commits or trees), with none for one that has no such file.
fn blobs_at(
    b: &saman::Blocking,
    git: &Path,
    at: &Place,
    names: &[String],
) -> villa::Result<Vec<Option<String>>> {
    let mut out = Vec::with_capacity(names.len());
    for part in names.chunks(NAMES) {
        out.extend(blob::ids_at(b, git, &at.root, part, &at.rel)?);
    }
    Ok(out)
}

/// Which of `names` have `text` in `rel`. An object that many of them share is read once.
fn with_text(
    b: &saman::Blocking,
    git: &Path,
    at: &Place,
    names: &[String],
    text: &[u8],
) -> villa::Result<Vec<String>> {
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut out = Vec::new();
    let ids = blobs_at(b, git, at, names)?;
    for (name, id) in names.iter().zip(ids) {
        let Some(id) = id else { continue };
        let hit = match seen.get(&id) {
            Some(hit) => *hit,
            None => {
                let hit = has(&blob::read(b, git, &at.root, &id)?, text);
                seen.insert(id, hit);
                hit
            }
        };
        if hit {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// The commits and the sessions of agents whose snapshots have `text` in `at`.
fn in_git(
    b: &saman::Blocking,
    shadows: Option<&Path>,
    at: &Place,
    text: &[u8],
) -> villa::Result<(Vec<w::CommitWithText>, Vec<String>)> {
    let git = at.root.join(".git");
    let mut commits = Vec::new();
    if crate::snapshot::head_of(b, &at.root).is_some() {
        let log = blob::log_of(b, &git, &at.root, &at.rel, COMMITS)?;
        let names: Vec<String> = log.iter().map(|c| c.0.clone()).collect();
        let hits = with_text(b, &git, at, &names, text)?;
        let path = at.root.join(&at.rel).to_string_lossy().into_owned();
        for (sha, _, summary) in log {
            if hits.contains(&sha) {
                commits.push(w::CommitWithText {
                    path: path.clone(),
                    sha,
                    summary,
                });
            }
        }
    }
    let mut sessions = Vec::new();
    if let Some(shadow) = shadows.map(|dir| crate::snapshot::repo_of(dir, &at.root))
        && eitri::fs::is_dir(b, &shadow)
    {
        let args = ["for-each-ref", "--format=%(refname)", "refs/drgnx/s"];
        let refs = crate::snapshot::run_git(b, &shadow, None, None, &args)?;
        let names: Vec<String> = refs.lines().map(str::to_owned).collect();
        for name in with_text(b, &shadow, at, &names, text)? {
            if let Some(sid) = name.split('/').nth(3) {
                sessions.push(sid.to_owned());
            }
        }
        sessions.sort();
        sessions.dedup();
    }
    Ok((commits, sessions))
}

/// The files of `found`, and those that the caller named, as places in a work tree.
fn places(b: &saman::Blocking, found: &[Found], named: &[PathBuf]) -> Vec<Place> {
    let mut all: BTreeMap<PathBuf, String> = BTreeMap::new();
    for f in found {
        if let (Some(repo), Some(rel)) = (&f.repo, &f.path) {
            let root = tree_of(repo);
            all.insert(root.join(rel), root.to_string_lossy().into_owned());
        }
    }
    for path in named {
        let top = bru::Top::of(b, path.parent().unwrap_or(path));
        all.insert(path.clone(), top.dir().to_string_lossy().into_owned());
    }
    all.into_iter()
        .filter_map(|(path, root)| {
            let root = PathBuf::from(root);
            let rel = path.strip_prefix(&root).ok()?.to_str()?.to_owned();
            Some(Place { root, rel })
        })
        .collect()
}

/// `history/forget-text`.
pub async fn forget_text(
    f: &dyn Host,
    c: &Caller,
    p: w::ForgetTextParams,
) -> Result<w::ForgottenText, Error> {
    user_only(c)?;
    let what = lost(&p)?;
    let named: Vec<PathBuf> = p.paths.iter().map(PathBuf::from).collect();
    if named.iter().any(|path| !path.is_absolute()) {
        return Err(invalid("paths", "absolute paths"));
    }
    let files = p
        .files
        .iter()
        .map(|id| u64::from_str_radix(id, 16).map(DocId))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("files", "the ids of an answer"))?;
    let svc = service(f)?.clone();
    // what the editor typed and the hub did not take yet
    let read = svc.clone();
    crate::clock::blocking(move |b| read.read_journals(b))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(wire)?;

    let (delete, query) = (p.delete, what.clone());
    let (found, cut) = svc
        .call(move |b, st| {
            if !delete {
                return st.find_lost(b, &query).map(|found| (found, None));
            }
            let of = (!files.is_empty()).then_some(files.as_slice());
            let found = st.forget_lost(b, &query, of)?;
            Ok((found, Some(st.cut_log())))
        })
        .await
        .map_err(wire)?
        .map_err(wire)?;
    let clean = match cut {
        Some(cut) => matches!(cut.await, Ok(Ok(true))),
        None => true,
    };

    let (mut commits, mut snapshots) = (Vec::new(), Vec::new());
    if let (false, Lost::Text(text)) = (delete, &what) {
        // a hub with no state folder has no snapshots
        let shadows = checkpoints(f).ok().map(|dir| dir.to_path_buf());
        let (text, found) = (text.clone(), found.clone());
        let named = crate::clock::blocking(move |b| -> villa::Result<_> {
            let (mut commits, mut sessions) = (Vec::new(), Vec::new());
            for at in places(b, &found, &named) {
                let (c, s) = in_git(b, shadows.as_deref(), &at, text.as_bytes())?;
                commits.extend(c);
                sessions.extend(s);
            }
            sessions.sort();
            sessions.dedup();
            Ok((commits, sessions))
        })
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(wire)?;
        (commits, snapshots) = named;
    }
    Ok(w::ForgottenText {
        files: found
            .into_iter()
            .map(|f| w::FileWithText {
                id: id_of(f.doc),
                path: match (&f.repo, &f.path) {
                    (Some(repo), Some(rel)) => {
                        Some(tree_of(repo).join(rel).to_string_lossy().into_owned())
                    }
                    (None, Some(rel)) => Some(rel.to_string_lossy().into_owned()),
                    _ => None,
                },
                records: f.records as u64,
                live: f.live,
            })
            .collect(),
        commits,
        snapshots,
        clean,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves: the commit that has the text and the session whose snapshot has it are named, and no other.
    #[test]
    fn the_commits_and_the_snapshots_that_have_the_text_are_named() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("work");
            eitri::fs::create_dir_all(b, &root).unwrap();
            let git = |args: &[&str]| {
                let mut c = crate::proc::Command::new("git");
                c.current_dir(&root)
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args);
                assert!(c.output(b).unwrap().status.success(), "git {args:?}");
            };
            git(&["init", "-q"]);
            let shadows = crate::snapshot::Checkpoints::unguarded(d.path().join("checkpoints"));
            for (n, text) in ["one\n", "demo-key\n", "two\n"].into_iter().enumerate() {
                eitri::fs::write(b, root.join("a.txt"), text).unwrap();
                git(&["add", "-A"]);
                git(&["commit", "-q", "-m", text.trim()]);
                let sid = format!("s{n}");
                crate::snapshot::take(b, &shadows, &root, &sid, 1, &[]).unwrap();
            }
            let at = Place {
                root,
                rel: "a.txt".into(),
            };
            let (commits, sessions) = in_git(b, Some(&shadows), &at, b"demo-key").unwrap();
            let named: Vec<&str> = commits.iter().map(|c| c.summary.as_str()).collect();
            assert_eq!(named, ["demo-key"]);
            assert_eq!(sessions, ["s1"]);
        })
        .unwrap();
    }
}
