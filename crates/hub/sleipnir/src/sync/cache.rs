//! Caches on a runner, partitioned by trust and by role (docs/develop/sleipnir.md, "Disk and caches"; design 6.3).
//!
//! Every writable cache a job's suite declares is a folder `<root>/cache/<project>/<trust>/<role>/<name>/`, so a job of
//! one job trust never reads what a job of another wrote, and a gate never reads what an author's run wrote: an
//! author's job writes its own partition and sees the gate's read-only ([`Mount::gate_ro`]); a gate sees only its own.
//! `private+keys` jobs also get a fresh target dir of their own, never the slot's, so a keyed release job never runs
//! what an unkeyed job's `build.rs` left. A `private` cache is one empty folder per running job (a dnf cache: two runs
//! on one fail); a `locked` one is shared and the hub lets one job hold it at a time.

use std::path::{Path, PathBuf};

use forseti::disk::{DiskItem, ItemKind};
use forseti::{JobTrust, OutputDecl, Role, Sharing};

use super::register::Register;
use super::slot::trust_word;

/// One word of a cache's path as one path component: letters, digits, `_`, `-` and `.` (not first) stay, every other
/// byte is `%XX`, so no two words share a folder and none leaves its parent.
pub(crate) fn component(word: &str) -> String {
    if word.is_empty() {
        return "%".into();
    }
    let mut s = String::with_capacity(word.len());
    for (i, b) in word.bytes().enumerate() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || (b == b'.' && i > 0) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// The folder of cache `name` for `project`'s jobs of trust `trust` and role `role`: `cache_dir`'s partition. The role is
/// in the path, so no job of one role reads the other's.
pub fn dir(root: &Path, project: &str, trust: JobTrust, role: Role, name: &str) -> PathBuf {
    trust_dir(root, project, trust)
        .join(role.name())
        .join(component(name))
}

/// `<root>/cache/<project>/<trust>`.
fn trust_dir(root: &Path, project: &str, trust: JobTrust) -> PathBuf {
    root.join("cache")
        .join(component(project))
        .join(trust_word(trust))
}

/// A cache a job declares, and where it goes inside the container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuiteCache {
    pub name: String,
    pub inside: String,
    pub sharing: Sharing,
    /// Above this many bytes the guard trims the cache between jobs (a compiler cache's default is
    /// [`forseti::disk::COMPILER_CACHE_GB`]); none: only its age and the floor decide.
    pub budget_bytes: Option<u64>,
    /// The variable that sets the tool's own size limit (the preset's `size-env`): [`size_vars`] sets it.
    pub size_env: Option<String>,
}

impl From<&forseti::CacheSpec> for SuiteCache {
    fn from(c: &forseti::CacheSpec) -> SuiteCache {
        SuiteCache {
            name: c.name.clone(),
            inside: c.inside.clone(),
            sharing: c.sharing,
            budget_bytes: c.budget_bytes(),
            size_env: c.size_env.clone(),
        }
    }
}

/// The variables that give each of SUITE_CACHES with a `size-env` and a budget its share, in MiB (`<n>M`, the form
/// sccache and ccache read): the tool trims at write time in its own order, and the guard removes the whole cache only
/// when it is far over (runner disk spec §5.3).
pub fn size_vars(suite_caches: &[SuiteCache]) -> Vec<(String, String)> {
    suite_caches
        .iter()
        .filter_map(|c| {
            let var = c.size_env.as_ref()?;
            let mib = c.budget_bytes? >> 20;
            Some((var.clone(), format!("{mib}M")))
        })
        .collect()
}

/// What `mounts_for` needs to know of a job.
#[derive(Clone, Debug)]
pub struct CacheJob<'a> {
    pub root: &'a Path,
    pub project: &'a str,
    pub trust: JobTrust,
    /// An author's run or a gate's: which partition the job writes.
    pub role: Role,
    /// The attempt's id, `<job>.<attempt>`: its folder is `<root>/jobs/<id>/`.
    pub id: &'a str,
    /// The folder of the attempt's outputs (one subfolder per declared output); a keyed job's are made fresh instead.
    pub outputs_dir: &'a Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    Output,
    Cache,
}

