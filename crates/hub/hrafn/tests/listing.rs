//! A project's listings share one snapshot, one listing at a time: a listing that begins while another runs waits for it
//! and reuses what it read, so the files are hashed once.
//!
//! test-pattern: pure (D) over a real repository in a temp dir; the two callers are real threads, and the first one's
//! hash call is held until the second has begun (a bound of spins ends the hold of a call that must wait for the first).

use hrafn::files::Listing;
use hrafn::{Config, GitCli};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

/// GitCli, counting the paths each `blobs` call hashed; the first call waits for BEGAN to reach two.
struct Hashes {
    hashed: Mutex<Vec<String>>,
    calls: AtomicU32,
    began: Arc<AtomicU32>,
}

impl hrafn::Git for Hashes {
    fn ls_files(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.ls_files(b, root)
    }
    fn ignored(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.ignored(b, root)
    }
    fn blobs(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        saman::lock(&self.hashed).extend(paths.iter().cloned());
        if self.calls.fetch_add(1, SeqCst) == 0 {
            for _ in 0..5_000_000 {
                if self.began.load(SeqCst) == 2 {
                    break;
                }
                std::hint::spin_loop();
            }
        }
        GitCli.blobs(b, root, paths)
    }
    fn head(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<String> {
        GitCli.head(b, root)
    }
    fn nested(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.nested(b, root)
    }
    fn generated(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        GitCli.generated(b, root, paths)
    }
    fn history(
        &self,
        b: &saman::Blocking,
        root: &Path,
        limit: usize,
    ) -> std::io::Result<Vec<hrafn::Commit>> {
        GitCli.history(b, root, limit)
    }
    fn show(
        &self,
        b: &saman::Blocking,
        root: &Path,
        rev: &str,
        path: &str,
    ) -> std::io::Result<Vec<u8>> {
        GitCli.show(b, root, rev, path)
    }
}

#[test]
fn two_listings_at_once_hash_each_file_once() {
    saman::entry(|b| {
        let dir = tempfile::tempdir_in(eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap())
            .unwrap();
        crate::gitfx::git(b, dir.path(), &["init", "-q"]);
        for (p, c) in [("a.el", "a\n"), ("b.el", "b\n"), ("c.rs", "fn c() {}\n")] {
            eitri::replace_file(b, &dir.path().join(p), c.as_bytes()).unwrap();
            // backdated: a file written this moment is read again by every listing
            let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
            eitri::open_lock(b, &dir.path().join(p), 0o600)
                .unwrap()
                .set_modified(then)
                .unwrap();
        }
        crate::gitfx::git(b, dir.path(), &["add", "-A"]);
        let began = Arc::new(AtomicU32::new(0));
        let git = Arc::new(Hashes {
            hashed: Mutex::default(),
            calls: AtomicU32::new(0),
            began: Arc::clone(&began),
        });
        let listing = Arc::new(Listing::default());
        let root = Arc::new(dir.path().to_path_buf());
        let callers: Vec<_> = (0..2)
            .map(|_| {
                let (listing, git, root, began) = (
                    Arc::clone(&listing),
                    Arc::clone(&git),
                    Arc::clone(&root),
                    Arc::clone(&began),
                );
                saman::spawn_thread("listing", move |b| {
                    began.fetch_add(1, SeqCst);
                    listing
                        .list(
                            b,
                            &root,
                            &*git,
                            &Config::default(),
                            &|_: &saman::Blocking, _: &str| true,
                            hrafn::chunk::Kinds::opened(),
                        )
                        .unwrap()
                })
                .unwrap()
            })
            .collect();
        let lists: Vec<_> = callers
            .into_iter()
            .map(|c| saman::join(b, c).expect("a listing ends"))
            .collect();
        assert_eq!(lists[0], lists[1], "the same list");
        let mut hashed = saman::lock(&git.hashed).clone();
        hashed.sort();
        assert_eq!(
            hashed,
            ["a.el", "b.el", "c.rs"],
            "each file was hashed once, by the first listing: the second reused what it read"
        );
    })
    .unwrap();
}
