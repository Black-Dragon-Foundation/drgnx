//! A frozen tree as the check graph reads it (docs/develop/hub.md, "Runners: checks"): the commit's files with the
//! uncommitted changes laid over them, all as they were when the check was submitted. The committed files come from git
//! and the changed ones from the hub's blob store, so an edit made in the worktree afterwards reaches neither the
//! graph nor the job a runner syncs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use forseti::passkey::{self, TreeFile};
use hofr::ManifestEntry;
use sha2::{Digest, Sha256 as Sha};
use sleipnir::artifact::image::TreeFiles;

use super::netid::Files;
use super::sync::{self, Frozen};

/// What the overlay did to one path.
enum Change {
    /// The file's bytes are in the blob store under this sha256.
    Put([u8; 32]),
    Deleted,
}

/// A frozen tree: [`TreeFiles`] over its commit and its overlay.
pub struct FrozenFiles {
    top: PathBuf,
    commit: String,
    frozen: Frozen,
    changed: BTreeMap<String, Change>,
    paths: BTreeSet<String>,
    /// Every file with its git mode and blob id: the commit's, the overlay's laid over them, then the declared extras.
    /// It equals what a runner's slot holds after it syncs these inputs (the recorded keys' listing proof).
    files: Vec<TreeFile>,
    /// `(path, git blob id)` of `files`, in the same order: the view that artifact globs read. Built with `files`,
    /// from the same rows, and never changed.
    listing: Vec<(String, String)>,
}