/// A host folder mounted read-write into the job's container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub host: PathBuf,
    pub inside: String,
    pub kind: MountKind,
    /// An author's job also sees the gate's partition of the cache, read-only: its folder and the cache's name. A
    /// gate's job, and a `private` cache, have none.
    pub gate_ro: Option<(PathBuf, String)>,
}

/// One mount per declared output (first) and one per declared cache.
pub fn mounts_for(
    job: &CacheJob,
    outputs: &[OutputDecl],
    suite_caches: &[SuiteCache],
) -> Vec<Mount> {
    let outputs_dir = match job.trust {
        JobTrust::PrivateKeys => job
            .root
            .join("jobs")
            .join(component(job.id))
            .join("outputs"),
        JobTrust::Public | JobTrust::Private => job.outputs_dir.to_path_buf(),
    };
    // a stage with no declared outputs gets no build folder
    let mut out: Vec<Mount> = outputs
        .iter()
        .map(|o| Mount {
            host: outputs_dir.join(component(&o.name)),
            inside: forseti::outputs::inside_of(o),
            kind: MountKind::Output,
            gate_ro: None,
        })
        .collect();
    for c in suite_caches {
        let (host, gate_ro) = match c.sharing {
            Sharing::Shared | Sharing::Locked => (
                dir(job.root, job.project, job.trust, job.role, &c.name),
                (job.role == Role::Author).then(|| {
                    (
                        dir(job.root, job.project, job.trust, Role::Gate, &c.name),
                        c.name.clone(),
                    )
                }),
            ),
            // `@` is never left as it is in a word, so `<name>@<id>` is no other cache's folder
            Sharing::Private => (
                trust_dir(job.root, job.project, job.trust)
                    .join(job.role.name())
                    .join(format!("{}@{}", component(&c.name), component(job.id))),
                None,
            ),
        };
        out.push(Mount {
            host,
            inside: c.inside.clone(),
            kind: MountKind::Cache,
            gate_ro,
        });
    }
    out
}

/// The caches of a job with a network (an entry with `hosts`): every one is `private`, whatever the pack said, so what
/// a networked run reads or writes is its own and never another job's (no `shared` or `locked` cache carries what the
/// network brought, or an attacker's bytes, to the next job).
pub fn for_network(caches: Vec<SuiteCache>) -> Vec<SuiteCache> {
    caches
        .into_iter()
        .map(|c| SuiteCache {
            sharing: Sharing::Private,
            ..c
        })
        .collect()
}

/// The name of an image build's package cache (a folder of the runner's cache tree).
pub const IMAGE_BUILD_CACHE: &str = "image-build";

/// The caches SPEC's job mounts as the launch reads them: every one private when the job has a network.
pub fn spec_caches(spec: &forseti::JobSpec) -> Vec<SuiteCache> {
    let all: Vec<SuiteCache> = spec.derived.caches.iter().map(SuiteCache::from).collect();
    if spec.derived.hosts.is_empty() {
        all
    } else {
        for_network(all)
    }
}

/// The disk register's ids of every cache folder the attempt ID of SPEC mounts: its own caches as the launch mounts them
/// ([`spec_caches`]), the gate's read-only partition of each shared one that an author's job also sees, and an image
/// build's package cache. The one list that the runner's pass and the hub's pins keep while the job runs.
pub fn mounted_item_ids(spec: &forseti::JobSpec, id: &str) -> Vec<String> {
    let (project, trust) = (spec.project.as_str(), spec.trust);
    let caches = spec_caches(spec);
    let mut ids = item_ids(project, trust, spec.role, id, &caches);
    if spec.role == Role::Author {
        let shared: Vec<SuiteCache> = caches
            .iter()
            .filter(|c| matches!(c.sharing, Sharing::Shared | Sharing::Locked))
            .cloned()
            .collect();
        ids.extend(item_ids(project, trust, Role::Gate, id, &shared));
    }
    if spec
        .derived
        .build
        .as_ref()
        .is_some_and(|b| b.kind == "image")
    {
        ids.extend(item_ids(project, trust, spec.role, id, &[image_build()]));
    }
    ids
}

