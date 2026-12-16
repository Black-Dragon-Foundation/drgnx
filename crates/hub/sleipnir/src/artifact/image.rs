//! The `image` kind: an artifact that is a container image.
//!
//! - **The key.** [`image_tag`] is CI's image tag rule (`test/container/image-tag.sh`) over the frozen tree: the first 16
//!   hex digits of a sha256 over the Containerfile, every file its `COPY` and `ADD` lines take from the build context,
//!   and the base image's tag. [`image_key`] adds the files of the entry's `tag-inputs` (the mise pins among them), so
//!   an edit of anything the image is made from is a new key and an unchanged image keeps its key.
//! - **The plan.** The hub asks the registry for the digest of this tree's tag only ([`plan_image`]): a registry that
//!   has it is pulled from by digest, one that lacks it means the runner builds the image from the tree. The registry's
//!   older image under another tag is never used for this key.
//! - **Use.** A job runs the image by its ID, and only when the image's label names the key
//!   ([`crate::linux::podman::ImageRef`]).

use std::collections::BTreeMap;

use forseti::ArtifactKey;
use sha2::{Digest, Sha256};

/// An `image` entry of a pack, as the hub reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageEntry {
    pub name: String,
    /// The registry repository (`host/name`), checked against the project's allow-list.
    pub registry_repo: String,
    /// Globs of the tree's files whose content is in the key besides what the tag rule reads (`.github/ci/mise.toml`).
    pub tag_inputs: Vec<String>,
    /// The Containerfile's path in the tree.
    pub containerfile: String,
    /// The build context's folder in the tree.
    pub context: String,
}

/// What the hub decides at submit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePlan {
    /// The registry has this key's image: the runner pulls it by this platform digest.
    Pull { digest: String },
    /// It has not: the runner builds the image from the tree.
    Build,
}

/// Pull when REGISTRY_DIGEST (the registry's digest for this key's own tag) is a platform digest, else build.
pub fn plan_image(_key: &ArtifactKey, registry_digest: Option<String>) -> ImagePlan {
    match registry_digest.filter(|d| digest_ok(d)) {
        Some(digest) => ImagePlan::Pull { digest },
        None => ImagePlan::Build,
    }
}

/// `sha256:` and 64 hex digits.
pub fn digest_ok(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The files of a tree, as the tag rule reads them: by path, from the tree's root.
pub trait TreeFiles {
    /// The sha256 (hex) of the file at PATH; none when there is no such file.
    fn sha256(&self, b: &saman::Blocking, path: &str) -> Option<String>;
    /// The text of the file at PATH.
    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String>;
    /// Whether PATH is a folder.
    fn is_dir(&self, path: &str) -> bool;
    /// Every file under the folder DIR, as paths from DIR (`a/b.txt`), in byte order.
    fn files_under(&self, dir: &str) -> Vec<String>;
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The context sources of each `COPY` and `ADD` of TEXT, in order: continued lines joined, options and the destination
/// left out; a `COPY --from=` takes from another stage and a URL from no file here.
fn sources(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut line = String::new();
    for l in text.lines() {
        line.push_str(l);
        if line.ends_with('\\') {
            line.pop();
            line.push(' ');
            continue;
        }
        let joined = std::mem::take(&mut line);
        let w: Vec<&str> = joined
            .split([' ', '\t'])
            .filter(|x| !x.is_empty())
            .collect();
        let Some(op) = w.first() else { continue };
        if !(op.eq_ignore_ascii_case("COPY") || op.eq_ignore_ascii_case("ADD")) {
            continue;
        }
        let mut from = false;
        let mut args: Vec<&str> = vec![];
        for x in &w[1..] {
            if x.starts_with("--from=") {
                from = true;
            } else if !x.starts_with("--") {
                args.push(x);
            }
        }
        if !from && args.len() > 1 {
            out.extend(
                args[..args.len() - 1]
                    .iter()
                    .filter(|a| !a.contains("://"))
                    .map(|a| a.to_string()),
            );
        }
    }
    out
}

/// The base file a Containerfile names in a line `# base: NAME FILE` (the first one).
fn base_file(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        (w.first() == Some(&"#") && w.get(1) == Some(&"base:") && w.len() >= 4)
            .then(|| w[3].to_string())
    })
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(d, _)| d)
}