fn path_of(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

impl FrozenFiles {
    /// FROZEN's tree: its commit's listing read from git, the overlay's files read from the store.
    pub fn new(b: &saman::Blocking, frozen: &Frozen) -> villa::Result<FrozenFiles> {
        let top = frozen.worktree.clone();
        let committed = sync::tree_files(b, &top, &frozen.tree)?;
        // the overlay, then the extras over it: the order a runner lays them over the commit
        let mut changed = BTreeMap::new();
        let mut modes = BTreeMap::new();
        for e in frozen.manifest.iter().chain(&frozen.extras) {
            match e {
                ManifestEntry::File {
                    path, sha256, mode, ..
                } => {
                    changed.insert(path_of(path), Change::Put(sha256.0));
                    modes.insert(path_of(path), passkey::git_mode(*mode));
                }
                ManifestEntry::Deleted { path } => {
                    changed.insert(path_of(path), Change::Deleted);
                }
            }
        }
        let mut by_path: BTreeMap<String, TreeFile> =
            committed.into_iter().map(|t| (t.path.clone(), t)).collect();
        for (path, change) in &changed {
            match change {
                Change::Deleted => {
                    by_path.remove(path);
                }
                Change::Put(sha) => {
                    let bytes = eitri::fs::read(b, sync::blob_path(frozen, sha))
                        .map_err(|e| villa::Error::io(format!("{path}: {e}")))?;
                    let mode = modes.get(path).copied();
                    by_path.insert(
                        path.clone(),
                        TreeFile {
                            path: path.clone(),
                            mode,
                            blob: sleipnir::sync::returned::blob_id(&bytes),
                        },
                    );
                }
            }
        }
        let files: Vec<TreeFile> = by_path.into_values().collect();
        Ok(FrozenFiles {
            top,
            commit: frozen.commit.clone(),
            frozen: frozen.clone(),
            changed,
            paths: files.iter().map(|t| t.path.clone()).collect(),
            listing: files
                .iter()
                .map(|t| (t.path.clone(), t.blob.clone()))
                .collect(),
            files,
        })
    }

    /// [`FrozenFiles::new`] for a caller on a runtime worker: git runs in the git class, and the caller's task waits
    /// for it without holding its worker.
    pub async fn open(frozen: &Frozen) -> villa::Result<std::sync::Arc<FrozenFiles>> {
        let frozen = frozen.clone();
        saman::blocking::GIT
            .run("frozen-open", move |b| FrozenFiles::new(b, &frozen))
            .await?
            .map(std::sync::Arc::new)
    }

    /// The texts of PATHS (`None` for a path the tree lacks), read in the git class.
    pub async fn texts(
        self: &std::sync::Arc<Self>,
        paths: Vec<String>,
    ) -> villa::Result<Vec<Option<String>>> {
        let files = self.clone();
        saman::blocking::GIT
            .run("frozen-texts", move |b| {
                paths.iter().map(|p| files.text(b, p)).collect()
            })
            .await
    }

    /// `(path, git blob id)` of the tree's files: what an artifact's `inputs` globs are matched on.
    pub fn listing(&self) -> &[(String, String)] {
        &self.listing
    }

    /// The tree's files with their modes: what the unit keys and the recorded manifests read.
    pub fn files(&self) -> &[TreeFile] {
        &self.files
    }

    fn bytes(&self, b: &saman::Blocking, path: &str) -> Option<Vec<u8>> {
        match self.changed.get(path) {
            Some(Change::Deleted) => None,
            Some(Change::Put(sha)) => eitri::fs::read(b, sync::blob_path(&self.frozen, sha)).ok(),
            None => self
                .paths
                .contains(path)
                .then(|| {
                    sync::show_file(b, &self.top, &self.commit, path)
                        .ok()
                        .flatten()
                })
                .flatten()
                .map(String::into_bytes),
        }
    }
}

impl TreeFiles for FrozenFiles {
    fn sha256(&self, b2: &saman::Blocking, path: &str) -> Option<String> {
        let bytes = self.bytes(b2, path)?;
        Some(
            Sha::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }

    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        String::from_utf8(self.bytes(b, path)?).ok()
    }

    fn is_dir(&self, path: &str) -> bool {
        let p = path.trim_end_matches('/');
        p.is_empty()
            || p == "."
            || self
                .paths
                .range(format!("{p}/")..)
                .next()
                .is_some_and(|x| x.starts_with(&format!("{p}/")))
    }

    fn files_under(&self, dir: &str) -> Vec<String> {
        let d = dir.trim_end_matches('/');
        let prefix = if d.is_empty() || d == "." {
            String::new()
        } else {
            format!("{d}/")
        };
        self.paths
            .iter()
            .filter_map(|p| p.strip_prefix(&prefix).map(String::from))
            .collect()
    }
}

/// The files of the base commit, as a networked entry's identity reads them.
pub struct BaseFiles {
    top: PathBuf,
    commit: String,
    files: Vec<TreeFile>,
}

impl BaseFiles {
    /// The files of COMMIT, listed by the git of the worktree TOP.
    pub fn new(b: &saman::Blocking, top: &Path, commit: String) -> villa::Result<BaseFiles> {
        Ok(BaseFiles {
            files: sync::tree_files(b, top, &commit)?,
            top: top.to_path_buf(),
            commit,
        })
    }

    pub fn commit(&self) -> &str {
        &self.commit
    }
}

impl Files for BaseFiles {
    fn files(&self) -> &[TreeFile] {
        &self.files
    }
    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        sync::show_file(b, &self.top, &self.commit, path)
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    mod rk;

    fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output(b)
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// A repository with a committed `.drgnx/jobs.toml` and `a`, and a worktree edit of `a`.
    fn frozen_repo(b: &saman::Blocking, t: &Path) -> (PathBuf, Frozen) {
        let work = t.join("work");
        eitri::fs::create_dir_all(b, work.join(".drgnx")).unwrap();
        git(b, t, &["init", "-q", work.to_str().unwrap()]);
        eitri::fs::write(b, work.join(".drgnx/jobs.toml"), "project = \"p\"\n").unwrap();
        eitri::fs::write(b, work.join("a"), "one\n").unwrap();
        git(b, &work, &["add", "-A"]);
        git(b, &work, &["commit", "-qm", "first"]);
        // an uncommitted edit and a new file: the overlay
        eitri::fs::write(b, work.join("a"), "two\n").unwrap();
        eitri::fs::write(b, work.join("new"), "n\n").unwrap();
        let f = sync::freeze(
            b,
            &work,
            &[],
            sync::Visibility::Private,
            false,
            &t.join("blobs"),
        )
        .unwrap();
        (work, f)
    }

    /// [D] pure (temp repo, real git): the tree as frozen: the overlay over the commit, whatever the worktree holds later
    #[test]
    fn an_edit_after_submit_never_reaches_the_job() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (work, frozen) = frozen_repo(b, t.path());
            let files = FrozenFiles::new(b, &frozen).unwrap();
            assert_eq!(
                files.text(b, "a").as_deref(),
                Some("two\n"),
                "the overlay is laid over the commit"
            );
            assert_eq!(files.text(b, "new").as_deref(), Some("n\n"));
            assert_eq!(
                files.text(b, ".drgnx/jobs.toml").as_deref(),
                Some("project = \"p\"\n")
            );
            let before = files.sha256(b, "a");
            let listed = files.listing().to_vec();
            // edits after the freeze: the changed file, the committed project file, a file deleted
            eitri::fs::write(b, work.join("a"), "three\n").unwrap();
            eitri::fs::write(b, work.join(".drgnx/jobs.toml"), "project = \"other\"\n").unwrap();
            eitri::fs::remove_file(b, work.join("new")).unwrap();
            assert_eq!(files.text(b, "a").as_deref(), Some("two\n"));
            assert_eq!(files.sha256(b, "a"), before);
            assert_eq!(files.text(b, "new").as_deref(), Some("n\n"));
            assert_eq!(
                files.text(b, ".drgnx/jobs.toml").as_deref(),
                Some("project = \"p\"\n")
            );
            assert_eq!(files.listing(), listed.as_slice());
            // and a second reader built from the same freeze agrees
            let again = FrozenFiles::new(b, &frozen).unwrap();
            assert_eq!(again.text(b, "a").as_deref(), Some("two\n"));
        })
        .unwrap();
    }

    /// [D] pure (temp repo, real git; step 9 rows v8): an untracked file under a protected path (a check's own `--out`
    /// folder in `.claude/tmp`) is no input: the freeze leaves it out, so the frozen tree reads and its key ignores it
    #[test]
    fn a_protected_untracked_file_is_no_input() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (work, before) = frozen_repo(b, t.path());
            eitri::fs::create_dir_all(b, work.join(".claude/tmp/check/fx1")).unwrap();
            eitri::fs::write(b, work.join(".claude/tmp/check/fx1/summary.txt"), "x\n").unwrap();
            let after = sync::freeze(
                b,
                &work,
                &[],
                sync::Visibility::Private,
                false,
                &t.path().join("blobs"),
            )
            .unwrap();
            let files = FrozenFiles::new(b, &after);
            assert!(files.is_ok(), "the tree reads: {:?}", files.err());
            assert_eq!(after.input_key, before.input_key, "the key ignores it");
        })
        .unwrap();
    }

    /// [C] handshake (temp repo, real git, the git class held): opening a frozen tree and reading its texts wait for a
    /// git thread as tasks. The class counts each as waiting while the pool's only worker runs another task.
    #[test]
    fn check_inputs_run_git_in_the_git_class() {
        saman::entry(|b| {
            use saman::blocking::GIT;
            use std::time::Duration;
            let t = tempfile::tempdir().unwrap();
            let (_, frozen) = frozen_repo(b, t.path());
            let rt = saman::Executor::new(1).unwrap();
            let held = raun::hold(&rt.handle(), &GIT);
            let opening = {
                let frozen = frozen.clone();
                rt.spawn("test:open", async move { FrozenFiles::open(&frozen).await })
            };
            assert!(
                raun::wait_for(Duration::from_secs(10), || GIT.now().waiting >= 1).is_ok(),
                "opening waits for a git thread: {:?}",
                GIT.now()
            );
            let probe = rt.spawn("test:probe", async { 1 });
            assert!(
                raun::wait_for(Duration::from_secs(10), || probe.is_finished()).is_ok(),
                "another task ran on the pool's only worker"
            );
            assert!(!opening.is_finished(), "opening went on without git");
            held.release();
            let files = rt.block_on(opening).unwrap().unwrap();
            let held = raun::hold(&rt.handle(), &GIT);
            let reading = {
                let files = files.clone();
                rt.spawn("test:texts", async move {
                    files.texts(vec!["a".into(), "missing".into()]).await
                })
            };
            assert!(
                raun::wait_for(Duration::from_secs(10), || GIT.now().waiting >= 1).is_ok(),
                "reading waits for a git thread: {:?}",
                GIT.now()
            );
            held.release();
            let got = rt.block_on(reading).unwrap().unwrap();
            assert_eq!(got, vec![Some("two\n".to_string()), None]);
        })
        .unwrap();
    }

    /// [D] pure (temp repo, real git): folders and listings as `TreeFiles` has them
    #[test]
    fn folders_and_files_under_a_folder() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (_, frozen) = frozen_repo(b, t.path());
            let files = FrozenFiles::new(b, &frozen).unwrap();
            assert!(files.is_dir(".drgnx"));
            assert!(files.is_dir("."));
            assert!(!files.is_dir("a"));
            assert!(!files.is_dir("missing"));
            assert_eq!(files.files_under(".drgnx"), vec!["jobs.toml".to_string()]);
            assert_eq!(files.files_under(".").len(), 3);
        })
        .unwrap();
    }
}