/// An image build's package cache.
fn image_build() -> SuiteCache {
    SuiteCache {
        name: IMAGE_BUILD_CACHE.into(),
        inside: String::new(),
        sharing: Sharing::Shared,
        budget_bytes: None,
        size_env: None,
    }
}

/// The disk register's ids of the cache folders that SPEC's job writes and that another job may write at the same time: its
/// `shared` caches but a compiler's (whose files no tool locks for the length of a job), and an image build's package
/// cache. Two running jobs with one of them in common can wait for each other's file locks.
pub fn written_in_common(spec: &forseti::JobSpec) -> Vec<String> {
    let mut caches: Vec<SuiteCache> = vec![];
    if spec.derived.hosts.is_empty() {
        caches.extend(
            spec.derived
                .caches
                .iter()
                .filter(|c| c.sharing == Sharing::Shared && c.kind.as_deref() != Some("compiler"))
                .map(SuiteCache::from),
        );
    }
    if spec
        .derived
        .build
        .as_ref()
        .is_some_and(|b| b.kind == "image")
    {
        caches.push(image_build());
    }
    item_ids(spec.project.as_str(), spec.trust, spec.role, "", &caches)
}

/// Removes the private caches of JOB's attempt (those of SUITE_CACHES that are `private`; every one for a networked job)
/// with their items in REG: a private cache's `keep` is `0s`, so it is gone with its job, never kept for another.
pub fn remove_private(
    b: &saman::Blocking,
    reg: &mut Register,
    job: &CacheJob,
    suite_caches: &[SuiteCache],
) -> villa::Result<()> {
    let private: Vec<SuiteCache> = suite_caches
        .iter()
        .filter(|c| c.sharing == Sharing::Private)
        .cloned()
        .collect();
    let failed = |m: &Mount, e: std::io::Error| {
        villa::Error::io(format!("the private cache {}: {e}", m.host.display()))
    };
    for m in mounts_for(job, &[], &private) {
        let rel = m
            .host
            .strip_prefix(reg.root())
            .map_err(|_| villa::Error::refused("a cache outside the runner folder"))?
            .to_path_buf();
        let id = format!("cache:{}", rel.display());
        if reg.state(&id).is_none() {
            // never registered (the job ended before its caches were): only its folder, if any
            match super::guard::remove_beneath(b, reg.root(), &rel) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(&m, e)),
                _ => continue,
            }
        }
        // the item goes as every removal does: the intent recorded, the folder renamed into trash, the trash emptied
        let evict = forseti::disk::plan::Evict {
            id: id.clone(),
            step: 0,
            why: forseti::disk::plan::Why::Ordered("a private cache ends with its job".into()),
            score: None,
            rule: "disk.kinds.cache.keep".into(),
        };
        super::guard::trash(b, reg, &id, &evict)
            .and_then(|_| super::guard::empty(b, reg, &id))
            .map_err(|e| failed(&m, e))?;
    }
    Ok(())
}

/// Whether a fetch build of ROLE starts from a cache seed (what an earlier fetch of the project left): only where the
/// pins are checked after it. A gate's fetch with no `pins` (HAS_PINS false), with `pinned = "none"` (PINNED_NONE) or of
/// the `files` preset (FILES) has no seed, so nothing an author's fetch left reaches a gate's.
pub fn fetch_seeded(role: Role, has_pins: bool, pinned_none: bool, files: bool) -> bool {
    match role {
        Role::Author => true,
        Role::Gate => has_pins && !pinned_none && !files,
    }
}

/// Each cache of MOUNTS (`mounts_for`'s for JOB and SUITE_CACHES, in that order after the target dir) in REG's
/// register, used at NOW, with its declared budget: `cache:<path under the runner folder>`.
pub fn register(
    b: &saman::Blocking,
    reg: &mut Register,
    job: &CacheJob,
    suite_caches: &[SuiteCache],
    mounts: &[Mount],
    now: u64,
) -> villa::Result<()> {
    let caches = mounts.iter().filter(|m| m.kind == MountKind::Cache);
    for (m, c) in caches.zip(suite_caches) {
        let rel = m
            .host
            .strip_prefix(reg.root())
            .map_err(|_| villa::Error::refused("a cache outside the runner folder"))?
            .to_path_buf();
        reg.add(
            b,
            DiskItem {
                id: format!("cache:{}", rel.display()),
                kind: ItemKind::Cache,
                owner: job.project.to_string(),
                machine: String::new(),
                bytes: 0,
                last_used: now,
                created: now,
                name: Some(c.name.clone()),
                budget_bytes: c.budget_bytes,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: job.trust,
            },
            &rel,
        )?;
    }
    Ok(())
}

