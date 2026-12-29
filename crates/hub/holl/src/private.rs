//! `files/private` (docs/develop/hub.md, "Private files"): whether files are private, asked of the two that know: the
//! user's deny list (with the names of secrets, `stig::secret`) and git. Nothing is kept between calls, for both change.
//! When one of them gives no answer, the answer says so; it never calls such a file normal.

use crate::front::Front;
use runstav::methods::files::{Privacy, PrivateAnswer, PrivateParams};
use runstav::wire::{Error, ErrorCode};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// The questions that run now. Equal ones at the same moment are one question, and each caller gets its answer; nothing is
/// kept of one that ended, so who comes after it asks anew.
pub(crate) struct Questions<K, V> {
    open: Mutex<HashMap<K, Arc<OnceLock<V>>>>,
}

impl<K, V> Default for Questions<K, V> {
    fn default() -> Self {
        Questions {
            open: Mutex::default(),
        }
    }
}

impl<K: Hash + Eq + Clone, V: Clone> Questions<K, V> {
    fn ask(&self, key: K, ask: impl FnOnce() -> V) -> V {
        let cell = saman::lock(&self.open)
            .entry(key.clone())
            .or_default()
            .clone();
        let answer = cell.get_or_init(|| {
            let answer = ask();
            saman::lock(&self.open).remove(&key);
            answer
        });
        answer.clone()
    }
}

/// The questions to git what it ignores: the repository and the names in it; none is an answer that git did not give.
pub(crate) type GitQuestions = Questions<(PathBuf, Vec<PathBuf>), Option<BTreeSet<PathBuf>>>;

/// What git says of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Git {
    /// Also of a file that is in no repository.
    #[default]
    NotIgnored,
    NotKnown,
    Ignored,
}

/// `files/private`: the word for each path.
pub(crate) async fn private(f: &Front, p: PrivateParams) -> Result<PrivateAnswer, Error> {
    let paths: Vec<PathBuf> = p
        .paths
        .iter()
        .map(|p| PathBuf::from(runstav::path_text::decode(p.as_str())))
        .collect();
    let files = words(f, paths).await?;
    Ok(PrivateAnswer { files })
}

/// The one question: what each of PATHS is. `files/private` and the intake of the editors' journals both ask it.
pub(crate) async fn words(f: &Front, paths: Vec<PathBuf>) -> Result<Vec<Privacy>, Error> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    // none: nobody knows now what the user keeps out
    let denied = f.search.refusals(paths.clone()).await.ok();
    let asked = paths.clone();
    let questions = f.git_questions.clone();
    let (named, git, gone) = crate::clock::blocking(move |b| {
        let named: Vec<bool> = asked.iter().map(|p| secret_name(b, p)).collect();
        let gone: Vec<bool> = asked.iter().map(|p| folder_gone(b, p)).collect();
        (named, git_says(b, &questions, &asked), gone)
    })
    .await
    .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
    let files = named
        .into_iter()
        .zip(git)
        .zip(gone)
        .enumerate()
        .map(|(i, ((named, git), gone))| {
            let listed = denied
                .as_ref()
                .map(|d| d.get(i).is_some_and(Option::is_some));
            if listed == Some(true) || named {
                Privacy::Denied
            } else if git == Git::Ignored {
                Privacy::Ignored
            } else if listed.is_none() || git == Git::NotKnown || gone {
                Privacy::NotKnown
            } else {
                Privacy::Normal
            }
        })
        .collect();
    Ok(files)
}

/// Whether the folder of PATH is gone: what was in it cannot be judged, so its file is not called normal.
fn folder_gone(b: &saman::Blocking, path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| !dir.as_os_str().is_empty() && !eitri::fs::present(b, dir))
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
fn top_of<'a>(b: &saman::Blocking, name: &'a Path) -> Option<&'a Path> {
    name.ancestors()
        .skip(1)
        .find(|d| eitri::fs::present(b, d.join(".git")))
}

