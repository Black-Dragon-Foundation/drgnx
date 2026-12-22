//! Where a job pack comes from, and what its entries' artifact keys cover (the hub's side of `vordr::jobs`).
//!
//! - **Discovery.** An author's run reads `.drgnx/jobs.toml` from the frozen tree (the user's work as it is); a gate
//!   reads it from the base commit, so a branch cannot loosen its own gate. Then the user's overlay (the project
//!   setting `jobs-overlay`, a folder with its own `jobs.toml`) is merged over it: an overlay entry adds or replaces.
//! - **The overlay stays home.** A job whose entry comes from the overlay reads files that exist only on the user's
//!   machine: it places only on a `mine` runner ([`overlay_entry`], `Placement::pack_overlay`), and those files are
//!   never mirrored to a cloud or shared runner.
//! - **Keys.** [`key_inputs`] assembles an entry's [`forseti::KeyInputs`] from the frozen tree's listing, the resolved
//!   entry, its toolchain digest, the keys it uses and the overlay's recipe files.

use std::collections::{BTreeMap, BTreeSet};

use forseti::{ArtifactKey, Canon, KeyInputs, Role};
use sleipnir::proto::ManifestEntry;
use vordr::jobs::{self, JobPack};

/// Where the texts of a pack are read from: the frozen tree, the base commit and the overlay folder.
pub trait Source {
    /// `.drgnx/jobs.toml` of the frozen tree (the author's), or none when the tree has none.
    fn tree(&self, b: &saman::Blocking) -> villa::Result<Option<String>>;
    /// The same file at the gate's base commit.
    fn base(&self, b: &saman::Blocking) -> villa::Result<Option<String>>;
    /// The overlay folder's `jobs.toml`, or none when the project has no `jobs-overlay`.
    fn overlay(&self, b: &saman::Blocking) -> villa::Result<Option<String>>;
    /// The project's own presets, `(name, text)` for every `.drgnx/presets/NAME.toml`: the frozen tree's for an author,
    /// the base commit's for a gate (as the pack itself is read), sorted by name.
    fn presets(&self, role: Role) -> villa::Result<Vec<(String, String)>>;
}

/// The pack a job of ROLE runs under, and the names of the entries that came from the overlay.
#[derive(Clone, Debug)]
pub struct Found {
    pub pack: JobPack,
    pub from_overlay: BTreeSet<String>,
    /// An author's pack: the base commit's [`net_hash`] of each entry that has `hosts`, by name; a gate's is empty (its
    /// pack is the base's). An author's networked entry that the base has not, or has changed, waits for the user.
    pub base_net: BTreeMap<String, String>,
}

/// The identity of a networked entry NAME of PACK: the full SHA-256 (64 hex digits) of its resolved form (command or
/// steps, `env`, toolchain, `hosts`, and the rest of what it says). None for an entry with no `hosts`.
pub fn net_hash(pack: &JobPack, name: &str) -> Option<String> {
    if pack.entry(name)?.hosts.is_empty() {
        return None;
    }
    let canon = pack.resolve(name).ok()?;
    Some(super::unitcache::entry_hash(&canon))
}

