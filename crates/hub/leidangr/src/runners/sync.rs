//! The hub's half of sync (docs/guide/runners.md, "What is sent where"; design §6.2, §6.6): a job's inputs frozen at
//! submit, its trust from what the public origin has, and how its code reaches a runner.
//!
//! - [`freeze`]: the commit, its tree, the overlay manifest and the declared extras (`sleipnir::sync::capture`), with
//!   every overlay file's bytes copied into the hub's blob store, so later edits never change what the job runs.
//! - [`job_trust`]: `public` only for a public project whose commit the public origin's refs reach (a commit not
//!   pushed yet keeps the job `private`).
//! - [`plan`]: an origin fetch, a resumable bundle, a push, or never, by the job's trust, the runner's and the gap.
//! - [`overlay_for`]: what of the overlay a runner gets: never the lock's protected files; for a `shared` runner only
//!   with `runners.shared-overlay` on and every file passing the secret scan.
//! - [`make_bundle`] and [`send_bundle`]: the bundle of what a mirror lacks, in 1 MiB chunks from an offset.
//!
//! Git on the user's repository runs only through sleipnir's hardened git, and only reads it: no hook, fsmonitor,
//! system or global config runs, and nothing is written into the repository.

use forseti::{JobTrust, RunnerTrust};
use hofr::{Frame, JobRef, ManifestEntry, Sha256};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use sleipnir::sync::capture::{self, Entry, MODE_LINK};
use sleipnir::sync::git::Git;
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// How long one git call may run before its group is killed.
const GIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// GIT's output for ARGS, run for WHAT; its failure as words.
fn git_out<S: AsRef<OsStr>>(
    b: &saman::Blocking,
    git: &Git,
    what: &str,
    args: &[S],
) -> villa::Result<Vec<u8>> {
    let out = draugr::run(b, git.cmd(b, args), GIT_LIMIT)
        .map_err(|e| villa::Error::invalid(format!("git ({what}): {e}")))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(villa::Error::invalid(format!(
            "git ({what}) exited {}: {}",
            out.status.code().unwrap_or(-1),
            out.stderr_text().trim_end()
        )))
    }
}

/// Whether S is an object id (40 or 64 lower-case hex digits).
fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The hardened git on the user's worktree at TOP.
fn user_git(b: &saman::Blocking, top: &Path) -> villa::Result<Git> {
    Git::for_worktree(b, top)
        .map_err(|e| villa::Error::invalid(format!("{}: not a git worktree: {e}", top.display())))
}

/// The REFS this repository holds as commits.
fn present(b: &saman::Blocking, git: &Git, refs: &[String]) -> Vec<String> {
    refs.iter()
        .filter(|r| oid(r))
        .filter(|r| {
            draugr::run(
                b,
                git.cmd(b, ["cat-file", "-e", &format!("{r}^{{commit}}")]),
                GIT_LIMIT,
            )
            .is_ok_and(|o| o.status.success())
        })
        .cloned()
        .collect()
}

/// A project's visibility (`runners.project-visibility`): the user's word, never guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    #[default]
    Private,
}

impl Visibility {
    /// The setting's value: `public`, else private.
    pub fn parse(s: &str) -> Visibility {
        if s == "public" {
            Visibility::Public
        } else {
            Visibility::Private
        }
    }
}

/// A job's trust (design §6.6): `private+keys` when it names keys; `public` only when its project is public **and**
/// the public origin's refs reach its commit; `private` otherwise.
pub fn job_trust(visibility: Visibility, not_on_origin: u32, keys: &[String]) -> JobTrust {
    if !keys.is_empty() {
        JobTrust::PrivateKeys
    } else if visibility == Visibility::Public && not_on_origin == 0 {
        JobTrust::Public
    } else {
        JobTrust::Private
    }
}

/// What the hub knows of the repository's origin: its URL (`remote.origin.url`) and the commits its
/// remote-tracking refs (`refs/remotes/origin/*`) point at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    pub url: Option<String>,
    pub refs: Vec<String>,
}

/// The origin of the worktree at TOP, read through the hardened git.
pub fn origin_of(b: &saman::Blocking, top: &Path) -> villa::Result<Origin> {
    let git = user_git(b, top).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let url = draugr::run(
        b,
        git.cmd(b, ["config", "--get", "remote.origin.url"]),
        GIT_LIMIT,
    )
    .map_err(|e| villa::Error::invalid(format!("git (read the origin): {e}")))?;
    let url = match url.status.code() {
        Some(0) => Some(String::from_utf8_lossy(&url.stdout).trim().to_string()),
        // not set
        Some(1) => None,
        c => {
            return Err(villa::Error::invalid(format!(
                "git (read the origin) exited {c:?}"
            )));
        }
    };
    let listed = git_out(
        b,
        &git,
        "list the origin's refs",
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/remotes/origin/",
        ],
    )
    .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let mut refs: Vec<String> = Vec::new();
    for r in String::from_utf8_lossy(&listed).lines() {
        if oid(r) && !refs.iter().any(|x| x == r) {
            refs.push(r.to_string());
        }
    }
    Ok(Origin {
        url: url.filter(|u| !u.is_empty()),
        refs,
    })
}

/// How many commits of COMMIT's history none of REFS reaches: 0 when the origin has it.
pub fn not_on(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    refs: &[String],
) -> villa::Result<u32> {
    if !oid(commit) {
        return Err(villa::Error::invalid(format!(
            "{commit:?} is not an object id"
        )));
    }
    let git = user_git(b, top).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let mut args = vec!["rev-list".to_string(), "--count".into(), commit.into()];
    let refs = present(b, &git, refs);
    if !refs.is_empty() {
        args.push("--not".into());
        args.extend(refs);
    }
    let out = git_out(b, &git, "count the commits the origin lacks", &args)
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    String::from_utf8_lossy(&out).trim().parse().map_err(|e| {
        villa::Error::invalid(format!("git (count the commits the origin lacks): {e}"))
    })
}

/// A job's inputs, frozen at submit: what every runner gets, whatever the worktree holds by then.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frozen {
    /// The worktree they were captured from (the hub's git reads its objects for a bundle).
    pub worktree: PathBuf,
    /// The repository's mirror on runners: its id (letters, digits, `.`, `_`, `-`).
    pub repo: String,
    pub commit: String,
    pub tree: String,
    /// The overlay: every uncommitted change against the commit.
    pub manifest: Vec<ManifestEntry>,
    /// The declared gitignored inputs.
    pub extras: Vec<ManifestEntry>,
    /// sha256 over the tree id, the overlay and the extras.
    pub input_key: String,
    /// The hub's store the overlay's bytes were copied into (`<store>/blobs/<sha256>`); its bundles go in
    /// `<store>/bundles/`.
    pub blobs: PathBuf,
    pub origin_url: Option<String>,
    /// Commits of the job's history the public origin's refs don't reach.
    pub not_on_origin: u32,
    pub visibility: Visibility,
    /// `runners.shared-overlay`: a shared runner may get the overlay, once scanned.
    pub shared_overlay: bool,
    /// The bytes of the commit's tree (its blobs, as git lists them): the job's history class
    /// (`forseti::tree_bucket`).
    #[serde(default)]
    pub tree_bytes: u64,
    /// The tree's `Cargo.toml` builds its own crates optimized in a dev or test build ([`optimizes`]).
    #[serde(default)]
    pub optimized: bool,
    /// The pack overlay's files (the project's `jobs-overlay` folder, `jobs.toml` and recipe files), frozen as an input
    /// tree beside the overlay. They are never committed, never in the mirror, a bundle or a push, and only a `mine`
    /// runner gets them ([`pack_overlay_for`]); they enter every artifact key that reads them.
    #[serde(default)]
    pub pack_overlay: Vec<ManifestEntry>,
    /// The inputs of each fetch artifact of the check, by artifact key: only the files the fetch names
    /// ([`fetch_manifest`]). A fetch build gets these in place of the whole tree ([`Frozen::for_fetch`]).
    #[serde(default)]
    pub fetched: Vec<Fetched>,
}