/// PATH as git may name it: in the true folder, and, when it is a link, the file that it leads to. An error when the disk
/// does not say.
fn names(b: &saman::Blocking, path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(Vec::new());
    };
    let truly = |p: &Path| match eitri::fs::canonicalize(b, p) {
        Ok(p) => Ok(Some(p)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let mut out = vec![truly(dir)?.unwrap_or_else(|| dir.to_path_buf()).join(name)];
    out.extend(truly(path)?.filter(|p| *p != out[0]));
    Ok(out)
}

/// What git says of each of PATHS, one question for each repository: the one of the nearest folder above the file that
/// holds a `.git`. Equal ones that QUESTIONS has running are joined.
fn git_says(b: &saman::Blocking, questions: &GitQuestions, paths: &[PathBuf]) -> Vec<Git> {
    let mut says = vec![Git::default(); paths.len()];
    let mut asks: BTreeMap<PathBuf, Vec<(usize, PathBuf)>> = BTreeMap::new();
    for (i, path) in paths.iter().enumerate() {
        let Ok(names) = names(b, path) else {
            says[i] = Git::NotKnown;
            continue;
        };
        for name in names {
            let top = top_of(b, &name);
            if let Some(top) = top
                && let Ok(rel) = name.strip_prefix(top)
            {
                let ask = (i, rel.to_path_buf());
                asks.entry(top.to_path_buf()).or_default().push(ask);
            }
        }
    }
    for (top, files) in asks {
        let rels: Vec<PathBuf> = files.iter().map(|(_, rel)| rel.clone()).collect();
        let ignored = questions.ask((top.clone(), rels.clone()), || {
            let rels: Vec<&Path> = rels.iter().map(PathBuf::as_path).collect();
            stofn::git::ignored(b, &top, &rels)
                .inspect_err(|e| {
                    tracing::warn!("git does not say what it ignores in {}: {e}", top.display());
                })
                .ok()
        });
        for (i, rel) in &files {
            let word = match &ignored {
                Some(set) if set.contains(rel) => Git::Ignored,
                Some(_) => Git::NotIgnored,
                None => Git::NotKnown,
            };
            says[*i] = says[*i].max(word);
        }
    }
    says
}

/// The rule of the trees of the agents' steps ([`laekr::snapshot::KeepOut`]): a tree holds no copy of a file of the
/// deny list. The names of secrets and what git ignores are left out by the trees themselves.
struct KeptOut(Weak<Front>);

impl KeptOut {
    fn front(&self) -> villa::Result<Arc<Front>> {
        let front = self.0.upgrade();
        front.ok_or_else(|| villa::Error::cancelled("the hub is ending"))
    }
}

impl laekr::snapshot::KeepOut for KeptOut {
    fn reaches(&self, b: &saman::Blocking, worktree: &Path) -> villa::Result<bool> {
        let root = eitri::fs::canonicalize(b, worktree)?;
        let front = self.front()?;
        let asked = saman::apart(b, "checkpoints:deny", async move {
            front.search.deny_reaches(&root).await
        })?;
        asked.map_err(|e| villa::Error::unavailable(e.message))
    }

    fn kept_out(
        &self,
        b: &saman::Blocking,
        worktree: &Path,
        paths: &[PathBuf],
    ) -> villa::Result<Vec<bool>> {
        let front = self.front()?;
        let asked = paths.iter().map(|p| worktree.join(p)).collect();
        let whys = saman::apart(b, "checkpoints:deny", async move {
            front.search.refusals(asked).await
        })?;
        let whys = whys.map_err(|e| villa::Error::unavailable(e.message))?;
        Ok(whys.iter().map(Option::is_some).collect())
    }
}

/// DIR, the hub's checkpoints folder, with its rule: its trees hold no copy of a file that the user keeps out.
pub(crate) fn checkpoints(front: &Arc<Front>, dir: PathBuf) -> laekr::snapshot::Checkpoints {
    let rule = KeptOut(Arc::downgrade(front));
    laekr::snapshot::Checkpoints::new(dir, Arc::new(rule))
}

#[cfg(test)]
mod tests {
    //! test-pattern: forced order: the first question runs until the second one stands at it.

    use super::*;

    #[test]
    fn equal_questions_at_one_moment_are_asked_once_and_a_later_one_anew() {
        saman::entry(|b| {
            let questions: Arc<Questions<u8, u32>> = Arc::default();
            let (started, is_running) = std::sync::mpsc::channel();
            let (end, ended) = std::sync::mpsc::channel::<()>();
            let ask = {
                let questions = questions.clone();
                move |b: &saman::Blocking| {
                    questions.ask(1, || {
                        started.send(()).unwrap();
                        saman::recv(b, &ended).unwrap();
                        1
                    })
                }
            };
            let first = saman::spawn_thread("test:first", ask).unwrap();
            saman::recv(b, &is_running).unwrap();
            let second = {
                let questions = questions.clone();
                saman::spawn_thread("test:second", move |_| questions.ask(1, || 2)).unwrap()
            };
            // the second caller holds the running question (the map, the first and itself), or has asked on its own
            let holders = || saman::lock(&questions.open).get(&1).map(Arc::strong_count);
            while holders() < Some(3) && !second.is_finished() {
                std::thread::yield_now();
            }
            end.send(()).unwrap();
            assert_eq!(saman::join(b, first).unwrap(), 1);
            assert_eq!(saman::join(b, second).unwrap(), 1);
            assert_eq!(questions.ask(1, || 3), 3, "nothing is kept");
        })
        .unwrap();
    }

    #[test]
    fn a_path_in_a_worktree_that_is_gone_is_private() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            assert!(!folder_gone(b, &dir.path().join("a.rs")));
            assert!(folder_gone(b, &dir.path().join("removed/a.rs")));
            assert!(!folder_gone(b, Path::new("a.rs")));
        })
        .unwrap();
    }
}