/// The disk register's ids of the caches a job mounts (`cache:<path under the runner folder>`): what the runner's pass
/// and the hub's pins keep while the job runs. ID is the attempt's (`<job>.<attempt>`: a private cache is its own).
pub fn item_ids(
    project: &str,
    trust: JobTrust,
    role: Role,
    id: &str,
    suite_caches: &[SuiteCache],
) -> Vec<String> {
    let none = Path::new("");
    suite_caches
        .iter()
        .map(|c| {
            let rel = match c.sharing {
                Sharing::Shared | Sharing::Locked => dir(none, project, trust, role, &c.name),
                Sharing::Private => trust_dir(none, project, trust)
                    .join(role.name())
                    .join(format!("{}@{}", component(&c.name), component(id))),
            };
            format!("cache:{}", rel.display())
        })
        .collect()
}

/// The role that a cache's register id names (`cache:cache/<project>/<trust>/<role>/<name>`): none for an id that is no
/// cache's.
pub fn role_of_id(id: &str) -> Option<Role> {
    let word = id.strip_prefix("cache:cache/")?.split('/').nth(2)?;
    [Role::Author, Role::Gate]
        .into_iter()
        .find(|r| r.name() == word)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRUSTS: [JobTrust; 3] = [JobTrust::Public, JobTrust::Private, JobTrust::PrivateKeys];

    /// A declared output of the tests' own (a fake preset's): reached through an env var, `/outputs/NAME` inside.
    fn output(name: &str) -> OutputDecl {
        OutputDecl {
            name: name.into(),
            path: name.into(),
            point: forseti::Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: forseti::Reuse::Always,
            trim: forseti::TrimDecl::default(),
        }
    }

    /// The mounts of JOB with the one declared output `target` (most rows are about the caches).
    fn mounts_for(job: &CacheJob, suite_caches: &[SuiteCache]) -> Vec<Mount> {
        super::mounts_for(job, &[output("target")], suite_caches)
    }

    fn job<'a>(root: &'a Path, trust: JobTrust, id: &'a str, target: &'a Path) -> CacheJob<'a> {
        role_job(root, trust, Role::Gate, id, target)
    }

    fn role_job<'a>(
        root: &'a Path,
        trust: JobTrust,
        role: Role,
        id: &'a str,
        target: &'a Path,
    ) -> CacheJob<'a> {
        CacheJob {
            root,
            project: "drgnx",
            trust,
            role,
            id,
            outputs_dir: target,
        }
    }

    fn caches() -> Vec<SuiteCache> {
        vec![
            SuiteCache {
                name: "cargo-home".into(),
                inside: "/cargo".into(),
                sharing: Sharing::Shared,
                budget_bytes: Some(10 << 30),
                size_env: None,
            },
            SuiteCache {
                name: "dnf".into(),
                inside: "/var/cache/dnf".into(),
                sharing: Sharing::Private,
                budget_bytes: None,
                size_env: None,
            },
        ]
    }

    // [D] (the allocator design, 5.3.5) Two jobs can wait for each other's file lock only in a cache folder that both write:
    // a package manager's shared folder. A compiler's cache, a private one and one that a single job holds are none.
    #[test]
    fn only_a_shared_package_folder_is_written_in_common() {
        let with = |sharing, kind: Option<&str>| {
            let mut spec = crate::serve::tests_spec();
            spec.derived.caches = vec![forseti::CacheSpec {
                name: "home".into(),
                inside: "/home".into(),
                kind: kind.map(String::from),
                sharing,
                budget_gib: None,
                env: vec![],
                readonly_env: vec![],
                size_env: None,
                stats: None,
            }];
            written_in_common(&spec).len()
        };
        assert_eq!(with(Sharing::Shared, Some("packages")), 1);
        assert_eq!(with(Sharing::Shared, Some("compiler")), 0);
        assert_eq!(with(Sharing::Private, Some("packages")), 0);
        assert_eq!(with(Sharing::Locked, Some("packages")), 0);
    }

    // [D] (container-git-reset-org-folder) On a runner folder in no git work tree, no cache and no output folder of any
    // trust or role has a repository above it, so a git run in one never climbs out of it; the same folders under a
    // work tree all say so
    #[test]
    fn no_cache_dir_has_a_repository_above_it() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("runner");
            let target = root.join("jobs/a.1/outputs");
            let all = |root: &Path| -> Vec<PathBuf> {
                let mut dirs = vec![];
                for t in TRUSTS {
                    for role in [Role::Gate, Role::Author] {
                        let job = role_job(root, t, role, "a.1", &target);
                        dirs.extend(mounts_for(&job, &caches()).into_iter().map(|m| m.host));
                    }
                }
                dirs
            };
            let dirs = all(&root);
            assert!(dirs.len() >= 12, "{}", dirs.len());
            for dir in &dirs {
                eitri::fs::create_dir_all(b, dir).unwrap();
                assert_eq!(super::super::git::git_above(b, dir), None, "{dir:?}");
            }
            eitri::fs::create_dir_all(b, root.join(".git")).unwrap();
            for dir in &dirs {
                assert_eq!(
                    super::super::git::git_above(b, dir),
                    Some(root.clone()),
                    "{dir:?}"
                );
            }
        })
        .unwrap();
    }

    // [D] tmpfs root: a networked job's caches are private (one folder of the attempt's own, empty at its start), and
    // its folders are gone when the attempt ends; a shared cache of another job stays
    #[test]
    fn a_networked_stages_cache_is_empty_at_start_and_gone_at_end() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("runner");
            let target = root.join("jobs/a.1/outputs");
            let mut shared = caches();
            shared.remove(1);
            assert_eq!(shared[0].sharing, Sharing::Shared);
            let nets = for_network(shared.clone());
            assert!(
                nets.iter().all(|c| c.sharing == Sharing::Private),
                "{nets:?}"
            );
            let job = job(&root, JobTrust::Private, "a.1", &target);
            let mounts = mounts_for(&job, &nets);
            let host = &mounts.last().unwrap().host;
            assert!(host.ends_with("cargo-home@a.1"), "{host:?}");
            eitri::fs::create_dir_all(b, host).unwrap();
            assert!(eitri::fs::read_dir(b, host).unwrap().next().is_none());
            eitri::fs::write(b, host.join("pkg"), "x").unwrap();
            // another job's shared cache, in the same project
            let other = dir(&root, "drgnx", JobTrust::Private, Role::Gate, "cargo-home");
            eitri::fs::create_dir_all(b, &other).unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            remove_private(b, &mut reg, &job, &nets).unwrap();
            assert!(
                !eitri::fs::present(b, host),
                "the private cache outlived its attempt"
            );
            assert!(eitri::fs::present(b, &other));
        })
        .unwrap();
    }

    // [D] pure: a gate's fetch has a cache seed only where its pins are checked after it
    #[test]
    fn a_gate_fetch_without_pins_gets_no_seed() {
        assert!(!fetch_seeded(Role::Gate, false, false, false), "no pins");
        assert!(
            !fetch_seeded(Role::Gate, true, true, false),
            "pinned = none"
        );
        assert!(!fetch_seeded(Role::Gate, true, false, true), "files");
        assert!(fetch_seeded(Role::Gate, true, false, false));
        assert!(
            fetch_seeded(Role::Author, false, true, true),
            "an author's own run"
        );
    }

    // [D] pure
    #[test]
    fn trust_levels_never_share_a_dir() {
        let root = Path::new("/r");
        let dirs: Vec<PathBuf> = TRUSTS
            .iter()
            .map(|&t| dir(root, "p", t, Role::Gate, "ccache"))
            .collect();
        assert_eq!(dirs[0], root.join("cache/p/public/gate/ccache"));
        assert_eq!(dirs[2], root.join("cache/p/private+keys/gate/ccache"));
        for (i, a) in dirs.iter().enumerate() {
            for b in &dirs[i + 1..] {
                assert!(!a.starts_with(b) && !b.starts_with(a), "{a:?} and {b:?}");
            }
        }
        // odd words stay one component each, inside their parent, and never collide
        let words = ["a/b", "a_b", "a%2Fb", "..", ".", "", ".x", "-x"];
        let mut seen = Vec::new();
        for w in words {
            let d = dir(root, w, JobTrust::Public, Role::Author, w);
            assert_eq!(
                d.components().count(),
                root.components().count() + 5,
                "{w:?}: {d:?}"
            );
            assert!(d.starts_with(root.join("cache")));
            for c in d.strip_prefix(root).unwrap().components() {
                assert!(matches!(c, std::path::Component::Normal(_)), "{w:?}: {d:?}");
            }
            assert!(!seen.contains(&d), "{w:?} shares {d:?}");
            seen.push(d);
        }
    }

    // [D] pure
    #[test]
    fn a_keyed_job_never_mounts_an_unkeyed_cache_or_target() {
        let root = Path::new("/r");
        let target = root.join("slots-target/abc");
        let keyed = mounts_for(&job(root, JobTrust::PrivateKeys, "k.1", &target), &caches());
        assert_eq!(keyed[0].kind, MountKind::Output);
        assert_eq!(keyed[0].inside, "/outputs/target");
        assert_ne!(keyed[0].host, target, "a keyed job gets a fresh target dir");
        assert!(keyed[0].host.starts_with(root.join("jobs/k.1")));
        for m in &keyed[1..] {
            assert_eq!(m.kind, MountKind::Cache);
            assert!(
                m.host.starts_with(root.join("cache/drgnx/private+keys")),
                "{m:?}"
            );
        }
        for t in [JobTrust::Public, JobTrust::Private] {
            let other = mounts_for(&job(root, t, "u.1", &target), &caches());
            assert_eq!(
                other[0].host,
                target.join("target"),
                "unkeyed jobs build into the attempt's output folder"
            );
            for m in &other {
                assert!(
                    keyed
                        .iter()
                        .all(|k| !k.host.starts_with(&m.host) && !m.host.starts_with(&k.host)),
                    "{m:?} is shared with the keyed job"
                );
            }
        }
    }

    // [D] pure
    #[test]
    fn each_declared_output_gets_one_mount_and_none_declared_gets_none() {
        let root = Path::new("/r");
        let target = root.join("jobs/a.1/outputs");
        let outs = [output("one"), output("two")];
        let ms = super::mounts_for(
            &job(root, JobTrust::Public, "a.1", &target),
            &outs,
            &caches(),
        );
        let o: Vec<_> = ms
            .iter()
            .filter(|m| m.kind == MountKind::Output)
            .map(|m| (m.host.clone(), m.inside.clone()))
            .collect();
        assert_eq!(
            o,
            [
                (target.join("one"), "/outputs/one".to_string()),
                (target.join("two"), "/outputs/two".to_string())
            ]
        );
        // a keyed job's outputs are fresh per job, one folder each
        let k = super::mounts_for(
            &job(root, JobTrust::PrivateKeys, "k.1", &target),
            &outs,
            &[],
        );
        assert_eq!(k[0].host, root.join("jobs/k.1/outputs/one"));
        assert_eq!(k[1].host, root.join("jobs/k.1/outputs/two"));
        // a stage with no outputs mounts none (no build folder at all)
        let none = super::mounts_for(&job(root, JobTrust::Public, "a.1", &target), &[], &caches());
        assert!(none.iter().all(|m| m.kind == MountKind::Cache), "{none:?}");
        assert_eq!(none.len(), 2);
    }

    // [D] pure
    #[test]
    fn two_running_jobs_never_share_a_dnf_cache() {
        let root = Path::new("/r");
        let target = root.join("slots-target/abc");
        let a = mounts_for(&job(root, JobTrust::Private, "a.1", &target), &caches());
        let b = mounts_for(&job(root, JobTrust::Private, "b.1", &target), &caches());
        let at = |ms: &[Mount], inside: &str| {
            ms.iter().find(|m| m.inside == inside).unwrap().host.clone()
        };
        assert_eq!(
            at(&a, "/cargo"),
            at(&b, "/cargo"),
            "a shared cache is shared"
        );
        assert_ne!(at(&a, "/var/cache/dnf"), at(&b, "/var/cache/dnf"));
        assert!(!at(&a, "/var/cache/dnf").starts_with(at(&b, "/var/cache/dnf")));
        assert!(at(&a, "/var/cache/dnf").starts_with(root.join("cache/drgnx/private")));
        assert_eq!(a.len(), 3);
    }

    // [D] tmpfs root (Review 22, blocker 2): the ids a running job's caches are kept under are the ids the guard
    // registers them under, for a shared cache and for a private one
    #[test]
    fn a_running_jobs_caches_have_the_ids_the_guard_registers() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let target = root.join("slots-target/abc");
            let j = job(root, JobTrust::Public, "a.1", &target);
            let ms = mounts_for(&j, &caches());
            let mut reg = Register::open(b, root).unwrap();
            register(b, &mut reg, &j, &caches(), &ms, 7).unwrap();
            let mut registered: Vec<String> = reg.items().into_iter().map(|i| i.id).collect();
            registered.sort();
            let mut kept = item_ids("drgnx", JobTrust::Public, Role::Gate, "a.1", &caches());
            kept.sort();
            assert_eq!(kept, registered);
            assert_eq!(kept.len(), 2, "{kept:?}");
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn each_cache_registers_with_its_budget() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let target = root.join("slots-target/abc");
            let j = job(root, JobTrust::Public, "a.1", &target);
            let ms = mounts_for(&j, &caches());
            let mut reg = Register::open(b, root).unwrap();
            register(b, &mut reg, &j, &caches(), &ms, 7).unwrap();
            let items = reg.items();
            assert_eq!(items.len(), 2, "{items:?}");
            let (cargo, rel) = reg.get("cache:cache/drgnx/public/gate/cargo-home").unwrap();
            assert_eq!(rel, Path::new("cache/drgnx/public/gate/cargo-home"));
            assert_eq!(
                (cargo.kind, cargo.budget_bytes, cargo.trust, cargo.last_used),
                (ItemKind::Cache, Some(10 << 30), JobTrust::Public, 7)
            );
            let dnf = items
                .iter()
                .find(|i| i.name.as_deref() == Some("dnf"))
                .unwrap();
            assert_eq!(dnf.budget_bytes, None);
            // a mount outside the runner folder is refused
            let other = Path::new("/elsewhere");
            let far = mounts_for(&job(other, JobTrust::Public, "a.1", &target), &caches());
            assert!(register(b, &mut reg, &j, &caches(), &far, 8).is_err());
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn a_gate_never_mounts_the_author_partition() {
        let root = Path::new("/r");
        let target = root.join("slots-target/abc");
        let gate = mounts_for(
            &role_job(root, JobTrust::Public, Role::Gate, "g.1", &target),
            &caches(),
        );
        let author = mounts_for(
            &role_job(root, JobTrust::Public, Role::Author, "a.1", &target),
            &caches(),
        );
        let cargo = |ms: &[Mount]| ms.iter().find(|m| m.inside == "/cargo").unwrap().clone();
        let (g, a) = (cargo(&gate), cargo(&author));
        // a gate's cache is its own partition and nothing of the author's is in its mounts
        assert_eq!(g.host, root.join("cache/drgnx/public/gate/cargo-home"));
        assert_eq!(g.gate_ro, None);
        for m in &gate {
            assert!(
                !m.host.starts_with(root.join("cache/drgnx/public/author")),
                "{m:?}"
            );
            assert!(
                m.gate_ro
                    .as_ref()
                    .is_none_or(|(h, _)| !h.starts_with(root.join("cache/drgnx/public/author")))
            );
        }
        // an author writes its own partition and may read the gate's
        assert_eq!(a.host, root.join("cache/drgnx/public/author/cargo-home"));
        assert_eq!(
            a.gate_ro,
            Some((g.host.clone(), "cargo-home".to_string())),
            "the author sees the gate's partition read-only"
        );
        assert!(!a.host.starts_with(&g.host) && !g.host.starts_with(&a.host));
        // a private cache has no gate partition to read: it is empty per job
        let dnf = author
            .iter()
            .find(|m| m.inside == "/var/cache/dnf")
            .unwrap();
        assert_eq!(dnf.gate_ro, None);
        assert!(dnf.host.starts_with(root.join("cache/drgnx/public/author")));
    }

    // [D] pure
    #[test]
    fn a_locked_cache_is_one_shared_folder() {
        let root = Path::new("/r");
        let target = root.join("slots-target/abc");
        let locked = vec![SuiteCache {
            name: "store".into(),
            inside: "/store".into(),
            sharing: Sharing::Locked,
            budget_bytes: None,
            size_env: None,
        }];
        let a = mounts_for(
            &role_job(root, JobTrust::Private, Role::Gate, "a.1", &target),
            &locked,
        );
        let b = mounts_for(
            &role_job(root, JobTrust::Private, Role::Gate, "b.1", &target),
            &locked,
        );
        assert_eq!(
            a[1].host, b[1].host,
            "the hub makes the second job wait; the folder is one"
        );
    }

    // [D] pure
    #[test]
    fn a_compiler_cache_registers_with_the_default_budget() {
        let spec = forseti::CacheSpec {
            name: "objects".into(),
            inside: "/objects".into(),
            kind: Some("compiler".into()),
            sharing: Sharing::Shared,
            budget_gib: None,
            env: vec![],
            readonly_env: vec![],
            size_env: None,
            stats: None,
        };
        let c = SuiteCache::from(&spec);
        assert_eq!(c.budget_bytes, Some(forseti::disk::COMPILER_CACHE_GB << 30));
    }

    // [D] pure (runner disk spec §5.3): a cache whose preset names its tool's size variable gets it, set to its
    // budget; one with no variable or no budget gets nothing
    #[test]
    fn a_cache_with_size_env_gets_its_share() {
        let spec = forseti::CacheSpec {
            name: "objects".into(),
            inside: "/objects".into(),
            kind: Some("compiler".into()),
            sharing: Sharing::Shared,
            budget_gib: Some(10),
            env: vec![],
            readonly_env: vec![],
            size_env: Some("SCCACHE_CACHE_SIZE".into()),
            stats: None,
        };
        let mut all = vec![SuiteCache::from(&spec)];
        all.extend(caches());
        assert_eq!(
            size_vars(&all),
            [("SCCACHE_CACHE_SIZE".to_string(), "10240M".to_string())]
        );
        // a networked job's private copy keeps its limit
        assert_eq!(size_vars(&for_network(all.clone())), size_vars(&all));
        let unbudgeted = SuiteCache {
            budget_bytes: None,
            ..all[0].clone()
        };
        assert!(size_vars(&[unbudgeted]).is_empty());
    }

    // [D] tmpfs root (spec §4, `keep = "0s"`): a private cache is registered and goes, folder and item, when its job
    // ends, whether the job had a network or not; a shared cache stays
    #[test]
    fn a_private_cache_goes_when_its_job_ends() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("runner");
            eitri::fs::create_dir_all(b, &root).unwrap();
            let target = root.join("jobs/a.1/outputs");
            let all = caches();
            let job = job(&root, JobTrust::Private, "a.1", &target);
            let mounts = mounts_for(&job, &all);
            for m in &mounts {
                eitri::fs::create_dir_all(b, &m.host).unwrap();
                eitri::fs::write(b, m.host.join("pkg"), "x").unwrap();
            }
            let mut reg = Register::open(b, &root).unwrap();
            register(b, &mut reg, &job, &all, &mounts, 100).unwrap();
            let ids = item_ids("drgnx", JobTrust::Private, Role::Gate, "a.1", &all);
            assert!(ids.iter().all(|i| reg.get(i).is_some()), "{ids:?}");
            remove_private(b, &mut reg, &job, &all).unwrap();
            let private = &mounts.last().unwrap().host;
            assert!(
                !eitri::fs::present(b, private),
                "the private cache outlived its job"
            );
            assert!(reg.get(&ids[1]).is_none(), "its item went with it");
            assert!(
                eitri::fs::present(b, mounts[1].host.join("pkg")),
                "the shared cache stays"
            );
            assert!(reg.get(&ids[0]).is_some());
        })
        .unwrap();
    }
}