/// One fetch artifact's inputs: the overlay that makes the commit's tree the fetch's tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fetched {
    /// The artifact's key.
    pub key: String,
    pub manifest: Vec<ManifestEntry>,
    /// The input key of the commit with this manifest and no extras.
    pub input_key: String,
}

/// The SHA-256 of no bytes: an empty file's blob.
pub const EMPTY_SHA256: [u8; 32] = [
    0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24,
    0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
];

/// The gate's base commit, for a fetch's `config`: the base's listing, and the entry (its bytes in the blob store) of
/// the base's file at a path.
#[derive(Clone, Copy)]
pub struct Base<'a> {
    pub listing: &'a [(String, String)],
    pub config: &'a dyn Fn(&str) -> villa::Result<ManifestEntry>,
}

/// The overlay that makes the tree of LISTING (the commit's files as `(path, blob id)`, with OVERLAY, the uncommitted
/// changes) the tree of a fetch that keeps KEEP: its `pins` as they are, its `tree` paths as empty files, its `config`
/// as they are (a gate's, BASE given: the base's files, and none for one the base lacks); every other file deleted.
pub fn fetch_manifest(
    listing: &[(String, String)],
    overlay: &[ManifestEntry],
    keep: &forseti::FetchKeep,
    base: Option<Base>,
) -> villa::Result<Vec<ManifestEntry>> {
    use forseti::artifact::inputs_match;
    let in_overlay = |p: &[u8]| overlay.iter().find(|e| entry_path(e) == p);
    // every path the tree has: the commit's, and the overlay's new files
    let mut paths: std::collections::BTreeSet<Vec<u8>> =
        listing.iter().map(|(p, _)| p.as_bytes().to_vec()).collect();
    for e in overlay {
        match e {
            ManifestEntry::File { path, .. } => {
                paths.insert(path.clone());
            }
            ManifestEntry::Deleted { .. } => {}
        }
    }
    let mut out = vec![];
    let gone = |p: &[u8]| ManifestEntry::Deleted { path: p.to_vec() };
    for p in &paths {
        let text = String::from_utf8_lossy(p);
        if inputs_match(&keep.pins, &text) {
            // a pin is the branch's own, as it is (an uncommitted edit of it too)
            if let Some(e) = in_overlay(p) {
                out.push(e.clone());
            }
        } else if inputs_match(&keep.tree, &text) {
            let deleted = matches!(in_overlay(p), Some(ManifestEntry::Deleted { .. }));
            if deleted {
                // the branch deleted it: the commit's file must not stay in the fetch's tree
                out.push(gone(p));
            } else {
                out.push(ManifestEntry::File {
                    path: p.clone(),
                    mode: capture::MODE_FILE,
                    sha256: Sha256(EMPTY_SHA256),
                    size: 0,
                });
            }
        } else if inputs_match(&keep.config, &text) {
            match &base {
                // a gate's config is the base's: the branch's own file goes (and its edit with it)
                Some(_) => out.push(gone(p)),
                None => {
                    if let Some(e) = in_overlay(p) {
                        out.push(e.clone());
                    }
                }
            }
        } else {
            out.push(gone(p));
        }
    }
    if let Some(b) = &base {
        for (p, _) in b.listing {
            if inputs_match(&keep.config, p) {
                let entry = (b.config)(p)?;
                // the base's file replaces the branch's (a deletion of the same path before it)
                out.retain(|e| entry_path(e) != p.as_bytes());
                out.push(entry);
            }
        }
    }
    out.sort_by(|a, b| entry_path(a).cmp(entry_path(b)));
    Ok(out)
}

impl Frozen {
    /// The inputs of the fetch artifact KEY: these, with the manifest [`fetch_manifest`] made for it and no extras;
    /// all of them when none was made (a build that is no fetch).
    pub fn for_fetch(&self, key: &str) -> Frozen {
        match self.fetched.iter().find(|f| f.key == key) {
            Some(f) => Frozen {
                manifest: f.manifest.clone(),
                extras: vec![],
                input_key: f.input_key.clone(),
                ..self.clone()
            },
            None => self.clone(),
        }
    }

    /// The input key of [`Frozen::for_fetch`] of KEY.
    pub fn fetch_input_key(&self, key: &str) -> &str {
        let f = self.fetched.iter().find(|f| f.key == key);
        f.map_or(&self.input_key, |f| &f.input_key)
    }

    /// The inputs of every fetch artifact among USES (and, under each, the artifacts it uses), as [`Frozen::keep_fetch`].
    pub fn keep_fetches(
        &mut self,
        b: &saman::Blocking,
        uses: &[forseti::ArtifactUse],
        listing: &[(String, String)],
        base: Option<Base>,
    ) -> villa::Result<()> {
        for u in uses {
            let Some(spec) = &u.build else { continue };
            if let Some(keep) = &spec.derived.fetch {
                self.keep_fetch(b, &u.key.0, listing, keep, base)?;
            }
            self.keep_fetches(b, &spec.artifacts, listing, base)?;
        }
        Ok(())
    }

    /// The inputs of the fetch artifact KEY for the pack's FETCH keep, made over the commit's LISTING (a gate: BASE
    /// given): kept in `fetched`, so [`Frozen::for_fetch`] finds them.
    pub fn keep_fetch(
        &mut self,
        b: &saman::Blocking,
        key: &str,
        listing: &[(String, String)],
        keep: &forseti::FetchKeep,
        base: Option<Base>,
    ) -> villa::Result<()> {
        if self.fetched.iter().any(|f| f.key == key) {
            return Ok(());
        }
        let manifest = fetch_manifest(listing, &self.manifest, keep, base)?;
        // a kept path's empty file is a blob the runner asks the hub's store for
        if manifest
            .iter()
            .any(|e| matches!(e, ManifestEntry::File { sha256, .. } if sha256.0 == EMPTY_SHA256))
        {
            let store = sleipnir::sync::blobs::Store::open(b, &self.blobs).map_err(|e| {
                villa::Error::invalid(format!(
                    "the hub's blob store {}: {e}",
                    self.blobs.display()
                ))
            })?;
            if !store.missing(b, &[EMPTY_SHA256]).is_empty() {
                store
                    .put(b, &EMPTY_SHA256, b"")
                    .map_err(|e| villa::Error::io(format!("the empty file's blob: {e}")))?;
            }
        }
        let inputs = capture::Inputs {
            commit: self.commit.clone(),
            tree: self.tree.clone(),
            manifest: manifest.iter().map(capture_entry).collect(),
            extras: vec![],
        };
        self.fetched.push(Fetched {
            key: key.to_string(),
            input_key: capture::input_key(&inputs),
            manifest,
        });
        Ok(())
    }
}

/// A protocol entry as capture holds it (what [`capture::input_key`] hashes).
fn capture_entry(e: &ManifestEntry) -> Entry {
    match e {
        ManifestEntry::File {
            path,
            mode,
            sha256,
            size,
        } => Entry::File {
            path: path.clone(),
            mode: *mode,
            sha256: sha256.0,
            size: *size,
        },
        ManifestEntry::Deleted { path } => Entry::Deleted { path: path.clone() },
    }
}