/// The pack for ROLE from SRC: none when the repo has no pack file (and no overlay).
pub fn discover(b: &saman::Blocking, role: Role, src: &dyn Source) -> villa::Result<Option<Found>> {
    let text = match role {
        Role::Author => src.tree(b)?,
        Role::Gate => src.base(b)?,
    };
    let repo = text.map(|t| load(&t, jobs::FILE)).transpose()?;
    let overlay = src
        .overlay(b)?
        .map(|t| load(&t, "jobs-overlay/jobs.toml"))
        .transpose()?;
    let found = match (repo, overlay) {
        (None, None) => None,
        (Some(pack), None) => Some(Found {
            pack,
            from_overlay: BTreeSet::new(),
            base_net: BTreeMap::new(),
        }),
        (repo, Some(o)) => {
            let mut from_overlay: BTreeSet<String> = o
                .stages
                .iter()
                .chain(&o.artifacts)
                .map(|e| e.name.clone())
                .collect();
            let pack = match repo {
                Some(r) => jobs::merge_overlay(r, o),
                None => o,
            };
            from_overlay.retain(|n| pack.entry(n).is_some());
            Some(Found {
                pack,
                from_overlay,
                base_net: BTreeMap::new(),
            })
        }
    };
    let Some(mut found) = found else {
        return Ok(None);
    };
    // an author's networked entries are compared with the base's: a base that cannot be read has none, so an author's
    // networked entry then waits for the user (it fails closed)
    if role == Role::Author
        && let Some(gate) = discover(b, Role::Gate, src).ok().flatten()
    {
        for e in found.pack.stages.iter().chain(&found.pack.artifacts) {
            if let Some(h) = net_hash(&gate.pack, &e.name) {
                found.base_net.insert(e.name.clone(), h);
            }
        }
    }
    for (name, text) in src.presets(role)? {
        let file = format!(".drgnx/presets/{name}.toml");
        let preset = vordr::preset::parse(&text, &file, &name).map_err(|errs| {
            villa::Error::invalid(
                errs.iter()
                    .map(|e| format!("{}:{}: {}", e.file, e.line, e.msg))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        found.pack.presets.push(preset);
    }
    Ok(Some(found))
}

fn load(text: &str, file: &str) -> villa::Result<JobPack> {
    jobs::load(text, file).map_err(|errs| {
        villa::Error::invalid(
            errs.iter()
                .map(|e| format!("{}:{}: {}", e.file, e.line, e.msg))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })
}

/// Whether the entry NAME reads overlay files: it came from the overlay, or it uses an artifact that did.
pub fn overlay_entry(found: &Found, name: &str) -> bool {
    if found.from_overlay.contains(name) {
        return true;
    }
    found.pack.entry(name).is_some_and(|e| {
        e.uses
            .iter()
            .any(|u| found.from_overlay.contains(&u.artifact))
    })
}

/// The files of LISTING (`(path, blob id)`) that match any of the entry's `inputs` globs and none of its
/// `key-ignore` globs: what the key covers of the tree.
pub fn blobs_matching(
    listing: &[(String, String)],
    inputs: &[String],
    ignore: &[String],
) -> Vec<(String, String)> {
    listing
        .iter()
        .filter(|(p, _)| inputs.iter().any(|g| forseti::artifact::glob_match(g, p)))
        .filter(|(p, _)| !ignore.iter().any(|g| forseti::artifact::glob_match(g, p)))
        .cloned()
        .collect()
}

/// The lock files (globs) that fix the content of the locked fetch NAME: its preset's `[fetch.list]` files. None: NAME is
/// the resolving fetch (it reads the manifests), or its preset has no list, so its pins are its key as they are.
fn locked_list_files(found: &Found, name: &str) -> Option<Vec<String>> {
    let preset = found.pack.entry(name)?.preset.as_deref()?;
    if vordr::is_resolving_fetch(name, preset) {
        return None;
    }
    vordr::preset::builtin(preset)?.fetch?.list.map(|l| l.files)
}

/// The key inputs of the entry NAME of FOUND: its tree files from LISTING, its resolved form, TOOLCHAIN's digest, the
/// keys of the artifacts it USED, and the pack overlay files it reads (OVERLAY: the frozen manifest of the folder). A
/// fetch's tree files are its `pins` and `config` (a gate's, BASE given: the base's listing) and the paths of its `tree`
/// (the paths, never their blobs).
pub fn key_inputs(
    found: &Found,
    name: &str,
    listing: &[(String, String)],
    base: Option<&[(String, String)]>,
    toolchain: &str,
    used: Vec<ArtifactKey>,
    overlay: &[ManifestEntry],
) -> villa::Result<KeyInputs> {
    let entry = found.pack.entry(name).ok_or_else(|| {
        villa::Error::not_found(format!("the pack has no stage or artifact `{name}`"))
    })?;
    let recipe_files = if overlay_entry(found, name) {
        overlay
            .iter()
            .filter_map(|m| match m {
                ManifestEntry::File { path, sha256, .. } => Some((
                    String::from_utf8_lossy(path).into_owned(),
                    sha256
                        .0
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                )),
                ManifestEntry::Deleted { .. } => None,
            })
            .collect()
    } else {
        vec![]
    };
    let blobs = if entry.kind.as_deref() == Some("fetch") {
        // a fetch's tree is its pins and its config, and the paths of its `tree` (never their contents); a gate's config
        // is the base's
        let mut v = blobs_matching(listing, &entry.pins, &[]);
        // a locked fetch's content is its lock files' (a `--locked` fetch with a stale lock fails): its key holds those and
        // not the manifests, which only the resolving fetch reads (proof ipf9: a feature line in one crate's `Cargo.toml`
        // fetched the same 40,934 files again)
        if let Some(files) = locked_list_files(found, name) {
            v.retain(|(p, _)| files.iter().any(|g| forseti::artifact::glob_match(g, p)));
        }
        v.extend(blobs_matching(base.unwrap_or(listing), &entry.config, &[]));
        v.extend(
            blobs_matching(listing, &entry.tree, &[])
                .into_iter()
                .map(|(p, _)| (p, String::new())),
        );
        v.sort();
        v.dedup();
        v
    } else {
        blobs_matching(listing, &entry.inputs, &entry.key_ignore)
    };
    Ok(KeyInputs {
        entry: found.pack.resolve(name)?,
        // a fetch that says `key-toolchain = false`: its image cannot change the data it gets, so a new image keeps its key
        toolchain: match entry.raw.get("key-toolchain") {
            Some(forseti::Canon::Bool(false)) => String::new(),
            _ => toolchain.to_string(),
        },
        blobs,
        overlay: vec![],
        used,
        inputs: vec![],
        recipe_files,
        period: 0,
    })
}

/// Adds the closure of the entry NAME to KI's blobs: for each external package that its `closure` reaches in the preset's
/// lock (read through TEXT_OF, the tree's file by path), one `(closure:NAME VERSION, source checksum)`. An entry with no
/// `closure` keeps KI. A lock change outside the closure then keeps the key.
pub fn add_closure(
    ki: &mut KeyInputs,
    found: &Found,
    name: &str,
    text_of: &dyn Fn(&str) -> Option<String>,
) -> villa::Result<()> {
    let entry = found.pack.entry(name).ok_or_else(|| {
        villa::Error::not_found(format!("the pack has no stage or artifact `{name}`"))
    })?;
    if entry.closure.is_empty() {
        return Ok(());
    }
    let decl = entry
        .preset
        .as_deref()
        .and_then(vordr::preset::builtin)
        .and_then(|p| p.fetch)
        .and_then(|f| f.closure)
        .ok_or_else(|| {
            villa::Error::invalid(format!(
                "`{name}` names a `closure`, and its preset has no `[fetch.closure]`"
            ))
        })?;
    let lock = text_of(&decl.file).ok_or_else(|| {
        villa::Error::not_found(format!(
            "the closure of `{name}` reads `{}`, which the tree does not have",
            decl.file
        ))
    })?;
    ki.blobs
        .extend(vordr::closure::key_pairs(&lock, &decl, &entry.closure)?);
    ki.blobs.sort();
    ki.blobs.dedup();
    Ok(())
}

/// The download list of the fetch entry NAME: its preset's `[fetch.list]` read over the lock files of the frozen tree
/// (LISTING: `(path, blob id)` of its files; TEXT_OF reads one by path), the lines of `vordr::list::list_text`. None: the
/// entry's preset has no `[fetch.list]`, so the fetch is its pins and its steps as before.
pub fn list_for(
    found: &Found,
    name: &str,
    listing: &[(String, String)],
    text_of: &dyn Fn(&str) -> Option<String>,
) -> villa::Result<Option<String>> {
    let Some(entry) = found.pack.entry(name) else {
        return Ok(None);
    };
    let Some(preset) = entry.preset.as_deref() else {
        return Ok(None);
    };
    // the resolving fetch writes the lock: no list made from the lock is its
    if vordr::is_resolving_fetch(name, preset) {
        return Ok(None);
    }
    let Some(decl) = vordr::preset::builtin(preset)
        .and_then(|p| p.fetch)
        .and_then(|f| f.list)
    else {
        return Ok(None);
    };
    let mut paths: Vec<&str> = listing
        .iter()
        .map(|(p, _)| p.as_str())
        .filter(|p| {
            decl.files
                .iter()
                .any(|g| forseti::artifact::glob_match(g, p))
        })
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let mut locks = Vec::with_capacity(paths.len());
    for p in paths {
        let text = text_of(p).ok_or_else(|| {
            villa::Error::not_found(format!(
                "the download list of `{name}` reads `{p}`, which the tree does not have"
            ))
        })?;
        locks.push((p.to_string(), text));
    }
    if locks.is_empty() {
        return Err(villa::Error::not_found(format!(
            "the download list of `{name}` reads {:?}, and the tree has none of them",
            decl.files
        )));
    }
    vordr::list::list_text(&locks, &decl).map(Some)
}

/// The build of the artifact E as a view of a pool folder (`outputs-mode = "scratch"`): D, the build job's derived facts,
/// names the share and the mode, and the output folders that the stage producing the share (the first stage of the share
/// that keeps its folder) declares in its preset, so the runner lends the build the folder that stage left. An artifact that
/// is no scratch, or a share that no stage keeps, gets no folder: the build is cold. BUILD goes back as it came.
pub fn view_of(
    found: &Found,
    e: &jobs::Entry,
    d: &mut forseti::Derived,
    build: forseti::ArtifactBuild,
    (words, role): (&[super::check::Word], Role),
) -> villa::Result<forseti::ArtifactBuild> {
    if e.outputs_mode != forseti::OutputsMode::Scratch {
        return Ok(build);
    }
    d.outputs_share = e.outputs_share.clone();
    d.outputs_mode = e.outputs_mode;
    let producer = found.pack.stages.iter().find(|s| {
        s.outputs_share == e.outputs_share && s.outputs_mode == forseti::OutputsMode::Keep
    });
    if let Some(p) = producer {
        let canon = found.pack.resolve(&p.name)?;
        // the producer's scope is the artifact's: the share is salted by the one function that salts the producer's
        d.outputs_share =
            super::scope::share(&e.outputs_share, &super::scope::of(&canon, words, role));
        if p.preset.is_some() {
            d.outputs = vordr::preset::resolve(&found.pack, p, canon)?
                .preset
                .outputs;
        }
    }
    Ok(build)
}

/// The keys of the artifacts that the entry NAME used (KEYS, in the order of its `uses`) that its key holds: a use with
/// `key = false` is left out (the artifact must be there to run, but its key is not an input).
pub fn keyed_uses(
    found: &Found,
    name: &str,
    keys: Vec<ArtifactKey>,
) -> villa::Result<Vec<ArtifactKey>> {
    let entry = found.pack.entry(name).ok_or_else(|| {
        villa::Error::not_found(format!("the pack has no stage or artifact `{name}`"))
    })?;
    Ok(keys
        .into_iter()
        .zip(&entry.uses)
        .filter(|(_, u)| u.keyed)
        .map(|(k, _)| k)
        .collect())
}

/// What the runner is told of the stage's output keys (`units-ask`): the stage's `build` argv, the preset's `executables`
/// command, the variable of the view hook for the architecture ARCH, and the arguments of a test listing. None for a stage
/// whose keys are declared or whose preset has no `[unit-keys]` ([`output_cfg`] refuses that one).
pub fn output_spec(
    canon: &Canon,
    preset: Option<&vordr::preset::Preset>,
    arch: &str,
) -> Option<sleipnir::proto::OutputSpec> {
    if !matches!(canon.get("keys"), Some(Canon::Str(k)) if k == "output") {
        return None;
    }
    let keys = preset.and_then(|p| p.unit_keys.as_ref())?;
    let build = match canon.get("build") {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    };
    let vordr::preset::ViewHook::Env(by_arch) = &keys.view_hook;
    Some(sleipnir::proto::OutputSpec {
        build,
        executables: keys.executables.clone(),
        view_hook_env: by_arch.get(arch).cloned(),
        view_skip_args: keys.view_skip_args.clone(),
    })
}

/// The output cfg of the stage whose resolved entry is CANON (`keys = "output"`) with PRESET: the facts it names, its stage
/// files (the preset's, and each word of its `build` and `run`: a word that names no tree file matches nothing), and
/// the view keys `view-extra`, `view-extra-all` and `view-git`. None for a stage whose keys are declared.
pub fn output_cfg(
    canon: &Canon,
    preset: Option<&vordr::preset::Preset>,
) -> villa::Result<Option<forseti::unitkey::OutputCfg>> {
    use forseti::unitkey::{OutputCfg, ViewPath};
    if !matches!(canon.get("keys"), Some(Canon::Str(k)) if k == "output") {
        return Ok(None);
    }
    let Some(keys) = preset.and_then(|p| p.unit_keys.as_ref()) else {
        return Err(villa::Error::invalid(
            "a stage with `keys = \"output\"` needs a preset with a `[unit-keys]` table",
        ));
    };
    fn words(c: &Canon, out: &mut Vec<String>) {
        match c {
            Canon::Str(s) => out.push(s.clone()),
            Canon::List(l) => l.iter().for_each(|x| words(x, out)),
            _ => {}
        }
    }
    let list = |key: &str| {
        let mut out = vec![];
        if let Some(c) = canon.get(key) {
            words(c, &mut out);
        }
        out
    };
    let path = |s: &str| match s.strip_prefix("out:") {
        Some(o) => ViewPath::Output(o.to_string()),
        None => ViewPath::Tree(s.to_string()),
    };
    let mut facts: Vec<forseti::recorded::Fact> = list("facts")
        .iter()
        .filter_map(|w| forseti::recorded::Fact::from_word(w))
        .collect();
    facts.sort();
    facts.dedup();
    let mut stage_files: Vec<String> = vec![];
    for f in keys
        .stage_files
        .iter()
        .cloned()
        .chain(list("build"))
        .chain(list("run"))
    {
        if !stage_files.contains(&f) {
            stage_files.push(f);
        }
    }
    let mut extra: Vec<(String, Vec<ViewPath>)> = match canon.get("view-extra") {
        None => vec![],
        Some(Canon::Plist(kv)) => kv
            .iter()
            .map(|(unit, v)| {
                let mut ws = vec![];
                words(v, &mut ws);
                (unit.clone(), ws.iter().map(|w| path(w)).collect())
            })
            .collect(),
        Some(_) => {
            return Err(villa::Error::invalid(
                "`view-extra` is a table of lists: { UNIT = [\"path\", \"out:path\"] }",
            ));
        }
    };
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Some(OutputCfg {
        facts,
        stage_files,
        extra_all: list("view-extra-all").iter().map(|w| path(w)).collect(),
        extra,
        git: list("view-git"),
    }))
}

/// The programs of a build as the preset's `executables` command printed them: `UNIT<TAB>KIND<TAB>PATH` a line (KIND
/// `test`, `bin` or `out`). A line that does not read refuses the whole listing, so no unit is keyed from half of it.
pub fn read_programs(
    text: &str,
) -> Result<Vec<(String, forseti::unitkey::ProgramKind, String)>, forseti::unitkey::Unkeyed> {
    use forseti::unitkey::{ProgramKind, Unkeyed};
    let mut out = vec![];
    for line in text.lines().filter(|l| !l.is_empty()) {
        let bad = || Unkeyed::ProgramsUnknown(line.to_string());
        let mut f = line.split('\t');
        let (Some(unit), Some(kind), Some(path), None) = (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(bad());
        };
        let kind = match kind {
            "test" => ProgramKind::Test,
            "bin" => ProgramKind::Bin,
            "out" => ProgramKind::Out,
            _ => return Err(bad()),
        };
        if unit.is_empty() || path.is_empty() {
            return Err(bad());
        }
        out.push((unit.to_string(), kind, path.to_string()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn pack(extra: &str) -> String {
        format!(
            r#"jobs = 1
project = "p"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[artifact]]
name = "build"
kind = "command"
toolchain = "gcc"
inputs = ["src/**"]
steps = [["make"]]
keep = {{ from = "{{build}}", paths = ["out"] }}
{extra}
"#
        )
    }

    struct Fixed {
        tree: Option<String>,
        base: Option<String>,
        overlay: Option<String>,
    }

    impl Source for Fixed {
        fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.tree.clone())
        }
        fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.base.clone())
        }
        fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.overlay.clone())
        }
        fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
            Ok(vec![])
        }
    }

    /// A source whose presets are given: the tree's (an author's) and the base's (a gate's).
    struct WithPresets {
        pack: Fixed,
        tree: Vec<(String, String)>,
        base: Vec<(String, String)>,
    }

    impl Source for WithPresets {
        fn tree(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            self.pack.tree(b)
        }
        fn base(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            self.pack.base(b)
        }
        fn overlay(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            self.pack.overlay(b)
        }
        fn presets(&self, role: Role) -> villa::Result<Vec<(String, String)>> {
            Ok(match role {
                Role::Author => self.tree.clone(),
                Role::Gate => self.base.clone(),
            })
        }
    }

    fn preset(env: &str) -> String {
        format!("[env]\nTOOL_MODE = \"{env}\"\n[results]\nparser = \"exit\"\n")
    }

    fn with_preset_pack(stage_preset: &str) -> Fixed {
        Fixed {
            tree: Some(format!(
                "jobs = 1\nproject = \"p\"\n\n[[stage]]\nname = \"unit\"\npreset = \"{stage_preset}\"\nrun = [\"t\"]\n"
            )),
            base: None,
            overlay: None,
        }
    }

    // [D] pure: an author reads the tree's pack, a gate the base's, so a branch cannot loosen its own gate
    #[test]
    fn a_gate_reads_the_pack_from_the_base() {
        saman::entry(|b| {
            let src = Fixed {
                tree: Some(pack("")),
                base: Some(pack("").replace("[\"make\"]", "[\"make\", \"-j1\"]")),
                overlay: None,
            };
            let cmd = |f: Found| format!("{:?}", f.pack.resolve("build").unwrap());
            let author = cmd(discover(b, Role::Author, &src).unwrap().unwrap());
            let gate = cmd(discover(b, Role::Gate, &src).unwrap().unwrap());
            assert!(
                author.contains("make") && !author.contains("-j1"),
                "{author}"
            );
            assert!(gate.contains("-j1"), "{gate}");
            // a base without a pack file: a gate has none, an author still has its tree's
            let src = Fixed { base: None, ..src };
            assert!(discover(b, Role::Gate, &src).unwrap().is_none());
            assert!(discover(b, Role::Author, &src).unwrap().is_some());
        })
        .unwrap();
    }

    // [D] pure: the overlay's entries are marked, and a job of one (or one that uses one) stays on `mine` runners
    #[test]
    fn an_overlay_job_never_places_on_my_cloud_or_shared() {
        saman::entry(|b| {
            let overlay = format!(
                r#"jobs = 1
project = "p"

[[artifact]]
name = "local-build"
kind = "command"
toolchain = "gcc"
inputs = ["src/**"]
steps = [["make", "local"]]
keep = {{ from = "{{build}}", paths = ["out"] }}

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"
"#
            );
            let src = Fixed {
                tree: Some(pack("")),
                base: None,
                overlay: Some(overlay),
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            assert!(overlay_entry(&found, "local-build"));
            assert!(
                !overlay_entry(&found, "build"),
                "a repo entry stays placeable"
            );
        })
        .unwrap();
    }

    // [D] pure: a file's path and content (the sha256) of the overlay change the key of an entry that reads it
    #[test]
    fn overlay_files_enter_the_key() {
        saman::entry(|b| {
            let src = Fixed {
                tree: None,
                base: None,
                overlay: Some(pack("")),
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            let file = |sha: u8| {
                vec![ManifestEntry::File {
                    path: b"recipe.sh".to_vec(),
                    mode: 0o644,
                    sha256: sleipnir::proto::Sha256([sha; 32]),
                    size: 1,
                }]
            };
            let key = |o: &[ManifestEntry]| {
                forseti::artifact_key(
                    &key_inputs(&found, "build", &[], None, "d", vec![], o).unwrap(),
                )
            };
            assert_ne!(key(&file(1)), key(&file(2)));
            assert_ne!(key(&file(1)), key(&[]));
        })
        .unwrap();
    }

    /// A pack with the fetch artifact `pull`: pins, a tree path and a config file.
    fn fetch_pack() -> String {
        format!(
            r#"jobs = 1
project = "p"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[artifact]]
name = "pull"
kind = "fetch"
toolchain = "gcc"
hosts = ["crates.io:443"]
pins = ["Cargo.lock"]
tree = ["src/lib.rs"]
config = [".cargo/config.toml"]
steps = [["get"]]
"#
        )
    }

    fn fetch_key(
        b2: &saman::Blocking,
        listing: &[(&str, &str)],
        base: Option<&[(&str, &str)]>,
    ) -> forseti::ArtifactKey {
        let own = |l: &[(&str, &str)]| -> Vec<(String, String)> {
            l.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let src = Fixed {
            tree: Some(fetch_pack()),
            base: None,
            overlay: None,
        };
        let found = discover(b2, Role::Author, &src).unwrap().unwrap();
        let base = base.map(own);
        forseti::artifact_key(
            &key_inputs(
                &found,
                "pull",
                &own(listing),
                base.as_deref(),
                "d",
                vec![],
                &[],
            )
            .unwrap(),
        )
    }

    // [D] pure: an edit under a `tree` path keeps a fetch's key (the paths are in it, never the contents), and an edit
    // of a pin or of a `config` file changes it
    #[test]
    fn an_edit_under_a_tree_path_keeps_the_fetch_key() {
        saman::entry(|b| {
            let files = |lib: &'static str, lock: &'static str, cfg: &'static str| {
                vec![
                    ("src/lib.rs", lib),
                    ("Cargo.lock", lock),
                    (".cargo/config.toml", cfg),
                    ("README.md", "r"),
                ]
            };
            let base = fetch_key(b, &files("l1", "k1", "c1"), None);
            assert_eq!(base, fetch_key(b, &files("l2", "k1", "c1"), None));
            assert_ne!(base, fetch_key(b, &files("l1", "k2", "c1"), None));
            assert_ne!(base, fetch_key(b, &files("l1", "k1", "c2"), None));
            let mut no_lib = files("l1", "k1", "c1");
            no_lib.remove(0);
            assert_ne!(base, fetch_key(b, &no_lib, None), "the path is in the key");
        })
        .unwrap();
    }

    // [D] pure (the user, 2026-12-14: the advisory data was fetched 6 times in a day because its key held the image): a
    // fetch with `key-toolchain = false` keeps its key when the toolchain's image changes; one without the field, and a
    // command artifact, change theirs
    #[test]
    fn a_fetch_that_says_its_image_cannot_change_the_data_keeps_its_key_over_a_new_image() {
        saman::entry(|b| {
            let key = |pack: String, name: &str, image: &str| {
                let src = Fixed {
                    tree: Some(pack),
                    base: None,
                    overlay: None,
                };
                let found = discover(b, Role::Author, &src).unwrap().unwrap();
                forseti::artifact_key(
                    &key_inputs(&found, name, &[], None, image, vec![], &[]).unwrap(),
                )
            };
            let with = fetch_pack().replace("steps =", "key-toolchain = false\nsteps =");
            assert_eq!(key(with.clone(), "pull", "d1"), key(with, "pull", "d2"));
            assert_ne!(
                key(fetch_pack(), "pull", "d1"),
                key(fetch_pack(), "pull", "d2")
            );
            assert_ne!(key(pack(""), "build", "d1"), key(pack(""), "build", "d2"));
        })
        .unwrap();
    }

    // [D] pure: a gate's fetch key reads `config` from the base: the branch's own change of it is not in the key
    #[test]
    fn a_gates_fetch_key_reads_the_base_config() {
        saman::entry(|b| {
            let branch = [("Cargo.lock", "k"), (".cargo/config.toml", "c-branch")];
            let base = [("Cargo.lock", "k0"), (".cargo/config.toml", "c-base")];
            let as_author = [("Cargo.lock", "k"), (".cargo/config.toml", "c-base")];
            assert_eq!(
                fetch_key(b, &branch, Some(&base)),
                fetch_key(b, &as_author, None),
                "the pins are the branch's, the config is the base's"
            );
            assert_ne!(
                fetch_key(b, &branch, Some(&base)),
                fetch_key(
                    b,
                    &[("Cargo.lock", "k9"), (".cargo/config.toml", "c-base")],
                    None
                ),
                "a pin is in the key"
            );
            let lacking = [("Cargo.lock", "k0")];
            let no_config = [("Cargo.lock", "k")];
            assert_eq!(
                fetch_key(b, &branch, Some(&lacking)),
                fetch_key(b, &no_config, None)
            );
        })
        .unwrap();
    }

    // [D] pure: the entry's inputs pick the tree's files; key-ignore drops some
    #[test]
    fn blobs_follow_inputs_and_key_ignore() {
        let listing: Vec<(String, String)> =
            [("src/a.c", "1"), ("src/a.md", "2"), ("doc/x.md", "3")]
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
        let got = blobs_matching(&listing, &["src/**".into()], &["**/*.md".into()]);
        assert_eq!(got, vec![("src/a.c".to_string(), "1".to_string())]);
    }

    // [D] pure: the hub's parser list equals the executor's, so a pack the hub accepts is one a runner can read
    #[test]
    fn the_pack_parsers_equal_the_executors() {
        let mut hub: Vec<&str> = jobs::PARSERS.to_vec();
        let mut exec: Vec<&str> = sleipnir::linux::parse::PARSERS.to_vec();
        hub.sort();
        exec.sort();
        assert_eq!(hub, exec);
    }

    // [D] pure (D4): the hub's list of test-output readers (`progress`) equals the runner's, so a stage the hub accepts is
    // one a runner can read
    #[test]
    fn the_readers_are_the_packs_list() {
        assert_eq!(
            jobs::PROGRESS.to_vec(),
            sleipnir::linux::testrun::READERS.to_vec()
        );
    }

    // [D] pure: a pack with an error is refused with its file and line
    #[test]
    fn a_bad_pack_is_refused_with_its_line() {
        saman::entry(|b| {
            let src = Fixed {
                tree: Some("jobs = 1\nproject = \"p\"\nbogus = 1\n".into()),
                base: None,
                overlay: None,
            };
            let err = discover(b, Role::Author, &src).unwrap_err().to_string();
            assert!(err.contains(".drgnx/jobs.toml:3"), "{err}");
        })
        .unwrap();
    }

    fn mode_of(found: &Found) -> Option<String> {
        let stage = found.pack.entry("unit").unwrap();
        let canon = found.pack.resolve("unit").unwrap();
        let r = vordr::preset::resolve(&found.pack, stage, canon).unwrap();
        r.env
            .iter()
            .find(|(k, _)| k == "TOOL_MODE")
            .map(|(_, v)| v.clone())
    }

    // [D] pure: the project's own presets (`.drgnx/presets/NAME.toml`) are read from the tree for an author and from the
    // base for a gate, and one of the same name as a built-in wins
    #[test]
    fn a_project_preset_wins_over_the_builtin_by_name() {
        saman::entry(|b| {
            let pack = with_preset_pack("cargo");
            let src = WithPresets {
                pack: Fixed {
                    base: pack.tree.clone(),
                    ..pack
                },
                tree: vec![("cargo".into(), preset("tree"))],
                base: vec![("cargo".into(), preset("base"))],
            };
            let author = discover(b, Role::Author, &src).unwrap().unwrap();
            let gate = discover(b, Role::Gate, &src).unwrap().unwrap();
            assert_eq!(author.pack.presets.len(), 1);
            assert_eq!(mode_of(&author).as_deref(), Some("tree"));
            // a branch cannot loosen its own gate through a preset either: the base's preset decides
            assert_eq!(mode_of(&gate).as_deref(), Some("base"));
            // with no project preset the built-in `cargo` is used
            let src = WithPresets {
                tree: vec![],
                base: vec![],
                ..src
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            assert!(found.pack.presets.is_empty());
            assert_eq!(mode_of(&found), None);
        })
        .unwrap();
    }

    // [D] pure: a project preset the pack names that no file defines is refused, and so is one that does not parse
    #[test]
    fn a_project_preset_that_does_not_parse_is_refused_with_its_file() {
        saman::entry(|b| {
            let pack = with_preset_pack("mine");
            let src = WithPresets {
                pack: Fixed {
                    base: pack.tree.clone(),
                    ..pack
                },
                tree: vec![("mine".into(), "bogus = 1\n".into())],
                base: vec![],
            };
            let err = discover(b, Role::Author, &src).unwrap_err().to_string();
            assert!(err.contains("presets/mine.toml"), "{err}");
        })
        .unwrap();
    }

    const SRC: &str = "registry+https://github.com/rust-lang/crates.io-index";

    /// A lock: members `app` (needs `liba`) and `tool` (needs `libb`), external `liba` and `libb`; EXTRA is more records.
    fn lock(liba_sum: &str, extra: &str) -> String {
        format!(
            "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"liba\"]\n\n\
             [[package]]\nname = \"tool\"\nversion = \"0.1.0\"\ndependencies = [\"libb\"]\n\n\
             [[package]]\nname = \"liba\"\nversion = \"1.0.0\"\nsource = \"{SRC}\"\nchecksum = \"{liba_sum}\"\n\n\
             [[package]]\nname = \"libb\"\nversion = \"1.0.0\"\nsource = \"{SRC}\"\nchecksum = \"bbbb\"\n{extra}"
        )
    }

    fn closure_pack() -> String {
        format!(
            r#"jobs = 1
project = "p"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[artifact]]
name = "deps-cargo"
kind = "fetch"
toolchain = "gcc"
hosts = ["crates.io:443"]
pins = ["Cargo.lock"]
steps = [["get"]]

[[artifact]]
name = "grammars"
kind = "command"
toolchain = "gcc"
preset = "cargo"
inputs = ["scripts/**"]
closure = ["app"]
uses = [{{ artifact = "deps-cargo", use = "cow", key = false }}]
steps = [["make"]]
keep = {{ from = "{{build}}", paths = ["out"] }}
"#
        )
    }

    /// The key of `grammars` over the lock LOCK.
    fn grammars_key(b: &saman::Blocking, lock: &str) -> forseti::ArtifactKey {
        let src = Fixed {
            tree: Some(closure_pack()),
            base: None,
            overlay: None,
        };
        let found = discover(b, Role::Author, &src).unwrap().unwrap();
        let mut ki = key_inputs(&found, "grammars", &[], None, "d", vec![], &[]).unwrap();
        let text = lock.to_string();
        add_closure(&mut ki, &found, "grammars", &|p| {
            (p == "Cargo.lock").then(|| text.clone())
        })
        .unwrap();
        forseti::artifact_key(&ki)
    }

    // [D] pure (real path: the pack, the preset's declaration, the key): two locks that differ only outside the closure
    // of `grammars` give it one key; a package in the closure that changes gives another
    #[test]
    fn a_lock_change_outside_the_closure_keeps_the_key() {
        saman::entry(|b| {
            let base = grammars_key(b, &lock("aaaa", ""));
            let outside = format!(
                "\n[[package]]\nname = \"newbie\"\nversion = \"9.9.9\"\nsource = \"{SRC}\"\nchecksum = \"9999\"\n"
            );
            assert_eq!(base, grammars_key(b, &lock("aaaa", &outside)));
            assert_ne!(base, grammars_key(b, &lock("a0a0", "")));
            let tool_only = lock("aaaa", "").replace("bbbb", "cccc");
            assert_eq!(
                base,
                grammars_key(b, &tool_only),
                "`libb` is not in the closure of `app`"
            );
        })
        .unwrap();
    }

    // [D] pure (real path: the pack, the preset's `[fetch.list]`, the frozen tree's locks): the cargo fetch gets the list of
    // every lock of the tree (the nested one too, a package once), the resolving fetch and an entry with no preset get none,
    // and a tree with no lock is refused
    #[test]
    fn the_cargo_fetch_gets_the_list_of_the_locks_and_the_resolving_fetch_none() {
        saman::entry(|b| {
            let fetch = |name: &str| {
                format!(
                    "[[artifact]]\nname = \"{name}\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\n\
                     hosts = [\"static.crates.io:443\"]\npins = [\"**/Cargo.lock\"]\nsteps = [[\"true\"]]\n\n"
                )
            };
            let text = format!(
                "jobs = 1\nproject = \"p\"\n\n[toolchains.gcc]\nimage = \"registry.example/fedora:45@sha256:{D}\"\n\n{}{}",
                fetch("deps-cargo"),
                fetch("deps-cargo-resolve")
            );
            let src = Fixed {
                tree: Some(text),
                base: None,
                overlay: None,
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            let listing: Vec<(String, String)> = ["Cargo.lock", "sub/Cargo.lock", "src/lib.rs"]
                .iter()
                .map(|p| (p.to_string(), "blob".to_string()))
                .collect();
            let nested = lock(
                "aaaa",
                &format!(
                    "\n[[package]]\nname = \"extra\"\nversion = \"2.0.0\"\nsource = \"{SRC}\"\nchecksum = \"eeee\"\n"
                ),
            );
            let text_of = |p: &str| match p {
                "Cargo.lock" => Some(lock("aaaa", "")),
                "sub/Cargo.lock" => Some(nested.clone()),
                _ => None,
            };
            let list = list_for(&found, "deps-cargo", &listing, &text_of)
                .unwrap()
                .expect("a list");
            assert_eq!(
                list.lines().count(),
                3,
                "liba, libb and extra, once each: {list}"
            );
            assert!(
                list.contains("static.crates.io/crates/extra/extra-2.0.0.crate eeee crates/extra-2.0.0.crate"),
                "{list}"
            );
            assert_eq!(
                list_for(&found, "deps-cargo-resolve", &listing, &text_of).unwrap(),
                None
            );
            assert_eq!(list_for(&found, "nope", &listing, &text_of).unwrap(), None);
            assert!(list_for(&found, "deps-cargo", &[], &text_of).is_err());
        })
        .unwrap();
    }

    // [D] pure (proof ipf9, the Hrafn gate: a feature line in one crate's `Cargo.toml` made a second `deps-cargo` of the same
    // 40,934 files): the locked fetch's key holds the lock files, not the manifests; the resolving fetch, which reads the
    // manifests, keeps them; a lock that changes changes both
    #[test]
    fn a_manifest_edit_keeps_the_locked_fetch_key_and_changes_the_resolving_one() {
        saman::entry(|b| {
            let fetch = |name: &str| {
                format!(
                    "[[artifact]]\nname = \"{name}\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\n\
                     hosts = [\"static.crates.io:443\"]\npins = [\"**/Cargo.lock\", \"**/Cargo.toml\"]\nsteps = [[\"true\"]]\n\n"
                )
            };
            let text = format!(
                "jobs = 1\nproject = \"p\"\n\n[toolchains.gcc]\nimage = \"registry.example/fedora:45@sha256:{D}\"\n\n{}{}",
                fetch("deps-cargo"),
                fetch("deps-cargo-resolve")
            );
            let src = Fixed {
                tree: Some(text),
                base: None,
                overlay: None,
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            let key = |name: &str, lock: &str, manifest: &str| {
                let listing: Vec<(String, String)> = [
                    ("Cargo.lock", lock),
                    ("crates/a/Cargo.toml", manifest),
                    ("crates/a/src/lib.rs", "src"),
                ]
                .iter()
                .map(|(p, h)| (p.to_string(), h.to_string()))
                .collect();
                forseti::artifact_key(
                    &key_inputs(&found, name, &listing, None, "d", vec![], &[]).unwrap(),
                )
            };
            let locked = key("deps-cargo", "l1", "m1");
            assert_eq!(locked, key("deps-cargo", "l1", "m2"), "a manifest edit");
            assert_ne!(locked, key("deps-cargo", "l2", "m1"), "a lock edit");
            let resolving = key("deps-cargo-resolve", "l1", "m1");
            assert_ne!(resolving, key("deps-cargo-resolve", "l1", "m2"));
            assert_ne!(resolving, key("deps-cargo-resolve", "l2", "m1"));
        })
        .unwrap();
    }

    // [D] pure: a use with `key = false` is left out of the keys the entry's key holds; any other use stays
    #[test]
    fn a_use_with_key_false_is_not_a_key_input() {
        saman::entry(|b| {
            let src = Fixed {
                tree: Some(closure_pack()),
                base: None,
                overlay: None,
            };
            let found = discover(b, Role::Author, &src).unwrap().unwrap();
            let k = ArtifactKey("k1".into());
            assert!(keyed_uses(&found, "grammars", vec![k]).unwrap().is_empty());
            let keyed = Fixed {
                tree: Some(closure_pack().replace(", key = false", "")),
                base: None,
                overlay: None,
            };
            let found = discover(b, Role::Author, &keyed).unwrap().unwrap();
            let k = ArtifactKey("k1".into());
            assert_eq!(
                keyed_uses(&found, "grammars", vec![k.clone()]).unwrap(),
                vec![k]
            );
        })
        .unwrap();
    }

    fn output_pack(extra: &str) -> String {
        format!(
            "jobs = 2\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\npreset = \"cargo\"\n\
             run = [\"sh\", \"test/jobs/run.sh\", \"--flag\"]\n{extra}\n"
        )
    }

    // [D] pure: `keys = "output"` gives the cfg of the stage's identity: the facts, the stage files (the preset's and the
    // words of `build` and `run`) and each view key; a stage with declared keys has none
    #[test]
    fn the_output_cfg_reaches_the_stage_id() {
        use forseti::recorded::Fact;
        use forseti::unitkey::ViewPath;
        let text = output_pack(
            "keys = \"output\"\nbuild = [\"sh\", \"test/jobs/build.sh\"]\nfacts = [\"kernel\"]\n\
             view-extra = { xtask = [\".\"], vordr = [\"data/x\", \"out:target/debug/h\"] }\n\
             view-extra-all = [\"docs\"]\nview-git = [\"vordr\"]",
        );
        let pack = load(&text, "jobs.toml").unwrap();
        let canon = pack.resolve("s").unwrap();
        let preset = vordr::preset::builtin("cargo");
        let cfg = output_cfg(&canon, preset.as_ref())
            .unwrap()
            .expect("an output stage has a cfg");
        assert_eq!(cfg.facts, [Fact::Kernel]);
        for f in [
            ".config/nextest.toml",
            ".cargo/config.toml",
            "test/jobs/build.sh",
            "test/jobs/run.sh",
        ] {
            assert!(cfg.stage_files.iter().any(|x| x == f), "{f}: {cfg:?}");
        }
        assert_eq!(cfg.stage_files.len(), {
            let mut u = cfg.stage_files.clone();
            u.sort();
            u.dedup();
            u.len()
        });
        assert_eq!(
            cfg.extra,
            [
                (
                    "vordr".to_string(),
                    vec![
                        ViewPath::Tree("data/x".into()),
                        ViewPath::Output("target/debug/h".into())
                    ]
                ),
                ("xtask".to_string(), vec![ViewPath::Tree(".".into())]),
            ]
        );
        assert_eq!(cfg.extra_all, [ViewPath::Tree("docs".into())]);
        assert_eq!(cfg.git, ["vordr"]);
        let declared = pack_of(&output_pack("keys = \"declared\""));
        assert_eq!(output_cfg(&declared, preset.as_ref()).unwrap(), None);
        let default = pack_of(&output_pack(""));
        assert_eq!(output_cfg(&default, preset.as_ref()).unwrap(), None);
    }

    fn pack_of(text: &str) -> Canon {
        load(text, "jobs.toml").unwrap().resolve("s").unwrap()
    }

    // [D] pure: the listing of a build is a line each: unit, kind and path; a bad line refuses the whole listing
    #[test]
    fn the_executables_lines_parse() {
        use forseti::unitkey::{ProgramKind, Unkeyed};
        let text = "a\ttest\t/outputs/target/debug/deps/a-1\n\nb\tbin\t/outputs/target/debug/b\n\
                    b\tout\t/outputs/target/debug/build/b-2/out\n";
        assert_eq!(
            read_programs(text).unwrap(),
            [
                (
                    "a".into(),
                    ProgramKind::Test,
                    "/outputs/target/debug/deps/a-1".into()
                ),
                (
                    "b".into(),
                    ProgramKind::Bin,
                    "/outputs/target/debug/b".into()
                ),
                (
                    "b".into(),
                    ProgramKind::Out,
                    "/outputs/target/debug/build/b-2/out".into()
                ),
            ]
        );
        assert_eq!(read_programs("").unwrap(), []);
        for bad in [
            "a\ttest",
            "a\tweird\t/p",
            "\ttest\t/p",
            "a\ttest\t",
            "a test /p",
        ] {
            let text = format!("a\ttest\t/ok\n{bad}\n");
            assert_eq!(
                read_programs(&text),
                Err(Unkeyed::ProgramsUnknown(bad.to_string())),
                "{bad:?}"
            );
        }
    }
}
