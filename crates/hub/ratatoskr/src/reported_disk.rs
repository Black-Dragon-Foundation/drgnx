//! The two hub stores that keep their own rows on the disk engine as reports only (runner disk spec §12): the shadow
//! repositories of the step snapshots (`<state>/hub/checkpoints/<hash>.git`, kind `shadow-repo`; `eykt::snapshot::prune`
//! removes refs inside them) and Hrafn's vector caches (`<state>/vectors/<fingerprint>.db`, kind `vector-cache`; its
//! sweep removes rows inside them). The engine lists their sizes and never plans one: a removal here is the owner's.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use forseti::JobTrust;
use forseti::disk::{DiskItem, ItemKind};
use leidangr::runners::disk::DiskSource;

/// One item of KIND named NAME (its id is `PREFIX/NAME`) of BYTES, last changed at MD's mtime.
fn item(prefix: &str, name: &str, kind: ItemKind, bytes: u64, md: &std::fs::Metadata) -> DiskItem {
    let used = md.mtime().max(0) as u64;
    DiskItem {
        id: format!("{prefix}/{name}"),
        kind,
        owner: name.to_owned(),
        machine: String::new(),
        bytes,
        last_used: used,
        created: used,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: JobTrust::Private,
    }
}

/// The refusal both sources answer to `remove`.
fn not_ours(id: &str) -> villa::Error {
    villa::Error::refused(format!(
        "{id}: its owner removes inside it; the disk engine only reports its size"
    ))
}

/// The `shadow-repos` source.
pub struct ShadowReposSource {
    root: PathBuf,
}

impl ShadowReposSource {
    /// The source of the shadow repositories under ROOT (`<state>/hub/checkpoints`).
    pub fn new(root: PathBuf) -> ShadowReposSource {
        ShadowReposSource { root }
    }
}

impl DiskSource for ShadowReposSource {
    fn name(&self) -> &'static str {
        "shadow-repos"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let rd = match eitri::fs::read_dir(b, &self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for e in rd.flatten() {
            let path = e.path();
            let (Ok(md), Some(name)) = (
                eitri::fs::symlink_metadata(b, &path),
                e.file_name().to_str().map(str::to_owned),
            ) else {
                continue;
            };
            if md.is_dir() && name.ends_with(".git") {
                let bytes = eitri::tree_blocks(b, &path, &|| false).map_or(0, |s| s.bytes);
                out.push(item("shadow-repo", &name, ItemKind::ShadowRepo, bytes, &md));
            }
        }
        Ok(out)
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        true
    }

    fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        Err(not_ours(id))
    }

    fn reports_only(&self) -> bool {
        true
    }
}

/// The `vector-caches` source.
pub struct VectorCachesSource {
    dir: PathBuf,
}

impl VectorCachesSource {
    /// The source of the cache files under DIR (`<state>/vectors`).
    pub fn new(dir: PathBuf) -> VectorCachesSource {
        VectorCachesSource { dir }
    }
}

/// The blocks of FILE and its `-wal` and `-shm` files.
fn with_journals(b: &saman::Blocking, file: &Path) -> u64 {
    let mut total = 0;
    for suffix in ["", "-wal", "-shm"] {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        if eitri::fs::present(b, &path) {
            total += eitri::tree_blocks(b, &path, &|| false).map_or(0, |s| s.bytes);
        }
    }
    total
}

impl DiskSource for VectorCachesSource {
    fn name(&self) -> &'static str {
        "vector-caches"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let rd = match eitri::fs::read_dir(b, &self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for e in rd.flatten() {
            let path = e.path();
            let (Ok(md), Some(name)) = (
                eitri::fs::symlink_metadata(b, &path),
                e.file_name().to_str().map(str::to_owned),
            ) else {
                continue;
            };
            if md.is_file() && name.ends_with(".db") {
                out.push(item(
                    "vector-cache",
                    &name,
                    ItemKind::VectorCache,
                    with_journals(b, &path),
                    &md,
                ));
            }
        }
        Ok(out)
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        true
    }

    fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        Err(not_ours(id))
    }

    fn reports_only(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D) over a temp folder: the folders and files are made by hand.

    use super::*;
    use leidangr::runners::disk::DiskRegister;
    use sleipnir::sync::guard::{self, Df};
    use std::collections::BTreeSet;

    /// [D] pure (spec §12): the repositories and the cache files are listed with their kinds and sizes, a pass on a full
    /// disk removes none of them, and a direct `remove` is refused.
    #[test]
    fn the_shadow_repositories_and_the_vector_caches_are_reported_and_never_planned() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (checkpoints, vectors) = (d.path().join("checkpoints"), d.path().join("vectors"));
            let repo = checkpoints.join("00000000000000aa.git");
            eitri::fs::create_dir_all(b, &repo).unwrap();
            eitri::replace_file(b, &repo.join("pack"), &[b'p'; 16384]).unwrap();
            eitri::fs::create_dir_all(b, &vectors).unwrap();
            eitri::replace_file(b, &vectors.join("0123456789abcdef.db"), &[b'v'; 16384]).unwrap();
            eitri::replace_file(b, &vectors.join("0123456789abcdef.db-wal"), &[b'w'; 8192])
                .unwrap();
            let shadow = ShadowReposSource::new(checkpoints);
            let cache = VectorCachesSource::new(vectors.clone());
            let repos = shadow.items(b, 0).unwrap();
            assert_eq!(repos.len(), 1);
            assert_eq!(repos[0].kind, ItemKind::ShadowRepo);
            assert_eq!(repos[0].id, "shadow-repo/00000000000000aa.git");
            assert!(repos[0].bytes >= 16384, "{:?}", repos[0]);
            let files = cache.items(b, 0).unwrap();
            assert_eq!(files.len(), 1, "the journal is part of its cache");
            assert_eq!(files[0].kind, ItemKind::VectorCache);
            assert!(files[0].bytes >= 24576, "{:?}", files[0]);
            assert!(shadow.remove(b, &repos[0].id).is_err());
            assert!(cache.remove(b, &files[0].id).is_err());
            let mut reg = DiskRegister::new();
            reg.add_source(std::sync::Arc::new(shadow));
            reg.add_source(std::sync::Arc::new(cache));
            let full = Df {
                total: 1000 * guard::GB,
                avail: guard::GB,
            };
            let policy = reg.hub_policy(full.total, None);
            let done = reg.run_sources(b, full, &policy, &BTreeSet::new(), 2_000_000_000);
            assert!(done.is_empty(), "{done:?}");
            assert!(
                eitri::fs::present(b, &repo)
                    && eitri::fs::present(b, vectors.join("0123456789abcdef.db"))
            );
        })
        .unwrap();
    }
}