/// Whether the manifest TOML builds the workspace's own crates optimized in a dev or test build: `opt-level` above 0 in
/// `[profile.dev]` or `[profile.test]` itself. The table of one package says nothing of the rest.
fn optimizes(toml: &str) -> bool {
    let mut of_profile = false;
    toml.lines().map(str::trim).any(|line| {
        if let Some(table) = line.strip_prefix('[') {
            let name = table.split(']').next();
            of_profile = matches!(name, Some("profile.dev" | "profile.test"));
            return false;
        }
        let level = line
            .split_once('=')
            .filter(|(key, _)| key.trim() == "opt-level")
            .and_then(|(_, value)| value.split('#').next())
            .map(|value| value.trim().trim_matches('"'));
        of_profile && level.is_some_and(|level| level != "0")
    })
}

/// The bytes of the blobs of TREE in the repository of GIT (`git ls-tree -r -l`).
fn tree_bytes(b2: &saman::Blocking, git: &Git, tree: &str) -> villa::Result<u64> {
    let out = git_out(
        b2,
        git,
        "size the tree",
        &["ls-tree", "-r", "-l", "--full-tree", tree],
    )?;
    Ok(out
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            // `<mode> <type> <object> <size>\t<path>`; a submodule's size is `-`
            let meta = line.split(|b| *b == b'\t').next()?;
            let size = meta
                .split(|b| *b == b' ')
                .filter(|f| !f.is_empty())
                .nth(3)?;
            std::str::from_utf8(size).ok()?.parse::<u64>().ok()
        })
        .sum())
}

impl Frozen {
    /// The job's trust: [`job_trust`] over what was frozen and the keys it names.
    pub fn trust(&self, keys: &[String]) -> JobTrust {
        job_trust(self.visibility, self.not_on_origin, keys)
    }

    /// The commits the origin lacks, as placement's words count them: only a public project's (a private project's
    /// job is private wherever its commits are).
    pub fn commits_not_on_origin(&self) -> u32 {
        match self.visibility {
            Visibility::Public => self.not_on_origin,
            Visibility::Private => 0,
        }
    }
}

/// Freezes the inputs of the worktree at TOP with the declared EXTRAS: captured, and the overlay's bytes copied into
/// the blob store BLOBS. A file that changes while it is copied refuses the freeze, naming it.
pub fn freeze(
    b: &saman::Blocking,
    top: &Path,
    extras: &[PathBuf],
    visibility: Visibility,
    shared_overlay: bool,
    blobs: &Path,
) -> villa::Result<Frozen> {
    let mut inputs = capture::capture(b, top, extras)
        .map_err(|e| villa::Error::invalid(format!("the job's inputs: {e}")))?;
    // the lock's protected paths (a check's own `--out` in `.claude/tmp`) reach no job: no input, no key
    inputs.manifest.retain(|e| !protected(e.path()));
    inputs.extras.retain(|e| !protected(e.path()));
    let origin = origin_of(b, top)?;
    let not_on_origin = not_on(b, top, &inputs.commit, &origin.refs)?;
    let store = sleipnir::sync::blobs::Store::open(b, blobs).map_err(|e| {
        villa::Error::invalid(format!("the hub's blob store {}: {e}", blobs.display()))
    })?;
    for e in inputs.manifest.iter().chain(&inputs.extras) {
        let Entry::File {
            path, mode, sha256, ..
        } = e
        else {
            continue;
        };
        if store.missing(b, &[*sha256]).is_empty() {
            continue;
        }
        let full = top.join(OsStr::from_bytes(path));
        let bytes = if *mode == MODE_LINK {
            eitri::fs::read_link(b, &full).map(|t| t.into_os_string().into_vec())
        } else {
            eitri::fs::read(b, &full)
        };
        let named = || String::from_utf8_lossy(path).escape_debug().to_string();
        let bytes = bytes.map_err(|e| villa::Error::io(format!("{}: {e}", named())))?;
        store
            .put(b, sha256, &bytes)
            .map_err(|_| {
                format!(
                    "{}: it changed while it was read; start the job again",
                    named()
                )
            })
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
    }
    let tree_bytes = tree_bytes(
        b,
        &user_git(b, top).map_err(|e| villa::Error::invalid(e.to_string()))?,
        &inputs.tree,
    )
    .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let optimized = eitri::fs::read(b, top.join("Cargo.toml"))
        .is_ok_and(|toml| optimizes(&String::from_utf8_lossy(&toml)));
    Ok(Frozen {
        tree_bytes,
        optimized,
        worktree: top.to_path_buf(),
        repo: repo_id(b, top, origin.url.as_deref())
            .map_err(|e| villa::Error::invalid(e.to_string()))?,
        input_key: capture::input_key(&inputs),
        commit: inputs.commit,
        tree: inputs.tree,
        manifest: inputs.manifest.into_iter().map(entry).collect(),
        extras: inputs.extras.into_iter().map(entry).collect(),
        blobs: blobs.to_path_buf(),
        origin_url: origin.url,
        not_on_origin,
        visibility,
        shared_overlay,
        pack_overlay: vec![],
        fetched: vec![],
    })
}

/// The most files a pack overlay holds, and the most bytes of one.
const OVERLAY_FILES: usize = 256;
const OVERLAY_FILE_BYTES: u64 = 4 << 20;

/// The files under DIR (the project's `jobs-overlay` folder) frozen into the blob store BLOBS: regular files only (a
/// link, a socket or a device is refused), sorted by their path under DIR.
pub fn freeze_pack_overlay(
    b2: &saman::Blocking,
    dir: &Path,
    blobs: &Path,
) -> villa::Result<Vec<ManifestEntry>> {
    let store = sleipnir::sync::blobs::Store::open(b2, blobs).map_err(|e| {
        villa::Error::invalid(format!("the hub's blob store {}: {e}", blobs.display()))
    })?;
    let mut out = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let read = eitri::fs::read_dir(b2, &d)
            .map_err(|e| villa::Error::io(format!("the overlay folder {}: {e}", d.display())))?;
        for e in read {
            let e = e.map_err(|e| villa::Error::io(format!("{}: {e}", d.display())))?;
            let path = e.path();
            let meta = eitri::fs::symlink_metadata(b2, &path)
                .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
            if meta.is_dir() {
                todo.push(path);
                continue;
            }
            if !meta.is_file() {
                return Err(villa::Error::invalid(format!(
                    "{}: the pack overlay holds regular files only",
                    path.display()
                )));
            }
            if meta.len() > OVERLAY_FILE_BYTES || out.len() >= OVERLAY_FILES {
                return Err(villa::Error::invalid(format!(
                    "{}: the pack overlay holds at most {OVERLAY_FILES} files of {} MiB",
                    path.display(),
                    OVERLAY_FILE_BYTES >> 20
                )));
            }
            let bytes = eitri::fs::read(b2, &path)
                .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
            let sha: [u8; 32] = sha2::Sha256::digest(&bytes).into();
            store
                .put(b2, &sha, &bytes)
                .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
            let rel = path.strip_prefix(dir).unwrap_or(&path);
            out.push(ManifestEntry::File {
                path: rel.as_os_str().as_bytes().to_vec(),
                mode: 0o644,
                sha256: Sha256(sha),
                size: bytes.len() as u64,
            });
        }
    }
    out.sort_by(|a, b| entry_path(a).cmp(entry_path(b)));
    Ok(out)
}

fn entry_path(e: &ManifestEntry) -> &[u8] {
    match e {
        ManifestEntry::File { path, .. } | ManifestEntry::Deleted { path } => path,
    }
}

/// What of JOB's pack overlay a runner of trust RUNNER gets: all of it on a `mine` runner, and never anything on a
/// `my-cloud` or `shared` one: the job waits as `its overlay stays on your own runners`.
pub fn pack_overlay_for(job: &Frozen, runner: RunnerTrust) -> villa::Result<Vec<ManifestEntry>> {
    if job.pack_overlay.is_empty() || runner == RunnerTrust::Mine {
        return Ok(job.pack_overlay.clone());
    }
    Err(villa::Error::refused(
        "its overlay stays on your own runners",
    ))
}

