//! Test repositories with real git, and a blob store over a directory (what the hub would have sent).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::capture::{Entry, Inputs};
use super::hex;
use super::slot::Blobs;

/// The user's git in a test: plain git in `dir`, with no system or global config and a fixed identity.
pub fn user_git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut spec = crate::tool::spec(
        Path::new("git"),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "init.defaultBranch=main",
        ],
        &[
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
    );
    spec.args.extend(args.iter().map(std::ffi::OsString::from));
    spec.cwd = Some(dir.to_path_buf());
    let out = draugr::run(b, spec, std::time::Duration::from_secs(120)).expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", out.stderr_text());
    out.stdout
}

pub fn path(root: &Path, rel: &[u8]) -> PathBuf {
    root.join(OsStr::from_bytes(rel))
}

pub fn write(b: &saman::Blocking, root: &Path, rel: &[u8], bytes: &[u8]) {
    let p = path(root, rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, std::path::Path::new(&p), AsRef::<[u8]>::as_ref(&bytes)).unwrap();
}

/// A repository at `dir/repo` with `files` committed; returns its path and the commit.
pub fn repo(b: &saman::Blocking, dir: &Path, files: &[(&[u8], &[u8])]) -> (PathBuf, String) {
    let repo = dir.join("repo");
    eitri::fs::create_dir_all(b, &repo).unwrap();
    user_git(b, &repo, &["init", "-q"]);
    for (rel, bytes) in files {
        write(b, &repo, rel, bytes);
    }
    user_git(b, &repo, &["add", "-A"]);
    user_git(b, &repo, &["commit", "-qm", "one"]);
    let commit = head(b, &repo);
    (repo, commit)
}

pub fn commit_all(b: &saman::Blocking, repo: &Path, msg: &str) -> String {
    user_git(b, repo, &["add", "-A"]);
    user_git(b, repo, &["commit", "-qm", msg]);
    head(b, repo)
}

pub fn head(b: &saman::Blocking, repo: &Path) -> String {
    String::from_utf8(user_git(b, repo, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_string()
}

/// The blobs a hub would have sent: each overlay file's bytes (a link's target), named by its sha256 hex.
pub struct DirBlobs {
    pub dir: PathBuf,
}

impl DirBlobs {
    pub fn of(b: &saman::Blocking, dir: &Path, repo: &Path, inputs: &Inputs) -> DirBlobs {
        eitri::fs::create_dir_all(b, dir).unwrap();
        for e in inputs.manifest.iter().chain(&inputs.extras) {
            if let Entry::File {
                path: rel, sha256, ..
            } = e
            {
                let src = path(repo, rel);
                let meta = eitri::fs::symlink_metadata(b, &src).unwrap();
                let bytes = if meta.file_type().is_symlink() {
                    eitri::fs::read_link(b, &src)
                        .unwrap()
                        .as_os_str()
                        .as_bytes()
                        .to_vec()
                } else {
                    eitri::fs::read(b, &src).unwrap()
                };
                eitri::replace_file(
                    b,
                    std::path::Path::new(&dir.join(hex(sha256))),
                    AsRef::<[u8]>::as_ref(&bytes),
                )
                .unwrap();
            }
        }
        DirBlobs {
            dir: dir.to_path_buf(),
        }
    }
}

impl Blobs for DirBlobs {
    fn path(&self, sha256: &[u8; 32]) -> PathBuf {
        self.dir.join(hex(sha256))
    }
}

/// Every name under `root` (raw bytes, relative) with its kind and contents, never following a link.
pub fn tree(b2: &saman::Blocking, root: &Path) -> BTreeMap<Vec<u8>, String> {
    fn walk(b: &saman::Blocking, root: &Path, dir: &Path, out: &mut BTreeMap<Vec<u8>, String>) {
        for e in eitri::fs::read_dir(b, dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec();
            let ft = e.file_type().unwrap();
            if ft.is_symlink() {
                out.insert(
                    rel,
                    format!("link {}", eitri::fs::read_link(b, &p).unwrap().display()),
                );
            } else if ft.is_dir() {
                out.insert(rel, "dir".into());
                walk(b, root, &p, out);
            } else {
                out.insert(
                    rel,
                    format!(
                        "file {}",
                        String::from_utf8_lossy(&eitri::fs::read(b, &p).unwrap())
                    ),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(b2, root, root, &mut out);
    out
}

/// A script at `at` that appends `name` to `marker` when anything runs it.
pub fn marker_script(b: &saman::Blocking, at: &Path, marker: &Path, name: &str) {
    eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
    hlaup::write(
        b,
        at,
        format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
    )
    .unwrap();
}

/// Every hook git may run while a checkout is updated, so a git that read the planted dir would run one.
pub const HOOKS: &[&str] = &[
    "post-checkout",
    "post-index-change",
    "reference-transaction",
    "pre-commit",
    "post-commit",
    "post-merge",
    "pre-auto-gc",
    "post-rewrite",
    "pre-push",
    "fsmonitor-watchman",
];