fn join(dir: &str, rel: &str) -> String {
    if dir == "." {
        rel.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

/// CI's tag of the image built from CONTAINERFILE in TREE: `image-tag.sh`'s rule, byte for byte. Err names the source a
/// `COPY` takes that the tree lacks (never a tag of part of the inputs).
pub fn image_tag(
    b: &saman::Blocking,
    tree: &dyn TreeFiles,
    containerfile: &str,
) -> villa::Result<String> {
    tag_at(b, tree, containerfile, 0).map_err(villa::Error::invalid)
}

fn tag_at(
    b: &saman::Blocking,
    tree: &dyn TreeFiles,
    containerfile: &str,
    depth: u8,
) -> Result<String, String> {
    if depth > 8 {
        return Err(format!("{containerfile}: bases nest too deep"));
    }
    let text = tree
        .text(b, containerfile)
        .ok_or_else(|| format!("{containerfile} is not in the tree"))?;
    let ctx = dirname(containerfile);
    let mut manifest = String::new();
    manifest.push_str(&sha_hex(text.as_bytes()));
    manifest.push('\n');
    if let Some(base) = base_file(&text) {
        let path = join(ctx, &base);
        if tree.text(b, &path).is_none() {
            return Err(format!(
                "{containerfile} names the base {base}, which is not in {ctx}"
            ));
        }
        manifest.push_str(&format!("base {}\n", tag_at(b, tree, &path, depth + 1)?));
    }
    for src in sources(&text) {
        // `find base/` and `find base` print the same names
        let named = src.trim_end_matches('/');
        let path = join(ctx, named);
        if tree.is_dir(&path) {
            for f in tree.files_under(&path) {
                let full = join(&path, &f);
                let sha = tree
                    .sha256(b, &full)
                    .ok_or_else(|| format!("{full} is not in the tree"))?;
                manifest.push_str(&format!("{sha}  {}\n", join(named, &f)));
            }
        } else if let Some(sha) = tree.sha256(b, &path) {
            manifest.push_str(&format!("{sha}  {src}\n"));
        } else {
            return Err(format!(
                "{containerfile} copies {src}, which is not in {ctx}"
            ));
        }
    }
    Ok(sha_hex(manifest.as_bytes())[..16].to_string())
}

/// Every file of TREE that the tag rule reads for CONTAINERFILE: the Containerfile, the Containerfiles of its bases, and
/// each file a `COPY` or `ADD` takes (a folder gives all its files). They are the files the key names, so an image
/// built from only these has the key's content and no other ([`stage_context`]). Sorted, each once.
pub fn keyed_files(
    b: &saman::Blocking,
    tree: &dyn TreeFiles,
    containerfile: &str,
) -> villa::Result<Vec<String>> {
    let mut out = std::collections::BTreeSet::new();
    keyed_at(b, tree, containerfile, 0, &mut out).map_err(villa::Error::invalid)?;
    Ok(out.into_iter().collect())
}

/// [`keyed_files`] for one Containerfile and its bases: the same walk as [`tag_at`].
fn keyed_at(
    b: &saman::Blocking,
    tree: &dyn TreeFiles,
    containerfile: &str,
    depth: u8,
    out: &mut std::collections::BTreeSet<String>,
) -> Result<(), String> {
    if depth > 8 {
        return Err(format!("{containerfile}: bases nest too deep"));
    }
    let text = tree
        .text(b, containerfile)
        .ok_or_else(|| format!("{containerfile} is not in the tree"))?;
    out.insert(containerfile.to_string());
    let ctx = dirname(containerfile);
    if let Some(base) = base_file(&text) {
        let path = join(ctx, &base);
        if tree.text(b, &path).is_none() {
            return Err(format!(
                "{containerfile} names the base {base}, which is not in {ctx}"
            ));
        }
        keyed_at(b, tree, &path, depth + 1, out)?;
    }
    for src in sources(&text) {
        let path = join(ctx, src.trim_end_matches('/'));
        if tree.is_dir(&path) {
            out.extend(tree.files_under(&path).iter().map(|f| join(&path, f)));
        } else if tree.sha256(b, &path).is_some() {
            out.insert(path);
        } else {
            return Err(format!(
                "{containerfile} copies {src}, which is not in {ctx}"
            ));
        }
    }
    Ok(())
}

/// A folder of files on disk, read once, as [`TreeFiles`] (the tree a runner synced for a job).
pub struct DirTree {
    root: std::path::PathBuf,
    files: std::collections::BTreeSet<String>,
    dirs: std::collections::BTreeSet<String>,
}

impl DirTree {
    /// The files and folders under ROOT.
    pub fn read(b: &saman::Blocking, root: &std::path::Path) -> villa::Result<DirTree> {
        let mut t = DirTree {
            root: root.to_path_buf(),
            files: Default::default(),
            dirs: Default::default(),
        };
        for (rel, _, e) in super::store::entries(b, root)? {
            if matches!(e, super::store::Entry::Dir) {
                t.dirs.insert(rel);
            } else {
                t.files.insert(rel);
            }
        }
        Ok(t)
    }

    fn bytes(&self, b: &saman::Blocking, path: &str) -> Option<Vec<u8>> {
        if !self.files.contains(path) {
            return None;
        }
        eitri::fs::read(b, self.root.join(path)).ok()
    }
}

impl TreeFiles for DirTree {
    fn sha256(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        self.bytes(b, path).map(|x| sha_hex(&x))
    }

    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        String::from_utf8(self.bytes(b, path)?).ok()
    }

    fn is_dir(&self, path: &str) -> bool {
        let p = path.trim_end_matches('/');
        p.is_empty() || p == "." || self.dirs.contains(p)
    }

    fn files_under(&self, dir: &str) -> Vec<String> {
        let d = dir.trim_end_matches('/');
        let prefix = if d.is_empty() || d == "." {
            String::new()
        } else {
            format!("{d}/")
        };
        self.files
            .iter()
            .filter_map(|p| p.strip_prefix(&prefix).map(String::from))
            .collect()
    }
}

/// The folder in a job's folder that holds the files an image is built from ([`stage_context`]).
pub const STAGED: &str = "keyed";

/// The keyed files of CONTAINERFILE ([`keyed_files`]) of the tree SRC, copied under DEST (made new) at their paths in the
/// tree. The build context is this folder, so the image holds what its key names and nothing else a tree may hold: two
/// trees with one key give one image, and a copy of it is safe for every role.
pub fn stage_context(
    b: &saman::Blocking,
    src: &std::path::Path,
    containerfile: &str,
    dest: &std::path::Path,
) -> villa::Result<()> {
    let tree = DirTree::read(b, src)?;
    let files = keyed_files(b, &tree, containerfile)?;
    let io =
        |p: &std::path::Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", p.display()));
    if eitri::fs::present(b, dest) {
        eitri::fs::remove_dir_all(b, dest).map_err(|e| io(dest, e))?;
    }
    eitri::fs::create_dir_all(b, dest).map_err(|e| io(dest, e))?;
    for f in files {
        let to = dest.join(&f);
        if let Some(parent) = to.parent() {
            eitri::fs::create_dir_all(b, parent).map_err(|e| io(parent, e))?;
        }
        eitri::fs::copy(b, src.join(&f), &to).map_err(|e| io(&to, e))?;
    }
    Ok(())
}

/// The key of the image E at TAG ([`image_tag`]) with INPUTS (`(path, sha256)` of the tree's files that match
/// `tag_inputs`): it changes when the tag does, when any of those files does, and with the repository.
pub fn image_key(e: &ImageEntry, tag: &str, inputs: &[(String, String)]) -> ArtifactKey {
    let mut h = Sha256::new();
    let mut word = |w: &str| {
        h.update((w.len() as u64).to_le_bytes());
        h.update(w.as_bytes());
    };
    word("image/1");
    word(&e.registry_repo);
    word(tag);
    let mut sorted: Vec<&(String, String)> = inputs.iter().collect();
    sorted.sort();
    for (p, s) in sorted {
        word(p);
        word(s);
    }
    ArtifactKey(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A tree of fixed files, for tests and for a hub that has the files read already.
#[derive(Clone, Debug, Default)]
pub struct MapTree(pub BTreeMap<String, Vec<u8>>);

impl TreeFiles for MapTree {
    fn sha256(&self, _b2: &saman::Blocking, path: &str) -> Option<String> {
        self.0.get(path).map(|b| sha_hex(b))
    }
    fn text(&self, _b2: &saman::Blocking, path: &str) -> Option<String> {
        self.0
            .get(path)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }
    fn is_dir(&self, path: &str) -> bool {
        let p = format!("{path}/");
        self.0.keys().any(|k| k.starts_with(&p))
    }
    fn files_under(&self, dir: &str) -> Vec<String> {
        let p = format!("{dir}/");
        // byte order, as `LC_ALL=C sort` has it (a BTreeMap iterates in that order)
        self.0
            .keys()
            .filter_map(|k| k.strip_prefix(&p).map(String::from))
            .collect()
    }
}

/// How a committed `image` artifact is recorded: `image.json` in its folder of the store.
pub const RECORD: &str = "image.json";

/// What the store's folder of an `image` artifact says about its image.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Recorded {
    /// podman's image ID.
    pub id: String,
    /// `built` (here, from the tree: the image carries the key's label) or `pulled` (by digest from the allow-listed
    /// registry, which the runner checked and recorded: the pairing is the proof).
    pub source: String,
    /// The reference it was pulled by.
    #[serde(default)]
    pub reference: Option<String>,
}

/// The content digest of an image artifact whose podman image is ID: `sha256:<id>` (the id is the digest of the
/// image's config, the same after `podman save` and `podman load`; artifact placement spec §4, §6.3).
pub fn digest_of(id: &str) -> String {
    format!("sha256:{}", id.strip_prefix("sha256:").unwrap_or(id))
}

/// The id podman gives the image of the OCI archive at ARCHIVE once it is loaded: the digest of the config that the
/// archive's first manifest names (`index.json`, then that manifest's blob). Read before the load, so a stream whose image
/// is not the one the hub named loads nothing.
pub fn archive_id(b: &saman::Blocking, archive: &std::path::Path) -> villa::Result<String> {
    let bad = |what: &str| villa::Error::invalid(format!("the image archive: {what}"));
    let io = |e: std::io::Error| villa::Error::io(format!("{}: {e}", archive.display()));
    let f = eitri::fs::open(b, archive).map_err(io)?;
    let mut tar = tar::Archive::new(f);
    let mut index = None;
    let mut blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for entry in tar.entries().map_err(io)? {
        let mut entry = entry.map_err(io)?;
        let name = entry
            .path()
            .map_err(|e| bad(&e.to_string()))?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        // a JSON document of the archive is small; a layer is never read
        let wanted = name == "index.json" || name.starts_with("blobs/sha256/");
        if !wanted || entry.size() > 1 << 20 {
            continue;
        }
        let mut bytes = vec![];
        std::io::Read::read_to_end(&mut entry, &mut bytes).map_err(io)?;
        if name == "index.json" {
            index = Some(bytes);
        } else {
            blobs.insert(name, bytes);
        }
    }
    let index: serde_json::Value =
        serde_json::from_slice(&index.ok_or_else(|| bad("no index.json"))?)
            .map_err(|e| bad(&e.to_string()))?;
    let manifest = index["manifests"][0]["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or_else(|| bad("no manifest in index.json"))?;
    let manifest: serde_json::Value = serde_json::from_slice(
        blobs
            .get(&format!("blobs/sha256/{manifest}"))
            .ok_or_else(|| bad("the manifest is not in the archive"))?,
    )
    .map_err(|e| bad(&e.to_string()))?;
    manifest["config"]["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_string)
        .ok_or_else(|| bad("the manifest names no config"))
}

/// The record REC written into the part folder PART.
fn write_record(b: &saman::Blocking, part: &std::path::Path, rec: &Recorded) -> villa::Result<()> {
    eitri::replace_file(
        b,
        std::path::Path::new(&part.join(RECORD)),
        AsRef::<[u8]>::as_ref(
            &serde_json::to_vec_pretty(rec).map_err(|e| villa::Error::internal(e.to_string()))?,
        ),
    )
    .map_err(|e| villa::Error::io(e.to_string()))?;
    Ok(())
}

/// Commits the image artifact PART with its record REC into REG at NOW: one artifact item, whose part the podman image
/// is (artifact placement spec §7.1), so the guard removes the folder and the image together. Returns its folder.
pub fn commit(
    b: &saman::Blocking,
    part: super::store::PartDir,
    rec: &Recorded,
    reg: &mut crate::sync::register::Register,
    now: u64,
) -> villa::Result<std::path::PathBuf> {
    if let Err(e) = write_record(b, part.path(), rec) {
        part.abandon(b);
        return Err(e);
    }
    let id = part.item_id();
    let done = part.commit(b, reg, now)?;
    reg.transition(
        b,
        &id,
        crate::sync::register::Change::Image(rec.id.clone()),
        now,
    )?;
    Ok(done)
}

/// How long a `podman save` or `podman load` of an artifact's image may take.
const MOVE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `podman save --format oci-archive` of image ID into the new file AT (artifact placement spec §6.2): an OCI archive
/// keeps the image's id through a `load`, whatever format it was built in.
pub fn save(b: &saman::Blocking, id: &str, at: &std::path::Path) -> villa::Result<()> {
    let at_s = at
        .to_str()
        .ok_or_else(|| villa::Error::invalid("not a UTF-8 path"))?;
    let out = crate::tool::limited(
        b,
        std::path::Path::new("podman"),
        &["save", "--format", "oci-archive", "-o", at_s, id],
        &[],
        MOVE_LIMIT,
    )?;
    if out.status.success() {
        Ok(())
    } else {
        Err(villa::Error::io(format!(
            "podman save {id}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// `podman load` of the archive AT: the id of the image it loaded.
pub fn load(b2: &saman::Blocking, at: &std::path::Path) -> villa::Result<String> {
    let at_s = at
        .to_str()
        .ok_or_else(|| villa::Error::invalid("not a UTF-8 path"))?;
    let out = crate::tool::limited(
        b2,
        std::path::Path::new("podman"),
        &["load", "-q", "-i", at_s],
        &[],
        MOVE_LIMIT,
    )?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        return Err(villa::Error::io(format!(
            "podman load: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    // "Loaded image: sha256:<id>" for an archive without a name, else the name it loaded
    let last = text.split_whitespace().last().unwrap_or_default();
    let bare = last.strip_prefix("sha256:").unwrap_or(last);
    if bare.len() == 64 && bare.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(bare.to_string())
    } else {
        id_of(b2, last)
    }
}

/// The label of image ID (the artifact key it was built for), read from podman; none: it has none.
pub fn label_of(b: &saman::Blocking, id: &str) -> villa::Result<Option<String>> {
    let format = format!("{{{{ index .Config.Labels \"{}\" }}}}", super::LABEL);
    let out = crate::tool::limited(
        b,
        std::path::Path::new("podman"),
        &["image", "inspect", "--format", &format, id],
        &[],
        std::time::Duration::from_secs(60),
    )?;
    if !out.status.success() {
        return Err(villa::Error::not_found(format!(
            "podman image inspect {id}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!s.is_empty() && s != "<no value>").then_some(s))
}

/// The ID podman gives image REFERENCE (`podman image inspect`).
pub fn id_of(b: &saman::Blocking, reference: &str) -> villa::Result<String> {
    let out = crate::tool::limited(
        b,
        std::path::Path::new("podman"),
        &["image", "inspect", "--format", "{{.Id}}", reference],
        &[],
        std::time::Duration::from_secs(60),
    )?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && !id.is_empty() {
        Ok(id.strip_prefix("sha256:").unwrap_or(&id).to_string())
    } else {
        Err(villa::Error::not_found(format!(
            "podman image inspect {reference}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// The ID podman wrote to IIDFILE (`podman build --iidfile`), without its `sha256:`.
pub fn built_id(b: &saman::Blocking, iidfile: &std::path::Path) -> villa::Result<String> {
    let text = eitri::read_string(b, std::path::Path::new(&iidfile), eitri::SMALL_FILE)
        .map_err(|e| villa::Error::io(format!("{}: {e}", iidfile.display())))?;
    let id = text.trim();
    Ok(id.strip_prefix("sha256:").unwrap_or(id).to_string())
}

/// The `podman` arguments (without the program) of image artifact B's job, the one builder for a runner's `serve` and
/// the hub's own machine: a pull by digest (checked against the recipe's allow-list), or a build of the keyed files of
/// the tree SRC ([`stage_context`], under `DIR/keyed`; one image for each key, for every role), labelled with the key, the runner's package CACHE (made here) and its iidfile (`DIR/image.id`), with the network
/// only when RA allows `build-net`, and FROM (its base input's image ID here) as its base.
#[cfg(feature = "linux")]
pub fn job_argv(
    b2: &saman::Blocking,
    b: &forseti::ArtifactBuild,
    src: &std::path::Path,
    cache: &std::path::Path,
    dir: &std::path::Path,
    ra: &crate::linux::podman::RunnerArgs,
    from: Option<&str>,
) -> villa::Result<Vec<String>> {
    use crate::linux::podman::{self, BuildReq};
    let bad = |why: String| villa::Error::invalid(why);
    let i = b
        .image
        .as_ref()
        .ok_or_else(|| bad("an image artifact names its recipe".into()))?;
    let strings = |v: Vec<std::ffi::OsString>| -> villa::Result<Vec<String>> {
        v.into_iter()
            .map(|a| {
                a.into_string()
                    .map_err(|_| bad("a podman argument is not UTF-8".into()))
            })
            .collect()
    };
    match &i.digest {
        Some(d) => {
            let reference = format!("{}@{d}", i.repo);
            crate::sync::guard::check_pull(&reference, i.index.as_deref(), &i.allow)
                .map_err(|e| villa::Error::refused(e.to_string()))?;
            strings(podman::pull_argv(&reference).map_err(|r| bad(r.message))?)
        }
        None => {
            // the build sees the files its key names and no other: one image per key, for every role
            let staged = dir.join(STAGED);
            stage_context(b2, src, &i.containerfile, &staged)?;
            let context = staged.join(&i.context);
            eitri::fs::create_dir_all(b2, &context)
                .map_err(|e| villa::Error::io(format!("{}: {e}", context.display())))?;
            let req = BuildReq {
                key: b.key.clone(),
                containerfile: staged.join(&i.containerfile),
                context,
                cache: cache.to_path_buf(),
                iidfile: dir.join(IIDFILE),
                net: ra.allowed.contains(&podman::Feature::BuildNet),
                proxy: None,
                from: from.map(str::to_string),
            };
            eitri::fs::create_dir_all(b2, &req.cache)
                .map_err(|e| villa::Error::io(format!("{}: {e}", req.cache.display())))?;
            strings(podman::build_argv(&req, ra).map_err(|r| bad(r.message))?)
        }
    }
}

/// The file a tree build's image ID is written to, in its job's folder ([`job_argv`]).
pub const IIDFILE: &str = "image.id";

/// The platform digest of the image for OS and ARCH in INDEX (an OCI image index or a manifest list, as JSON): the
/// manifest's digest, never the index's own. None: no such platform, or the document is not an index.
pub fn platform_digest(index: &str, os: &str, arch: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(index).ok()?;
    v.get("manifests")?
        .as_array()?
        .iter()
        .find(|m| {
            m["platform"]["os"].as_str() == Some(os)
                && m["platform"]["architecture"].as_str() == Some(arch)
        })
        .and_then(|m| m["digest"].as_str())
        .filter(|d| digest_ok(d))
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    fn fixture() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "test/container/Containerfile.rust",
                "# base: dev base/dev.txt\nFROM base\nCOPY --chmod=0755 rust-packages.sh \\\n  nidhogg.sh /usr/local/bin/\nCOPY --from=builder /x /y\nADD https://example.org/a.tgz /opt/\nCOPY base/ /etc/base/\nRUN true\n",
            ),
            ("test/container/base/dev.txt", "base image one\n"),
            ("test/container/rust-packages.sh", "echo packages\n"),
            ("test/container/nidhogg.sh", "echo nidhogg\n"),
            ("test/container/base/a.cfg", "a\n"),
            ("test/container/base/z/b.cfg", "b\n"),
        ]
    }

    fn tree(files: &[(&str, &str)]) -> MapTree {
        MapTree(
            files
                .iter()
                .map(|(p, c)| (p.to_string(), c.as_bytes().to_vec()))
                .collect(),
        )
    }

    /// `image-tag.sh`'s output for FILES written under a temporary folder (the script is the repository's own).
    fn script_tag(b: &saman::Blocking, files: &[(&str, &str)]) -> String {
        let t = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let f = t.path().join(p);
            eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
            eitri::replace_file(b, std::path::Path::new(&f), AsRef::<[u8]>::as_ref(&c)).unwrap();
        }
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/container/image-tag.sh");
        let file = t.path().join("test/container/Containerfile.rust");
        let out = crate::tool::limited(
            b,
            Path::new("/bin/bash"),
            &[script.as_os_str(), file.as_os_str()],
            &[],
            Duration::from_secs(60),
        )
        .unwrap();
        assert!(
            out.status.success(),
            "image-tag.sh: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn the_hubs_tag_equals_image_tag_sh() {
        saman::entry(|b| {
            let files = fixture();
            let hub = image_tag(b, &tree(&files), "test/container/Containerfile.rust").unwrap();
            assert_eq!(hub.len(), 16);
            assert_eq!(hub, script_tag(b, &files));
            // and after edits to each kind of input: a copied file, a file in a copied folder, the base
            for (path, to) in [
                ("test/container/nidhogg.sh", "echo changed\n"),
                ("test/container/base/z/b.cfg", "B\n"),
                ("test/container/base/dev.txt", "base image two\n"),
            ] {
                let edited: Vec<(&str, &str)> = files
                    .iter()
                    .map(|(p, c)| (*p, if *p == path { to } else { *c }))
                    .collect();
                let hub2 =
                    image_tag(b, &tree(&edited), "test/container/Containerfile.rust").unwrap();
                assert_ne!(hub2, hub, "{path}");
                assert_eq!(hub2, script_tag(b, &edited), "{path}");
            }
        })
        .unwrap();
    }

    #[test]
    fn a_source_the_tree_lacks_is_an_error_never_a_partial_tag() {
        saman::entry(|b| {
            let mut files = fixture();
            files.retain(|(p, _)| *p != "test/container/nidhogg.sh");
            let e = image_tag(b, &tree(&files), "test/container/Containerfile.rust")
                .unwrap_err()
                .message()
                .to_string();
            assert!(e.contains("nidhogg.sh"), "{e}");
        })
        .unwrap();
    }

    #[test]
    fn a_mise_toml_change_changes_the_image_key() {
        saman::entry(|b2| {
            let e = ImageEntry {
                name: "dev".into(),
                registry_repo: "registry.example/drgnx-ci".into(),
                tag_inputs: vec![".github/ci/mise.toml".into()],
                containerfile: "test/container/Containerfile.rust".into(),
                context: "test/container".into(),
            };
            let tag = image_tag(b2, &tree(&fixture()), &e.containerfile).unwrap();
            let sha = |c: &str| sha_hex(c.as_bytes());
            let inputs = |c: &str| vec![(".github/ci/mise.toml".to_string(), sha(c))];
            let a = image_key(&e, &tag, &inputs("[tools]\nzig = \"0.15\"\n"));
            let b = image_key(&e, &tag, &inputs("[tools]\nzig = \"0.16\"\n"));
            assert_ne!(a, b);
            assert_eq!(a, image_key(&e, &tag, &inputs("[tools]\nzig = \"0.15\"\n")));
            assert_eq!(a.0.len(), 64);
            // the tag and the repository are in it too
            assert_ne!(
                a,
                image_key(&e, "0123456789abcdef", &inputs("[tools]\nzig = \"0.15\"\n"))
            );
            let other = ImageEntry {
                registry_repo: "registry.example/other".into(),
                ..e
            };
            assert_ne!(
                a,
                image_key(&other, &tag, &inputs("[tools]\nzig = \"0.15\"\n"))
            );
        })
        .unwrap();
    }

    #[test]
    fn the_registry_is_asked_for_this_trees_tag_only() {
        // [D] pure: the plan is a pull only for a platform digest the registry gave for this key's own tag
        let key = ArtifactKey("1".repeat(64));
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(
            plan_image(&key, Some(d.clone())),
            ImagePlan::Pull { digest: d }
        );
        assert_eq!(plan_image(&key, None), ImagePlan::Build);
        // a reference that is not a platform digest is no pull
        assert_eq!(plan_image(&key, Some("latest".into())), ImagePlan::Build);
        assert_eq!(
            plan_image(&key, Some("sha256:abc".into())),
            ImagePlan::Build
        );
    }

    #[test]
    fn the_identity_is_the_platform_digest_not_the_index() {
        let amd = format!("sha256:{}", "1".repeat(64));
        let arm = format!("sha256:{}", "2".repeat(64));
        let index = format!(
            r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[
              {{"digest":"{arm}","platform":{{"architecture":"arm64","os":"linux"}}}},
              {{"digest":"{amd}","platform":{{"architecture":"amd64","os":"linux"}}}}]}}"#
        );
        assert_eq!(platform_digest(&index, "linux", "amd64"), Some(amd));
        assert_eq!(platform_digest(&index, "linux", "arm64"), Some(arm));
        assert_eq!(platform_digest(&index, "linux", "riscv64"), None);
        // a single manifest has no `manifests`: its digest is what the registry gave, not read here
        assert_eq!(platform_digest(r#"{"layers":[]}"#, "linux", "amd64"), None);
        assert_eq!(platform_digest("not json", "linux", "amd64"), None);
    }

    const CONTAINERFILE: &str = "test/container/Containerfile.rust";

    /// FIXTURE written under a new folder, and files the key does not name beside them.
    fn synced(b: &saman::Blocking, t: &Path) {
        for (p, c) in fixture().into_iter().chain([
            ("test/container/notes.txt", "not copied\n"),
            ("crates/big/src/lib.rs", "// the rest of the tree\n"),
            ("README.md", "readme\n"),
        ]) {
            let f = t.join(p);
            eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
            eitri::replace_file(b, Path::new(&f), AsRef::<[u8]>::as_ref(&c)).unwrap();
        }
    }

    // [D] pure
    #[test]
    fn the_keyed_files_are_what_the_tag_rule_reads_and_no_other() {
        saman::entry(|b| {
            let mut files = fixture();
            files.push(("test/container/notes.txt", "not copied\n"));
            files.push(("README.md", "readme\n"));
            let got = keyed_files(b, &tree(&files), CONTAINERFILE).unwrap();
            assert_eq!(
                got,
                [
                    "test/container/Containerfile.rust",
                    "test/container/base/a.cfg",
                    "test/container/base/dev.txt",
                    "test/container/base/z/b.cfg",
                    "test/container/nidhogg.sh",
                    "test/container/rust-packages.sh",
                ]
            );
            // a source the tree lacks is an error, as for the tag
            files.retain(|(p, _)| *p != "test/container/nidhogg.sh");
            assert!(keyed_files(b, &tree(&files), CONTAINERFILE).is_err());
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn the_staged_context_holds_the_keyed_files_and_nothing_else() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let src = t.path().join("tree");
            synced(b, &src);
            let dest = t.path().join("job").join(STAGED);
            // a leftover of an earlier attempt is gone
            eitri::fs::create_dir_all(b, &dest).unwrap();
            eitri::replace_file(b, &dest.join("old"), b"old").unwrap();
            stage_context(b, &src, CONTAINERFILE, &dest).unwrap();
            let staged = DirTree::read(b, &dest).unwrap();
            let want: Vec<String> =
                keyed_files(b, &DirTree::read(b, &src).unwrap(), CONTAINERFILE).unwrap();
            assert_eq!(want.len(), 6);
            assert_eq!(staged.files_under("."), want);
            assert_eq!(
                eitri::fs::read_to_string(b, dest.join("test/container/nidhogg.sh")).unwrap(),
                "echo nidhogg\n"
            );
        })
        .unwrap();
    }

    // [D] pure (two trees with one key build one image: the context is the key's files, not the tree)
    #[test]
    fn two_trees_that_differ_outside_the_key_stage_one_context() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (one, two) = (t.path().join("one"), t.path().join("two"));
            synced(b, &one);
            synced(b, &two);
            eitri::replace_file(b, &two.join("README.md"), b"another branch\n").unwrap();
            eitri::replace_file(b, &two.join("test/container/notes.txt"), b"edited\n").unwrap();
            let (a, c) = (t.path().join("a"), t.path().join("c"));
            stage_context(b, &one, CONTAINERFILE, &a).unwrap();
            stage_context(b, &two, CONTAINERFILE, &c).unwrap();
            let (da, dc) = (DirTree::read(b, &a).unwrap(), DirTree::read(b, &c).unwrap());
            let files = da.files_under(".");
            assert_eq!(files, dc.files_under("."));
            assert!(!files.is_empty());
            for f in files {
                assert_eq!(da.sha256(b, &f), dc.sha256(b, &f), "{f}");
            }
        })
        .unwrap();
    }

    // [D] pure
    #[cfg(feature = "linux")]
    #[test]
    fn a_build_job_builds_from_the_staged_context_not_the_tree() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (src, dir, cache) = (
                t.path().join("tree"),
                t.path().join("job"),
                t.path().join("c"),
            );
            synced(b, &src);
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let build = forseti::ArtifactBuild {
                kind: "image".into(),
                key: ArtifactKey("a".repeat(64)),
                name: "ci".into(),
                steps: vec![],
                keep: None,
                image: Some(forseti::ImageBuild {
                    containerfile: CONTAINERFILE.into(),
                    context: "test/container".into(),
                    repo: "registry.example/ci".into(),
                    digest: None,
                    index: None,
                    allow: vec![],
                }),
            };
            let ra = crate::linux::podman::RunnerArgs::local("abcd1234");
            let argv = job_argv(b, &build, &src, &cache, &dir, &ra, None).unwrap();
            let n = argv.len();
            let staged = dir.join(STAGED);
            assert_eq!(argv[n - 3], "-f");
            assert_eq!(
                argv[n - 2],
                staged.join(CONTAINERFILE).to_string_lossy().as_ref()
            );
            assert_eq!(
                argv[n - 1],
                staged.join("test/container").to_string_lossy().as_ref()
            );
            assert!(eitri::fs::present(
                b,
                staged.join("test/container/nidhogg.sh")
            ));
            assert!(!eitri::fs::present(b, staged.join("README.md")));
        })
        .unwrap();
    }
}