/// The files of TREE with their git modes, from `git ls-tree -r` (a submodule is no file).
pub fn tree_files(
    b2: &saman::Blocking,
    top: &Path,
    tree: &str,
) -> villa::Result<Vec<forseti::passkey::TreeFile>> {
    if !oid(tree) {
        return Err(villa::Error::invalid(format!(
            "{tree:?} is not an object id"
        )));
    }
    let out = git_out(
        b2,
        &user_git(b2, top)?,
        "list the tree",
        &["ls-tree", "-r", "-z", "--full-tree", tree],
    )?;
    Ok(out
        .split(|b| *b == 0)
        .filter_map(|rec| {
            // `<mode> <type> <object>\t<path>`; a submodule is a `commit`, not a blob
            let rec = String::from_utf8_lossy(rec);
            let (meta, path) = rec.split_once('\t')?;
            let mut w = meta.split(' ');
            let (mode, kind, id) = (w.next()?, w.next()?, w.next()?);
            (kind == "blob").then(|| forseti::passkey::TreeFile {
                path: path.to_string(),
                mode: u32::from_str_radix(mode, 8).ok(),
                blob: id.to_string(),
            })
        })
        .collect())
}

/// The text of PATH at COMMIT (`git show COMMIT:PATH`), or none when the commit has no such file.
pub fn show_file(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    path: &str,
) -> villa::Result<Option<String>> {
    if !oid(commit) {
        return Err(villa::Error::invalid(format!(
            "{commit:?} is not an object id"
        )));
    }
    let git = user_git(b, top)?;
    let spec = format!("{commit}:{path}");
    let exists = draugr::run(b, git.cmd(b, ["cat-file", "-e", &spec]), GIT_LIMIT)
        .map_err(|e| villa::Error::invalid(format!("git (look for {path}): {e}")))?;
    if !exists.status.success() {
        return Ok(None);
    }
    let bytes = git_out(b, &git, "read the file", &["show", &spec])?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| villa::Error::invalid(format!("{path} is not text")))
}

/// The file PATH of COMMIT (the gate's base) as a manifest entry, its bytes copied into the blob store BLOBS: what a
/// gate's fetch gets for a `config` path.
pub fn base_file_entry(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    blobs: &Path,
    path: &str,
) -> villa::Result<ManifestEntry> {
    let text = show_file(b, top, commit, path)?
        .ok_or_else(|| villa::Error::not_found(format!("{path} is not at the base commit")))?;
    let bytes = text.into_bytes();
    let sha: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let store = sleipnir::sync::blobs::Store::open(b, blobs).map_err(|e| {
        villa::Error::invalid(format!("the hub's blob store {}: {e}", blobs.display()))
    })?;
    store
        .put(b, &sha, &bytes)
        .map_err(|e| villa::Error::io(format!("{path}: {e}")))?;
    Ok(ManifestEntry::File {
        path: path.as_bytes().to_vec(),
        mode: capture::MODE_FILE,
        sha256: Sha256(sha),
        size: bytes.len() as u64,
    })
}

/// A capture entry as the protocol carries it.
fn entry(e: Entry) -> ManifestEntry {
    match e {
        Entry::File {
            path,
            mode,
            sha256,
            size,
        } => ManifestEntry::File {
            path,
            mode,
            sha256: Sha256(sha256),
            size,
        },
        Entry::Deleted { path } => ManifestEntry::Deleted { path },
    }
}

/// The repository's mirror id on runners: its name (the origin URL's last part, else its folder's) and 8 hex digits
/// of the origin URL (else the repository's own folder), so two repositories of one name never share a mirror's refs.
fn repo_id(b: &saman::Blocking, top: &Path, url: Option<&str>) -> villa::Result<String> {
    let common = git_out(
        b,
        &user_git(b, top)?,
        "find the repository",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(OsStr::from_bytes(common.trim_ascii_end()));
    let folder = common
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    let name = url
        .and_then(|u| u.trim_end_matches('/').rsplit(['/', ':']).next())
        .map(|n| n.trim_end_matches(".git").to_string())
        .or(folder)
        .unwrap_or_default();
    let mut name: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
        .take(40)
        .collect();
    name = name.trim_start_matches(['.', '-']).to_string();
    if name.is_empty() {
        name = "repo".into();
    }
    let what = url.map_or_else(
        || common.as_os_str().as_bytes().to_vec(),
        |u| u.as_bytes().to_vec(),
    );
    let h = sha2::Sha256::digest(&what);
    Ok(format!("{name}-{}", hex(&h[..4])))
}

/// Whether PATH (repository-relative) is one of the lock's protected paths or under one.
fn protected(path: &[u8]) -> bool {
    crate::agents::lock::PROTECTED_RO.iter().any(|p| {
        let p = p.as_bytes();
        path == p || (path.starts_with(p) && path.get(p.len()) == Some(&b'/'))
    })
}

/// How a runner gets a job's commit (design §6.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncPlan {
    /// The runner fetches from the origin itself; CRED names the project's deploy key or token
    /// (`runners.origin-key`), none for a public origin.
    Origin { url: String, cred: Option<String> },
    /// One resumable bundle of the BYTES of objects the mirror lacks (more than 8 MiB).
    Bundle { bytes: u64 },
    /// `git push` into the mirror: a small gap.
    Push,
    /// Never to this runner, and why.
    Never(String),
}

/// Above this many bytes of missing objects a bundle goes; below, a push (design §6.2).
pub const BUNDLE_OVER: u64 = 8 << 20;

/// How JOB's commit reaches a runner of trust RUNNER, whose mirror lacks MISSING bytes of its objects, with the
/// project's origin key ORIGIN_KEY (none: no deploy key named). The four cases of §6.2: the public origin (any
/// runner; the only way for `shared`), a private origin with a deploy key (`mine`, `my-cloud`), a bundle over 8 MiB, a
/// push below; `shared` never gets a commit the public origin lacks.
pub fn plan(job: &Frozen, runner: RunnerTrust, missing: u64, origin_key: Option<&str>) -> SyncPlan {
    let public = job.visibility == Visibility::Public && job.not_on_origin == 0;
    if runner == RunnerTrust::Shared {
        return match (&job.origin_url, public) {
            (Some(url), true) => SyncPlan::Origin {
                url: url.clone(),
                cred: None,
            },
            (None, true) => SyncPlan::Never(
                "runs here: the project has no origin a shared runner can fetch from".into(),
            ),
            (_, false) if job.commits_not_on_origin() > 0 => {
                let n = job.not_on_origin;
                let commits = if n == 1 { "commit" } else { "commits" };
                SyncPlan::Never(format!("runs here: {n} {commits} not on origin"))
            }
            (_, false) => SyncPlan::Never(format!(
                "runs here: project {} is private; the runner is shared",
                job.repo
            )),
        };
    }
    if let Some(url) = &job.origin_url {
        if public {
            return SyncPlan::Origin {
                url: url.clone(),
                cred: None,
            };
        }
        if let Some(key) = origin_key
            && job.not_on_origin == 0
        {
            return SyncPlan::Origin {
                url: url.clone(),
                cred: Some(key.into()),
            };
        }
    }
    if missing > BUNDLE_OVER {
        SyncPlan::Bundle { bytes: missing }
    } else {
        SyncPlan::Push
    }
}

/// The bytes of COMMIT's objects that none of MIRROR_REFS reaches (`git rev-list --objects --disk-usage`); a ref the
/// hub's repository doesn't hold is left out.
pub fn missing_bytes(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    mirror_refs: &[String],
) -> villa::Result<u64> {
    if !oid(commit) {
        return Err(villa::Error::invalid(format!(
            "{commit:?} is not an object id"
        )));
    }
    let git = user_git(b, top).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let mut args = vec![
        "rev-list".to_string(),
        "--objects".into(),
        "--disk-usage".into(),
        commit.into(),
    ];
    let refs = present(b, &git, mirror_refs);
    if !refs.is_empty() {
        args.push("--not".into());
        args.extend(refs);
    }
    let out = git_out(b, &git, "measure what the mirror lacks", &args)
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    String::from_utf8_lossy(&out)
        .trim()
        .parse()
        .map_err(|e| villa::Error::invalid(format!("git (measure what the mirror lacks): {e}")))
}

/// What of JOB's overlay and extras a runner of trust RUNNER gets: never a file of the lock's protected paths
/// (`.envrc`, `mise.toml`, `.claude`, `.codex`, `.gemini`, `.git/hooks`). A `shared` runner gets an overlay only with
/// `runners.shared-overlay` on and every file passing `looks_like_secret`; otherwise why the job runs elsewhere.
pub fn overlay_for(
    b: &saman::Blocking,
    job: &Frozen,
    runner: RunnerTrust,
) -> villa::Result<Vec<ManifestEntry>> {
    let path = |e: &ManifestEntry| match e {
        ManifestEntry::File { path, .. } | ManifestEntry::Deleted { path } => path.clone(),
    };
    let sent: Vec<ManifestEntry> = job
        .manifest
        .iter()
        .chain(&job.extras)
        .filter(|e| !protected(&path(e)))
        .cloned()
        .collect();
    if runner != RunnerTrust::Shared || sent.is_empty() {
        return Ok(sent);
    }
    if !job.shared_overlay {
        let n = sent.len();
        let files = if n == 1 { "file" } else { "files" };
        return Err(villa::Error::invalid(format!(
            "runs here: {n} uncommitted {files}, and the project sends none to a shared runner \
             (runners.shared-overlay is off)"
        )));
    }
    for e in &sent {
        let ManifestEntry::File {
            path,
            sha256: Sha256(sha),
            ..
        } = e
        else {
            continue;
        };
        let named = String::from_utf8_lossy(path).escape_debug().to_string();
        let bytes = eitri::fs::read(b, blob_path(job, sha)).map_err(|e| {
            villa::Error::io(format!("runs here: the frozen bytes of {named}: {e}"))
        })?;
        if let Some(kind) = runstav::secrets::looks_like_secret(&String::from_utf8_lossy(&bytes)) {
            return Err(villa::Error::invalid(format!(
                "runs here: {named} may hold a secret ({kind}); it is never sent to a shared runner"
            )));
        }
    }
    Ok(sent)
}

/// The hub's file of blob SHA (`<store>/blobs/<sha256>`, sleipnir's blob store layout), for the frames that send it.
pub fn blob_path(job: &Frozen, sha: &[u8; 32]) -> PathBuf {
    job.blobs.join("blobs").join(hex(sha))
}

/// Sends JOB's blob SHA for attempt R through SEND, in chunks of at most 1 MiB, each with its offset and the total.
/// False when the link ended first.
pub fn send_blob(
    b: &saman::Blocking,
    send: &dyn Fn(Frame) -> bool,
    r: &JobRef,
    job: &Frozen,
    sha: &[u8; 32],
) -> villa::Result<bool> {
    let path = blob_path(job, sha);
    let bytes = eitri::fs::read(b, &path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let total = bytes.len() as u64;
    let mut offset = 0;
    // an empty blob is one empty chunk
    for chunk in bytes
        .chunks(hofr::MAX_CHUNK)
        .chain(bytes.is_empty().then_some(&[][..]))
    {
        let sent = send(Frame::Blob {
            r: r.clone(),
            sha256: Sha256(*sha),
            offset,
            total,
            bytes: chunk.to_vec(),
        });
        if !sent {
            return Ok(false);
        }
        offset += chunk.len() as u64;
    }
    Ok(true)
}

/// A bundle file the hub made for a runner: its owner removes it with [`BundleFile::end`]. A drop removes it only while
/// a panic unwinds.
#[derive(Debug)]
pub struct BundleFile {
    pub path: PathBuf,
    pub sha256: [u8; 32],
    pub size: u64,
}

impl BundleFile {
    /// The file removed.
    pub fn end(self, b: &saman::Blocking) {
        annall::done(
            eitri::fs::remove_file(b, &self.path),
            "std::fs::remove_file",
        );
    }
}

impl Drop for BundleFile {
    fn drop(&mut self) {
        saman::unwinding(|b| {
            annall::done(
                eitri::fs::remove_file(b, &self.path),
                "std::fs::remove_file",
            );
        });
    }
}

/// The bundle of COMMIT (as `refs/hub/job`) without what MIRROR_REFS reach, from the worktree at TOP, as a temporary
/// file under DIR. The user's repository is only read: the bundle is made in a temporary bare repository that
/// borrows its objects.
pub fn make_bundle(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    mirror_refs: &[String],
    dir: &Path,
) -> villa::Result<BundleFile> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if !oid(commit) {
        return Err(villa::Error::invalid(format!(
            "{commit:?} is not an object id"
        )));
    }
    let user = user_git(b, top).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let common = git_out(
        b,
        &user,
        "find the repository's objects",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let objects = PathBuf::from(OsStr::from_bytes(common.trim_ascii_end())).join("objects");
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("{}-{}-{n}", &commit[..12], std::process::id());
    let work = dir.join(format!("{name}.git"));
    let made = (|| {
        eitri::fs::create_dir_all(b, &work)
            .map_err(|e| villa::Error::io(format!("{}: {e}", work.display())))?;
        let bare = Git {
            git_dir: work.clone(),
            work_tree: None,
        };
        git_out(
            b,
            &bare,
            "make the bundle's repository",
            &["init", "-q", "--bare", "--template="],
        )?;
        let mut alt = objects.into_os_string().into_vec();
        alt.push(b'\n');
        eitri::fs::write(b, work.join("objects/info/alternates"), alt)
            .map_err(|e| villa::Error::io(e.to_string()))?;
        git_out(
            b,
            &bare,
            "name the commit",
            &["update-ref", "refs/hub/job", commit],
        )?;
        let file = dir.join(format!("{name}.bundle"));
        let mut args = vec![
            OsStr::new("bundle").to_os_string(),
            "create".into(),
            "-q".into(),
            file.clone().into_os_string(),
            "refs/hub/job".into(),
        ];
        let refs = present(b, &bare, mirror_refs);
        if !refs.is_empty() {
            args.push("--not".into());
            args.extend(refs.into_iter().map(Into::into));
        }
        git_out(b, &bare, "make the bundle", &args)?;
        Ok::<PathBuf, villa::Error>(file)
    })();
    annall::done(
        eitri::fs::remove_dir_all(b, &work),
        "std::fs::remove_dir_all",
    );
    let path = made?;
    let mut f = eitri::fs::open(b, &path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; sleipnir::sync::bundle::CHUNK];
    let mut size = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        size += k as u64;
    }
    Ok(BundleFile {
        path,
        sha256: h.finalize().into(),
        size,
    })
}

/// Sends FILE as bundle ID of attempt R through SEND, in 1 MiB chunks from FROM_OFFSET; each chunk carries the total
/// and the bundle's sha256. False when the link ended first.
pub fn send_bundle(
    b: &saman::Blocking,
    send: &dyn Fn(Frame) -> bool,
    r: &JobRef,
    id: &str,
    file: &BundleFile,
    from_offset: u64,
) -> villa::Result<bool> {
    let mut f = eitri::fs::open(b, &file.path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", file.path.display())))?;
    f.seek(SeekFrom::Start(from_offset))
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let mut offset = from_offset;
    while offset < file.size {
        let want = (file.size - offset).min(sleipnir::sync::bundle::CHUNK as u64) as usize;
        let mut bytes = vec![0u8; want];
        f.read_exact(&mut bytes)
            .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.path.display())))?;
        let sent = send(Frame::Bundle {
            r: r.clone(),
            id: id.into(),
            offset,
            total: file.size,
            sha256: Some(Sha256(file.sha256)),
            bytes,
        });
        if !sent {
            return Ok(false);
        }
        offset += want as u64;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hofr::{Nonce, Sha256};

    /// The user's git in DIR: no system or global config, a fixed identity.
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

    fn commit(b: &saman::Blocking, dir: &Path, file: &str, text: &str) -> String {
        eitri::fs::write(b, dir.join(file), text).unwrap();
        git(b, dir, &["add", "-A"]);
        git(b, dir, &["commit", "-qm", file]);
        git(b, dir, &["rev-parse", "HEAD"])
    }

    /// A bare origin in T and a clone of it with one pushed commit: (the clone, the pushed commit).
    fn cloned(b: &saman::Blocking, t: &Path) -> (PathBuf, String) {
        let origin = t.join("origin.git");
        git(b, t, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        let work = t.join("work");
        git(b, t, &["clone", "-q", origin.to_str().unwrap(), "work"]);
        let a = commit(b, &work, "a", "a\n");
        git(b, &work, &["push", "-q", "origin", "HEAD:main"]);
        git(b, &work, &["fetch", "-q", "origin"]);
        (work, a)
    }

    fn frozen(visibility: Visibility, not_on_origin: u32) -> Frozen {
        Frozen {
            worktree: PathBuf::from("/w"),
            repo: "p".into(),
            commit: "a".repeat(40),
            tree: "b".repeat(40),
            manifest: vec![],
            extras: vec![],
            input_key: "k".into(),
            blobs: PathBuf::from("/blobs"),
            pack_overlay: vec![],
            origin_url: Some("https://example.invalid/p.git".into()),
            not_on_origin,
            visibility,
            shared_overlay: false,
            tree_bytes: 0,
            optimized: false,
            fetched: vec![],
        }
    }

    #[test]
    fn a_build_is_optimized_by_the_profile_itself_and_not_by_one_package() {
        assert!(optimizes(
            "[profile.dev]\ndebug = false\nopt-level = 1 # for a measure\n"
        ));
        assert!(optimizes("[profile.test]\nopt-level = \"s\"\n"));
        assert!(!optimizes("[profile.dev]\nopt-level = 0\n"));
        assert!(!optimizes("[profile.dev.package.sha2]\nopt-level = 3\n"));
        assert!(!optimizes("[profile.release]\nopt-level = 3\n"));
    }

    fn l(path: &str, blob: &str) -> (String, String) {
        (path.to_string(), blob.to_string())
    }

    /// The repository of the fetch tests: the files a Cargo project has, and some a fetch must never see.
    fn project() -> Vec<(String, String)> {
        vec![
            l(".cargo/config.toml", "c-branch"),
            l(".yarn/releases/y.cjs", "y"),
            l("Cargo.lock", "lock"),
            l("Cargo.toml", "toml"),
            l("scripts/x.sh", "x"),
            l("src/lib.rs", "lib"),
            l("sub/.cargo/config.toml", "sub"),
        ]
    }

    fn keep() -> forseti::FetchKeep {
        forseti::FetchKeep {
            pins: vec!["Cargo.lock".into(), "Cargo.toml".into()],
            tree: vec!["src/lib.rs".into()],
            config: vec![".cargo/config.toml".into()],
            list: None,
        }
    }

    /// What the tree holds after the manifest: path to `blob:ID`, `empty` or `file:SHA` (the first byte, in hex).
    fn applied(
        listing: &[(String, String)],
        manifest: &[ManifestEntry],
    ) -> std::collections::BTreeMap<String, String> {
        let mut t: std::collections::BTreeMap<String, String> = listing
            .iter()
            .map(|(p, b)| (p.clone(), format!("blob:{b}")))
            .collect();
        for e in manifest {
            match e {
                ManifestEntry::File { path, sha256, .. } => {
                    let p = String::from_utf8(path.clone()).unwrap();
                    let what = if sha256.0 == EMPTY_SHA256 {
                        "empty".to_string()
                    } else {
                        format!("file:{:02x}", sha256.0[0])
                    };
                    t.insert(p, what);
                }
                ManifestEntry::Deleted { path } => {
                    t.remove(&String::from_utf8(path.clone()).unwrap());
                }
            }
        }
        t
    }

    fn file(path: &str, first: u8) -> ManifestEntry {
        ManifestEntry::File {
            path: path.as_bytes().to_vec(),
            mode: 0o100644,
            sha256: Sha256([first; 32]),
            size: 1,
        }
    }

    fn tree_of(
        overlay: &[ManifestEntry],
        base: Option<(&[(String, String)], u8)>,
    ) -> std::collections::BTreeMap<String, String> {
        let listing = project();
        let config = |p: &str| -> villa::Result<ManifestEntry> { Ok(file(p, base.unwrap().1)) };
        let b = base.map(|(listing, _)| Base {
            listing,
            config: &config,
        });
        let m = fetch_manifest(&listing, overlay, &keep(), b).unwrap();
        applied(&listing, &m)
    }

    // [D] pure: a fetch's tree holds its pins, its `tree` paths (empty) and its `config`, for an author and a gate;
    // a branch's script, a vendored release and a nested config are absent
    #[test]
    fn a_fetchs_tree_holds_only_pins_tree_files_and_config() {
        let base = project();
        for t in [tree_of(&[], None), tree_of(&[], Some((&base, 9)))] {
            let paths: Vec<&str> = t.keys().map(String::as_str).collect();
            assert_eq!(
                paths,
                [
                    ".cargo/config.toml",
                    "Cargo.lock",
                    "Cargo.toml",
                    "src/lib.rs"
                ]
            );
            assert_eq!(t["src/lib.rs"], "empty");
            assert_eq!(t["Cargo.lock"], "blob:lock");
        }
    }

    // [D] pure: a gate's fetch has the base's `config` file, not the branch's
    #[test]
    fn a_gates_fetch_sees_the_base_config() {
        let base = project();
        let t = tree_of(&[], Some((&base, 9)));
        assert_eq!(t[".cargo/config.toml"], "file:09");
        assert_eq!(t["Cargo.lock"], "blob:lock", "the pins are the branch's");
    }

    // [D] pure: a config file the base lacks is not in a gate's fetch, whatever the branch adds
    #[test]
    fn a_gates_fetch_has_no_config_file_the_base_lacks() {
        let none: Vec<(String, String)> = vec![l("Cargo.lock", "lock")];
        let t = tree_of(&[], Some((&none, 9)));
        assert!(!t.contains_key(".cargo/config.toml"), "{t:?}");
    }

    // [D] pure: an author's fetch has its own `config`, an uncommitted edit of it too
    #[test]
    fn an_authors_fetch_sees_its_own_config() {
        let t = tree_of(&[file(".cargo/config.toml", 7)], None);
        assert_eq!(t[".cargo/config.toml"], "file:07");
        let t = tree_of(&[], None);
        assert_eq!(t[".cargo/config.toml"], "blob:c-branch");
    }

    // [D] pure: a path the branch deleted (`git rm`, not committed) is absent from the fetch's tree, a `tree` path and a
    // pin alike: the commit's file never comes back
    #[test]
    fn a_deleted_tree_path_or_pin_is_absent_from_the_fetchs_tree() {
        let gone = |p: &str| ManifestEntry::Deleted {
            path: p.as_bytes().to_vec(),
        };
        let base = project();
        for t in [
            tree_of(&[gone("src/lib.rs"), gone("Cargo.lock")], None),
            tree_of(&[gone("src/lib.rs"), gone("Cargo.lock")], Some((&base, 9))),
        ] {
            assert!(!t.contains_key("src/lib.rs"), "{t:?}");
            assert!(!t.contains_key("Cargo.lock"), "{t:?}");
            assert_eq!(t["Cargo.toml"], "blob:toml");
        }
    }

    /// A use of the artifact KEY, built by a job that keeps KEEP (none: no fetch) and uses INNER.
    fn built(
        key: char,
        keep: Option<forseti::FetchKeep>,
        inner: Vec<forseti::ArtifactUse>,
    ) -> forseti::ArtifactUse {
        let mut spec = crate::runners::queue::blank_spec("deps");
        spec.derived.fetch = keep;
        spec.artifacts = inner.into();
        forseti::ArtifactUse {
            name: format!("a-{key}"),
            kind: "command".into(),
            use_: "ro".into(),
            at: None,
            key: forseti::ArtifactKey(key.to_string().repeat(64)),
            route: None,
            build: Some(Box::new(spec)),
        }
    }

    // [D] pure (a temp blob store): the inputs of every fetch artifact among a job's uses are kept, one under another
    // artifact too, and a use that is no fetch keeps nothing; a fetch finds its own inputs, any other all of them
    #[test]
    fn the_inputs_of_every_fetch_among_the_uses_are_kept() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let listing = project();
            let (fetch, other) = ('b'.to_string().repeat(64), 'a'.to_string().repeat(64));
            let uses = [
                built('a', None, vec![built('b', Some(keep()), vec![])]),
                built('c', None, vec![]),
            ];
            for base in [None, Some(project())] {
                let mut fz = frozen(Visibility::Private, 0);
                fz.blobs = t.path().join("blobs");
                let config = |p: &str| -> villa::Result<ManifestEntry> { Ok(file(p, 9)) };
                let b = base.as_deref().map(|listing| Base {
                    listing,
                    config: &config,
                });
                fz.keep_fetches(b2, &uses, &listing, b).unwrap();
                let keys: Vec<&str> = fz.fetched.iter().map(|f| f.key.as_str()).collect();
                assert_eq!(keys, [fetch.as_str()], "only the fetch is kept");
                let kept = fz.for_fetch(&fetch);
                let paths: Vec<String> = applied(&listing, &kept.manifest).into_keys().collect();
                assert_eq!(
                    paths,
                    [
                        ".cargo/config.toml",
                        "Cargo.lock",
                        "Cargo.toml",
                        "src/lib.rs"
                    ],
                    "a fetch is given the files it names, never the whole tree"
                );
                assert!(kept.extras.is_empty());
                assert!(
                    fz.for_fetch(&other).manifest == fz.manifest,
                    "a build that is no fetch is given every input"
                );
            }
        })
        .unwrap();
    }

    // [D] pure (temp repos, real git): public needs both the project's word and the origin's refs
    #[test]
    fn public_needs_visibility_and_reachability() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let (work, a) = cloned(b2, t.path());
            let o = origin_of(b2, &work).unwrap();
            assert_eq!(o.refs, vec![a.clone()]);
            assert!(o.url.as_deref().is_some_and(|u| u.ends_with("origin.git")));
            assert_eq!(not_on(b2, &work, &a, &o.refs).unwrap(), 0);
            let b = commit(b2, &work, "b", "b\n");
            assert_eq!(not_on(b2, &work, &b, &o.refs).unwrap(), 1);
            assert_eq!(
                not_on(b2, &work, &b, &[]).unwrap(),
                2,
                "no origin: none of it is there"
            );

            let none: &[String] = &[];
            assert_eq!(job_trust(Visibility::Public, 0, none), JobTrust::Public);
            assert_eq!(job_trust(Visibility::Private, 0, none), JobTrust::Private);
            assert_eq!(job_trust(Visibility::Public, 1, none), JobTrust::Private);
            assert_eq!(
                job_trust(Visibility::Public, 0, &["K".into()]),
                JobTrust::PrivateKeys
            );

            // frozen at submit: one unpushed commit keeps a public project's job private, the push makes it public
            let blobs = t.path().join("blobs");
            let f = freeze(b2, &work, &[], Visibility::Public, false, &blobs).unwrap();
            assert_eq!((f.commit.as_str(), f.not_on_origin), (b.as_str(), 1));
            assert_eq!(f.trust(&[]), JobTrust::Private);
            assert_eq!(f.commits_not_on_origin(), 1);
            git(b2, &work, &["push", "-q", "origin", "HEAD:main"]);
            git(b2, &work, &["fetch", "-q", "origin"]);
            let f = freeze(b2, &work, &[], Visibility::Public, false, &blobs).unwrap();
            assert_eq!(f.trust(&[]), JobTrust::Public);
            let f = freeze(b2, &work, &[], Visibility::Private, false, &blobs).unwrap();
            assert_eq!(
                (f.trust(&[]), f.commits_not_on_origin()),
                (JobTrust::Private, 0)
            );
        })
        .unwrap();
    }

    // [D] pure (temp repos, real git; git-hook-env-leaks-into-scripts): `jobs check` run from a git hook inherits
    // `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the rest, which name the repository the hook runs for: the
    // freeze takes the worktree it is given, and never the one the environment names
    #[test]
    fn a_freeze_from_a_hook_environment_takes_the_named_worktree() {
        const TEST: &str =
            "runners::sync::tests::a_freeze_from_a_hook_environment_takes_the_named_worktree";
        saman::entry(|b| {
            // the child: the process's own environment is the hook's (the parent gave it), and the freeze runs in it
            if let (Some(work), Some(a), Some(blobs)) = (
                stig::var_os("DRGNX_TEST_FREEZE_WORK"),
                stig::var("DRGNX_TEST_FREEZE_COMMIT"),
                stig::var_os("DRGNX_TEST_FREEZE_BLOBS"),
            ) {
                let work = PathBuf::from(work);
                let f =
                    freeze(b, &work, &[], Visibility::Private, false, Path::new(&blobs)).unwrap();
                assert_eq!(f.commit, a, "the named worktree's, not the environment's");
                assert_eq!(f.worktree, work);
                return;
            }
            let t = tempfile::tempdir().unwrap();
            let (work, a) = cloned(b, t.path());
            let other = t.path().join("other");
            eitri::fs::create_dir_all(b, &other).unwrap();
            git(b, &other, &["init", "-q"]);
            let o = commit(b, &other, "o", "o\n");
            assert_ne!(a, o);
            let dot = other.join(".git");
            let leaks: [(&str, PathBuf); 6] = [
                ("GIT_DIR", dot.clone()),
                ("GIT_WORK_TREE", other.clone()),
                ("GIT_INDEX_FILE", dot.join("index")),
                ("GIT_PREFIX", PathBuf::from("sub/")),
                ("GIT_COMMON_DIR", dot.clone()),
                ("GIT_OBJECT_DIRECTORY", dot.join("objects")),
            ];
            // the freeze runs in a child of this binary whose environment is a hook's: a process never changes its own
            let blobs = t.path().join("blobs");
            let mut env: Vec<(&str, &std::ffi::OsStr)> =
                leaks.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
            env.push(("DRGNX_TEST_FREEZE_WORK", work.as_os_str()));
            env.push(("DRGNX_TEST_FREEZE_COMMIT", std::ffi::OsStr::new(&a)));
            env.push(("DRGNX_TEST_FREEZE_BLOBS", blobs.as_os_str()));
            let run = raun::proc::rerun_test(TEST, false, &env).unwrap();
            assert!(
                run.status.success(),
                "the freeze in a hook environment failed:\n{}",
                run.output
            );
        })
        .unwrap();
    }

    // [D] pure: the four cases of §6.2's table, and never to `shared` without the public origin
    #[test]
    fn plan_picks_each_of_the_four_cases() {
        saman::entry(|b2| {
            use RunnerTrust::*;
            let url = "https://example.invalid/p.git".to_string();
            let public = frozen(Visibility::Public, 0);
            for r in [Mine, MyCloud, Shared] {
                assert_eq!(
                    plan(&public, r, 50 << 20, None),
                    SyncPlan::Origin {
                        url: url.clone(),
                        cred: None
                    },
                    "{r:?}"
                );
            }
            let private = frozen(Visibility::Private, 0);
            for r in [Mine, MyCloud] {
                assert_eq!(
                    plan(&private, r, 50 << 20, Some("DEPLOY")),
                    SyncPlan::Origin {
                        url: url.clone(),
                        cred: Some("DEPLOY".into())
                    }
                );
                assert_eq!(
                    plan(&private, r, BUNDLE_OVER + 1, None),
                    SyncPlan::Bundle {
                        bytes: BUNDLE_OVER + 1
                    }
                );
                assert_eq!(plan(&private, r, BUNDLE_OVER, None), SyncPlan::Push);
            }
            // a deploy key fetches only what the origin has
            let ahead = frozen(Visibility::Private, 2);
            assert_eq!(plan(&ahead, Mine, 1, Some("DEPLOY")), SyncPlan::Push);
            // shared: the public origin or never, whatever the key or the gap
            let unpushed = frozen(Visibility::Public, 3);
            assert_eq!(
                plan(&unpushed, Shared, 1, Some("DEPLOY")),
                SyncPlan::Never("runs here: 3 commits not on origin".into())
            );
            assert!(matches!(
                plan(&private, Shared, 1, Some("DEPLOY")),
                SyncPlan::Never(w) if w.contains("private")
            ));
            let mut no_url = frozen(Visibility::Public, 0);
            no_url.origin_url = None;
            assert!(matches!(plan(&no_url, Shared, 1, None), SyncPlan::Never(_)));
            assert_eq!(
                plan(&no_url, Mine, 1, None),
                SyncPlan::Push,
                "no origin URL: pushed to a runner of the user's"
            );

            // the gap is measured against what the mirror already has
            let t = tempfile::tempdir().unwrap();
            let (work, a) = cloned(b2, t.path());
            let noise: String = (0..20_000).map(|i| format!("{i:x}")).collect();
            let b = commit(b2, &work, "big", &noise);
            let all = missing_bytes(b2, &work, &b, &[]).unwrap();
            let gap = missing_bytes(b2, &work, &b, std::slice::from_ref(&a)).unwrap();
            assert!(gap > 0 && gap < all, "{gap} of {all}");
            assert_eq!(
                missing_bytes(b2, &work, &b, std::slice::from_ref(&b)).unwrap(),
                0
            );
            let unknown = "f".repeat(40);
            assert_eq!(
                missing_bytes(b2, &work, &b, &[a, unknown]).unwrap(),
                gap,
                "a ref the hub lacks is left out"
            );
        })
        .unwrap();
    }

    // [D] pure (a temp repo, real git): the lock's protected files are never sent, to any runner
    #[test]
    fn the_lock_files_are_never_in_an_overlay() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (work, _) = cloned(b, t.path());
            eitri::fs::create_dir_all(b, work.join(".claude")).unwrap();
            eitri::fs::create_dir_all(b, work.join("src")).unwrap();
            for (f, text) in [
                (".envrc", "export TOKEN=x\n"),
                ("mise.toml", "[tools]\n"),
                (".claude/settings.json", "{}\n"),
                ("src/a.rs", "fn a() {}\n"),
            ] {
                eitri::fs::write(b, work.join(f), text).unwrap();
            }
            let blobs = t.path().join("blobs");
            let mut f = freeze(b, &work, &[], Visibility::Public, true, &blobs).unwrap();
            // the freeze itself leaves the protected files out: only src/a.rs is frozen
            assert_eq!(
                f.manifest.len(),
                1,
                "protected never frozen: {:?}",
                f.manifest
            );
            let path = |e: &ManifestEntry| match e {
                ManifestEntry::File { path, .. } | ManifestEntry::Deleted { path } => path.clone(),
            };
            for r in [RunnerTrust::Mine, RunnerTrust::MyCloud, RunnerTrust::Shared] {
                let sent: Vec<Vec<u8>> = overlay_for(b, &f, r).unwrap().iter().map(path).collect();
                assert_eq!(sent, vec![b"src/a.rs".to_vec()], "{r:?}");
            }
            // only protected files changed: nothing to send, so a shared runner may take it even with the overlay off
            eitri::fs::remove_file(b, work.join("src/a.rs")).unwrap();
            f = freeze(b, &work, &[], Visibility::Public, false, &blobs).unwrap();
            assert_eq!(overlay_for(b, &f, RunnerTrust::Shared).unwrap(), vec![]);
            // the bytes of every sent file are in the hub's store, under their hash
            eitri::fs::write(b, work.join("src/a.rs"), "fn a() {}\n").unwrap();
            f = freeze(b, &work, &[], Visibility::Public, true, &blobs).unwrap();
            let Some(ManifestEntry::File {
                sha256: Sha256(sha),
                ..
            }) = overlay_for(b, &f, RunnerTrust::Mine)
                .unwrap()
                .first()
                .cloned()
            else {
                panic!("a file")
            };
            assert_eq!(
                eitri::fs::read(b, blob_path(&f, &sha)).unwrap(),
                b"fn a() {}\n"
            );
            assert_eq!(blob_path(&f, &sha), blobs.join("blobs").join(hex(&sha)));
            // a protected file's bytes never reach the store
            let kept = eitri::fs::read_dir(b, blobs.join("blobs")).unwrap().count();
            assert_eq!(kept, 1, "only src/a.rs's bytes are kept");
        })
        .unwrap();
    }

    // [D] pure: a bundle goes in 1 MiB chunks from the offset, each with the total and the hash; its file goes with it
    #[test]
    fn a_bundle_is_sent_in_chunks_from_its_offset() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let (work, a) = cloned(b2, t.path());
            // bytes no compressor shrinks (xorshift)
            let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
            let noise: Vec<u8> = (0..3_000_000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            eitri::fs::write(b2, work.join("noise"), &noise).unwrap();
            git(b2, &work, &["add", "-A"]);
            git(b2, &work, &["commit", "-qm", "noise"]);
            let b = git(b2, &work, &["rev-parse", "HEAD"]);
            let file = make_bundle(b2, &work, &b, &[a], &t.path().join("bundles")).unwrap();
            assert!(file.size > 2 << 20, "{}", file.size);
            let r = JobRef {
                job: "x1".into(),
                attempt: 1,
                nonce: Nonce([3; 16]),
            };
            let sent = std::cell::RefCell::new(vec![]);
            let send = |f: Frame| {
                sent.borrow_mut().push(f);
                true
            };
            let from = (1 << 20) + 5;
            assert!(send_bundle(b2, &send, &r, "b1", &file, from).unwrap());
            let mut at = from;
            let mut bytes = vec![];
            for f in sent.borrow().iter() {
                let Frame::Bundle {
                    r: x,
                    id,
                    offset,
                    total,
                    sha256,
                    bytes: chunk,
                } = f
                else {
                    panic!("{f:?}")
                };
                assert_eq!((x, id.as_str(), *offset, *total), (&r, "b1", at, file.size));
                assert_eq!(*sha256, Some(Sha256(file.sha256)));
                assert!(chunk.len() <= 1 << 20 && !chunk.is_empty());
                at += chunk.len() as u64;
                bytes.extend_from_slice(chunk);
            }
            assert_eq!(at, file.size);
            assert_eq!(
                bytes,
                eitri::fs::read(b2, &file.path).unwrap()[from as usize..]
            );
            let path = file.path.clone();
            file.end(b2);
            assert!(
                !eitri::fs::present(b2, &path),
                "the hub's temporary file goes with it"
            );
        })
        .unwrap();
    }
}
