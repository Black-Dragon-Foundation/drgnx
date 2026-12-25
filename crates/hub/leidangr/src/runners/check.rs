//! Check graphs (docs/develop/hub.md, "Runners: checks"): the stages of a project file, as the jobs one check is made
//! of.
//!
//! - **Words.** A check names stages and pipelines of the project's pack (`fmt`, `quick`, `nextest=a,b`).
//!   [`expand`] turns them into stages, each after the stages it `needs`, once each.
//! - **The graph.** [`graph`] turns every stage into a [`Planned`] job: its argv, its toolchain's identity, the artifacts
//!   it uses (each with its key and the spec of the job that builds it), and the fields the pack declares. It is pure:
//!   the tree is read through [`TreeFacts`], frozen once by the caller (one freeze per tree, never per job).
//! - **Identity.** [`identity`] is what makes two jobs one: the stage, its selector and cell, the tree's key, the keys of
//!   its artifacts, the environment stamp and the contention flags. A job with the identity of one in flight joins it;
//!   an author's pass with the identity of one that passed in the last day is reused. Never a gate's, a `--fresh`
//!   run's, a timing run's or a red.
//! - **Ends.** [`rc_text`], [`summary_lines`] and [`exit_code`] are what `jobs check` prints and exits with.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::{
    ArtifactBuild, ArtifactKey, ArtifactUse, Canon, Derived, Expect, Kind, Role, Weight,
};
use hofr::ManifestEntry;
use runstav::methods::runners::{Refusal, Verdict};
use sleipnir::artifact::image::{ImageEntry, TreeFiles};
use vordr::jobs::{Class, Entry, ImageSrc, JobPack};

use super::images::{self, Registry, TagDigests};
use super::jobpack::{self, Found};
use super::queue::{ROWS, Suite, blank_spec};

mod mac;
mod packjob;
pub use mac::{asks_mac, mac_features};
pub use packjob::{PackJob, apply};
use packjob::{
    caches_of, cores_range, int_pair, keep_of, pairs_of, seconds, steps_of, str_of, strs,
    trace_spec, wall_min,
};

/// One stage word of a check: a stage or pipeline, and the rows `STAGE=A,B` selects (through the stage's dialect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub stage: String,
    pub select: Option<String>,
}

/// One job of a check, before it has an id.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub stage: String,
    pub select: Option<String>,
    /// The stages it waits for.
    pub needs: Vec<String>,
    /// The tree files it reads (its stage's `inputs` globs); empty: the whole tree.
    pub inputs: Vec<String>,
    /// The command, `{rows}` kept as one item when a selection is made.
    pub argv: Vec<String>,
    /// The toolchain's image by digest (`name@sha256:…`), when it is a reference; an image artifact is a use instead.
    pub image: Option<String>,
    /// The reference of each digest toolchain of the stage and of its artifacts' builds, by its digest.
    pub images: BTreeMap<String, String>,
    pub host: bool,
    pub job: PackJob,
    /// What the user should know about this stage's plan (the build scope), shown beside the stage when the check starts.
    pub note: Option<String>,
}

/// What a check asks.
pub struct Request<'a> {
    pub check: &'a str,
    pub role: Role,
    pub fresh: bool,
    pub words: &'a [Word],
    /// `jobs check --image REF`: the toolchain image of every stage that runs in one (a reference by digest,
    /// `NAME@sha256:HEX`), instead of the project file's. It is part of every job's identity and unit key.
    pub image: Option<&'a str>,
}

/// The frozen tree, as the graph reads it.
pub struct TreeFacts<'a> {
    /// The frozen tree's key (the commit's tree, plus the overlay's input key when anything is uncommitted).
    pub tree_key: &'a str,
    /// `(path, git blob id)` of the tree's files.
    pub listing: &'a [(String, String)],
    /// The same files with their modes (`listing`'s rows, in the same order): what the unit keys read.
    pub files: &'a [TreeFile],
    /// A gate's: `(path, blob id)` of the base commit's files (what a fetch's `config` reads); none for an author.
    pub base_listing: Option<&'a [(String, String)]>,
    /// Seconds since the epoch at the freeze: the period of a `refresh` (one number for every job of the check).
    pub now: u64,
    /// The pack overlay's frozen files.
    pub overlay: &'a [ManifestEntry],
    /// This machine's toolchain stamp ([`crate::exec::env_stamp`]), with the platform.
    pub env_stamp: &'a str,
    /// The identity that every Mac runner offers ([`forseti::MAC_ID`]); none: no Mac runner, or they are not one.
    pub mac: Option<&'a str>,
    /// What the project's settings say its Mac stages need (`brew:` and `tool:` features); no other stage reads it.
    pub mac_needs: &'a [String],
    /// The runners' own image (`runners.image`), which runs an entry that names no toolchain; none: not set.
    pub image: Option<&'a str>,
    /// The project the check is of ([`forseti::stage::StageId::project`]).
    pub project: &'a str,
    /// The architecture a stage is placed on and keyed for: placement's answer ([`crate::runners::Queue::target_arch`]),
    /// given the arch the stage's entry names (`arch = "…"`) and whether it is a `host` stage. Never this machine's by
    /// default: a stage a runner runs is of that runner's architecture.
    pub arch: &'a dyn Fn(Option<&str>, bool) -> String,
    pub tree: &'a dyn TreeFiles,
}

/// `STAGE` or `STAGE=SELECTOR` as a [`Word`].
pub fn parse_word(w: &str) -> Word {
    match w.split_once('=') {
        Some((stage, sel)) => Word {
            stage: stage.to_string(),
            select: Some(sel.to_string()),
        },
        None => Word {
            stage: w.to_string(),
            select: None,
        },
    }
}

fn is_stage(pack: &JobPack, name: &str) -> bool {
    pack.stages.iter().any(|s| s.name == name)
}

/// The one selector of STAGE for a check that names it with A and with B: the rows of both (`STAGE=A,B`). An expression is
/// one whole selector in its tool's own words, so it joins nothing: two different ones are refused, never one dropped.
fn both(stage: &str, a: String, b: &str) -> villa::Result<String> {
    if a == b {
        return Ok(a);
    }
    let rows = forseti::dialect::rows_of;
    let one = |s: &str| rows(s).iter().any(|r| r.starts_with("expr:"));
    if one(&a) || one(b) {
        return Err(villa::Error::invalid(format!(
            "the stage `{stage}` is named with two selections, `{a}` and `{b}`: write them as one"
        )));
    }
    let mut all = rows(&a);
    for r in rows(b) {
        if !all.contains(&r) {
            all.push(r);
        }
    }
    Ok(all.join(","))
}

/// WORDS as stages: a pipeline becomes its stages, each stage follows the stages it `needs`, none twice; a stage named
/// with more than one selection runs the rows of each ([`both`]). A word that is no stage or pipeline is refused with the
/// names the pack has.
pub fn expand(pack: &JobPack, words: &[Word]) -> villa::Result<Vec<Word>> {
    fn add(
        pack: &JobPack,
        w: &Word,
        out: &mut Vec<Word>,
        stack: &mut Vec<String>,
    ) -> villa::Result<()> {
        if let Some(have) = out.iter_mut().find(|o| o.stage == w.stage) {
            have.select = match (have.select.take(), &w.select) {
                (Some(a), Some(b)) => Some(both(&w.stage, a, b)?),
                (a, b) => a.or_else(|| b.clone()),
            };
            return Ok(());
        }
        if stack.contains(&w.stage) {
            return Err(villa::Error::invalid(format!(
                "the stage `{}` needs itself (through {})",
                w.stage,
                stack.join(", ")
            )));
        }
        let Some(e) = pack.stages.iter().find(|s| s.name == w.stage) else {
            return Err(villa::Error::invalid(format!(
                "the stage `{}` needs `{}`, which is not a stage",
                stack.last().map_or("?", String::as_str),
                w.stage
            )));
        };
        stack.push(w.stage.clone());
        for n in &e.needs {
            add(
                pack,
                &Word {
                    stage: n.clone(),
                    select: None,
                },
                out,
                stack,
            )?;
        }
        stack.pop();
        out.push(w.clone());
        Ok(())
    }
    // no words: the file's `default-pipeline`, never a list of the core's own
    let default;
    let words = if words.is_empty() {
        let Some(d) = &pack.default_pipeline else {
            return Err(villa::Error::invalid(format!(
                "no stage words, and the project file names no `default-pipeline` (stages: {}; pipelines: {})",
                pack.stages
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                pack.pipelines
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        default = [Word {
            stage: d.clone(),
            select: None,
        }];
        &default[..]
    } else {
        words
    };
    let mut out = vec![];
    for w in words {
        if let Some(p) = pack.pipelines.iter().find(|p| p.name == w.stage) {
            if p.stages.is_empty() {
                return Err(villa::Error::invalid(format!(
                    "the pipeline `{}` has no stage: nothing would run",
                    p.name
                )));
            }
            // a pipeline's selector goes to every stage of it (`conformance=GLOB` to each shard); a stage that takes no
            // selection refuses it at its plan, by name. The stages it needs get none.
            for s in &p.stages {
                let sw = Word {
                    stage: s.clone(),
                    select: w.select.clone(),
                };
                add(pack, &sw, &mut out, &mut vec![])?;
            }
        } else if is_stage(pack, &w.stage) {
            add(pack, w, &mut out, &mut vec![])?;
        } else {
            let stages: Vec<&str> = pack.stages.iter().map(|s| s.name.as_str()).collect();
            let pipes: Vec<&str> = pack.pipelines.iter().map(|p| p.name.as_str()).collect();
            return Err(villa::Error::invalid(format!(
                "the project file has no stage or pipeline `{}` (stages: {}; pipelines: {})",
                w.stage,
                stages.join(", "),
                pipes.join(", ")
            )));
        }
    }
    Ok(out)
}

/// A toolchain, resolved for a stage or an artifact.
struct Tc {
    /// The image by digest, when the toolchain names a reference.
    image: Option<String>,
    /// `sha256:<64 hex>`: the image's platform digest, or an image artifact's key.
    identity: String,
    /// The image artifact the toolchain is, as a use.
    artifact: Option<ArtifactUse>,
    env: Vec<(String, String)>,
}

struct Ctx<'a> {
    found: &'a Found,
    req: &'a Request<'a>,
    facts: &'a TreeFacts<'a>,
    reg: &'a dyn Registry,
    tags: &'a mut TagDigests,
    allow: Vec<String>,
    memo: BTreeMap<String, ArtifactUse>,
    /// The reference of each digest toolchain resolved so far, by its digest ([`Planned::images`]).
    images: BTreeMap<String, String>,
    stack: Vec<String>,
    /// The check's stages as [`expand`] made them: a stage's `scope-from` reads the selector of one of them.
    words: &'a [Word],
}

impl Ctx<'_> {
    /// The toolchain that is the image REFERENCE of the digest DIGEST, with ENV.
    fn by_digest(
        &mut self,
        reference: &str,
        digest: &str,
        env: Vec<(String, String)>,
    ) -> villa::Result<Tc> {
        let identity = forseti::toolchain_identity(digest)?;
        self.images.insert(identity.clone(), reference.to_string());
        Ok(Tc {
            image: Some(reference.to_string()),
            identity,
            artifact: None,
            env,
        })
    }
}

/// Whether the entry E runs in a container for which it names no image: it runs in the runners' own (`runners.image`). A
/// `host` stage, an image build and an artifact with no steps (the runner downloads it) run in none.
fn in_runners_image(e: &Entry, artifact: bool, canon: &Canon) -> bool {
    let named = e.toolchain.is_some()
        || (e.uses.iter()).any(|u| matches!(u.how.as_str(), "image" | "toolchain"));
    let none =
        e.host || (artifact && (e.kind.as_deref() == Some("image") || steps_of(canon).is_empty()));
    !named && !none
}

/// The toolchain NAME, resolved. With no name: the runners' own image when the entry runs in it (OWN), so its key names the
/// image that runs it; none when that image is not set, or is named by a tag, which says nothing of what runs.
fn toolchain_of(
    b: &saman::Blocking,
    cx: &mut Ctx,
    name: Option<&str>,
    own: bool,
) -> villa::Result<Option<Tc>> {
    let Some(name) = name else {
        let image = cx.facts.image.filter(|_| own);
        return match image.and_then(|i| Some((i, i.rsplit_once('@')?.1))) {
            Some((image, digest)) => cx.by_digest(image, digest, vec![]).map(Some),
            None => Ok(None),
        };
    };
    let tc = cx
        .found
        .pack
        .toolchains
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| villa::Error::invalid(format!("the toolchain `{name}` is not declared")))?
        .clone();
    // `--image`: the check's own image stands in for every toolchain, by digest
    if let Some(r) = cx.req.image {
        let Some((_, digest)) = r
            .rsplit_once("@sha256:")
            .filter(|(n, d)| !n.is_empty() && !d.is_empty())
        else {
            return Err(villa::Error::invalid(format!(
                "--image {r}: name the image by digest, NAME@sha256:HEX"
            )));
        };
        return cx.by_digest(r, digest, tc.env.clone()).map(Some);
    }
    Ok(Some(match &tc.image {
        ImageSrc::Ref(r) => {
            let digest = r.rsplit_once('@').map_or(r.as_str(), |(_, d)| d);
            cx.by_digest(r, digest, tc.env.clone())?
        }
        ImageSrc::Artifact(a) => {
            let used = artifact(b, cx, a, "image", &None)?;
            Tc {
                image: None,
                identity: forseti::toolchain_identity(&used.key.0)?,
                artifact: Some(used),
                env: tc.env.clone(),
            }
        }
    }))
}

/// The artifact NAME as a use HOW: its key, and the spec of the job that builds it (made once per name).
fn artifact(
    b: &saman::Blocking,
    cx: &mut Ctx,
    name: &str,
    how: &str,
    at: &Option<String>,
) -> villa::Result<ArtifactUse> {
    if let Some(u) = cx.memo.get(name) {
        return Ok(ArtifactUse {
            use_: how.to_string(),
            at: at.clone(),
            ..u.clone()
        });
    }
    if cx.stack.iter().any(|s| s == name) {
        return Err(villa::Error::invalid(format!(
            "the artifact `{name}` uses itself (through {})",
            cx.stack.join(", ")
        )));
    }
    let pack = &cx.found.pack;
    let e: Entry = pack
        .artifacts
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| villa::Error::invalid(format!("the pack has no artifact `{name}`")))?
        .clone();
    let canon = pack.resolve(name)?;
    jobpack::usable(pack, name, &canon)?;
    cx.stack.push(name.to_string());
    let own = in_runners_image(&e, true, &canon);
    let tc = toolchain_of(b, cx, e.toolchain.as_deref(), own)?;
    let mut uses = vec![];
    for u in &e.uses {
        uses.push(artifact(b, cx, &u.artifact, &u.how, &u.at)?);
    }
    cx.stack.pop();
    let kind = e.kind.clone().unwrap_or_else(|| "command".into());
    // `image …`, also for an image named by a tag: a hub up to 0.1.0 built such an artifact in another image under the plain
    // identity, so none of those answers
    let identity = match &tc {
        Some(t) if t.image.is_some() => format!("image {}", t.identity),
        Some(t) => t.identity.clone(),
        None => (cx.facts.image.filter(|_| own))
            .map(|i| format!("image {i}"))
            .unwrap_or_default(),
    };
    let (key, build) = if kind == "image" {
        let dir = str_of(&canon, "dir").unwrap_or_else(|| ".".into());
        let entry = ImageEntry {
            name: name.to_string(),
            // the registry route is not built: the runner builds the image from the tree
            registry_repo: String::new(),
            tag_inputs: e.inputs.clone(),
            containerfile: str_of(&canon, "path").unwrap_or_else(|| {
                format!("{dir}/Containerfile")
                    .trim_start_matches("./")
                    .to_string()
            }),
            context: dir,
        };
        let inputs: Vec<(String, String)> = cx
            .facts
            .listing
            .iter()
            .filter(|(p, _)| e.inputs.iter().any(|g| forseti::artifact::glob_match(g, p)))
            .filter_map(|(p, _)| cx.facts.tree.sha256(b, p).map(|h| (p.clone(), h)))
            .collect();
        let (key, image) = images::plan(
            b,
            &entry,
            cx.facts.tree,
            &inputs,
            cx.reg,
            cx.tags,
            cx.allow.clone(),
        )?;
        // built from the tree: the bases its Containerfile names by digest are inputs of the build, made present on its
        // machine by a copy or a pull (the key's tag rule reads the Containerfile, so the bases are in the key already)
        if image.digest.is_none() {
            let text = cx
                .facts
                .tree
                .text(b, &entry.containerfile)
                .unwrap_or_default();
            uses.extend(bases(&text, cx.req.role, cx.req.fresh, &cx.allow));
        }
        (
            key.clone(),
            ArtifactBuild {
                kind: "image".into(),
                key,
                name: name.to_string(),
                steps: vec![],
                keep: None,
                image: Some(image),
            },
        )
    } else {
        // a use with `key = false` is left out: the entry's `closure` keys it instead
        let used =
            jobpack::keyed_uses(cx.found, name, uses.iter().map(|u| u.key.clone()).collect())?;
        let mut ki = jobpack::key_inputs(
            cx.found,
            name,
            cx.facts.listing,
            cx.facts.base_listing,
            &identity,
            used,
            cx.facts.overlay,
        )?;
        let tree = cx.facts.tree;
        jobpack::add_closure(&mut ki, cx.found, name, &|p| tree.text(b, p))?;
        if let Some(r) = &e.refresh {
            ki.period = forseti::period_index(r, cx.facts.now)?;
        }
        let key = forseti::artifact_key(&ki);
        (
            key.clone(),
            ArtifactBuild {
                kind: kind.clone(),
                key,
                name: name.to_string(),
                steps: steps_of(&canon),
                keep: keep_of(&canon),
                image: None,
            },
        )
    };
    let mut spec = blank_spec(name);
    spec.kind = Kind::Build;
    spec.role = cx.req.role;
    spec.fresh = cx.req.fresh;
    spec.command = build
        .steps
        .first()
        .cloned()
        .unwrap_or_else(|| vec!["true".into()]);
    spec.derived.toolchain = tc.as_ref().map(|t| t.identity.clone());
    spec.derived.caches = caches_of(&canon);
    spec.derived.expand = true;
    spec.derived.env = pairs_of(&canon, "env");
    spec.derived.io_heavy = e.class == Class::IoHeavy;
    // the features the build needs on its machine, as a stage's job has them: placement refuses a machine without them
    // with a typed reason, and the runner's container takes what each feature allows
    spec.features = strs(&canon, "features");
    no_mem_line(&canon, name)?;
    spec.mem_mib.max = forseti::ceiling::AUTO;
    // sized in cores as a stage's job is (the blank spec has one core: proof run ipf8)
    spec.cores = cores_range(int_pair(&canon, "cores").map(|(a, b)| (a as u32, b as u32)));
    if let Some(g) = canon.get("disk-gib").and_then(|c| match c {
        Canon::Int(n) => u32::try_from(*n).ok(),
        _ => None,
    }) {
        spec.disk_gib = g;
    }
    spec.weight = if e.class == Class::Light {
        Weight::Light
    } else {
        Weight::Heavy
    };
    spec.derived.build = Some(jobpack::view_of(
        cx.found,
        &e,
        &mut spec.derived,
        build,
        (cx.words, cx.req.role),
    )?);
    (
        spec.derived.hosts,
        spec.derived.net_hash,
        spec.derived.net_base,
    ) = net_of(cx.found, cx.req.role, &e)?;
    if kind == "fetch" {
        spec.derived.fetch = Some(forseti::FetchKeep {
            pins: e.pins.clone(),
            tree: e.tree.clone(),
            config: e.config.clone(),
            // the download list of the preset's `[fetch.list]`, made from the frozen tree's locks
            list: jobpack::list_for(cx.found, name, cx.facts.listing, &|p| {
                cx.facts.tree.text(b, p)
            })?,
        });
        // the lines that say the network failed the fetch (a red fetch is final for its key): the entry's own
        // `net-errors`, else its preset's
        let own = strs(&canon, "net-errors");
        spec.derived.net_errors = if own.is_empty() {
            e.preset
                .as_deref()
                .and_then(vordr::preset::builtin)
                .and_then(|p| p.fetch)
                .map(|f| f.net_errors)
                .unwrap_or_default()
        } else {
            own
        };
    }
    spec.artifacts = tc
        .iter()
        .filter_map(|t| t.artifact.clone())
        .chain(uses)
        .collect::<Vec<_>>()
        .into();
    let used = ArtifactUse {
        name: name.to_string(),
        kind,
        use_: how.to_string(),
        at: at.clone(),
        key,
        route: None,
        build: Some(Box::new(spec)),
    };
    cx.memo.insert(name.to_string(), used.clone());
    Ok(used)
}

/// The base images CONTAINERFILE names by digest (`FROM [--flag…] REPO@sha256:<64 hex>`), each once, in its order: an
/// `image` input used as `base` (placement spec §11 M2), its key the digest's hex and its build a pull of that digest
/// for ROLE, checked against the project's `image` list ALLOW. A `FROM` by tag or by a stage name is no input.
pub(crate) fn bases(
    containerfile: &str,
    role: Role,
    fresh: bool,
    allow: &[String],
) -> Vec<ArtifactUse> {
    let mut out: Vec<ArtifactUse> = vec![];
    for line in containerfile.lines() {
        let mut words = line.split_whitespace();
        if !words.next().is_some_and(|w| w.eq_ignore_ascii_case("FROM")) {
            continue;
        }
        // the image is the first word that is no flag (`--platform=…`)
        let Some((repo, hex)) = words
            .find(|w| !w.starts_with("--"))
            .and_then(|w| w.split_once("@sha256:"))
        else {
            continue;
        };
        let hex_ok = hex.len() == 64
            && hex
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if repo.is_empty() || !hex_ok || out.iter().any(|u| u.key.0 == hex) {
            continue;
        }
        let key = ArtifactKey(hex.to_string());
        let name = format!("base{}", &hex[..12]);
        let mut spec = blank_spec(&name);
        spec.kind = Kind::Build;
        spec.role = role;
        spec.fresh = fresh;
        spec.command = vec!["true".into()];
        spec.weight = Weight::Light;
        spec.derived.build = Some(ArtifactBuild {
            kind: "image".into(),
            key: key.clone(),
            name: name.clone(),
            steps: vec![],
            keep: None,
            image: Some(forseti::ImageBuild {
                containerfile: String::new(),
                context: String::new(),
                repo: repo.to_string(),
                digest: Some(format!("sha256:{hex}")),
                index: None,
                allow: allow.to_vec(),
            }),
        });
        out.push(ArtifactUse {
            name,
            kind: "image".into(),
            use_: "base".into(),
            at: None,
            key,
            route: None,
            build: Some(Box::new(spec)),
        });
    }
    out
}

/// The network of the entry E of FOUND's pack: its hosts (each read by the one parser, `gleipnir`'s `parse_allow`, and
/// kept in normal form), its networked identity and, for an author, the base pack's identity of the entry of that name
/// (a gate's own pack is the base: it is its own base). An entry with no `hosts` has none of the three.
fn net_of(
    found: &Found,
    role: Role,
    e: &Entry,
) -> villa::Result<(Vec<String>, String, Option<String>)> {
    let mut hosts = vec![];
    for h in &e.hosts {
        let entry = gleipnir::net::host::parse_allow(h)
            .map_err(|err| villa::Error::invalid(format!("`{}`: hosts: {err}", e.name)))?;
        hosts.push(entry.normal());
    }
    if hosts.is_empty() {
        return Ok((hosts, String::new(), None));
    }
    let hash = jobpack::net_hash(&found.pack, &e.name).unwrap_or_default();
    let base = match role {
        Role::Gate => Some(hash.clone()),
        Role::Author => found.base_net.get(&e.name).cloned(),
    };
    Ok((hosts, hash, base))
}

/// A stage or an artifact writes no memory number (the user, 2026-12-16: "all this max min calculations should be
/// automatic for all steps"): the ceiling is the machine's room and the figure is the key's measured history. A `mem` line
/// is refused by name, with what replaced it.
fn no_mem_line(canon: &Canon, name: &str) -> villa::Result<()> {
    if canon.get("mem").is_some() {
        return Err(villa::Error::invalid(format!(
            "`{name}`: the `mem` line is not read any more: the memory limits are automatic (the machine's room is the \
             ceiling, the key's measured history is the figure); remove it, and use the `jobs.sizing` table \
             (`cache-margin-mib`, `owed-share`, the `control` targets) for the rules"
        )));
    }
    Ok(())
}

fn plan_stage(b2: &saman::Blocking, cx: &mut Ctx, w: &Word) -> villa::Result<Planned> {
    let found = cx.found;
    let e: Entry = found
        .pack
        .stages
        .iter()
        .find(|s| s.name == w.stage)
        .ok_or_else(|| villa::Error::not_found(format!("no stage `{}`", w.stage)))?
        .clone();
    // no `..`: a field of the stage or its preset that no job uses does not compile
    let vordr::preset::ResolvedStage {
        preset: _,
        from_project: _,
        mut env,
        parser,
        report,
        compile_errors,
        tools,
        size_env,
        outputs,
        unit_from_argv,
        jobserver,
        trace: trace_tables,
        unit_keys,
        keep_going,
        // for `jobs pack show`
        left_out: _,
        entry: canon,
    } = found.pack.resolved(&w.stage)?;
    jobpack::usable(&found.pack, &w.stage, &canon)?;
    no_mem_line(&canon, &w.stage)?;
    // a Mac stage runs on the Mac's own tools: no image of the runners', and its pass is keyed by those tools
    let mac = str_of(&canon, "os").as_deref() == Some("macos");
    let mac_id = cx.facts.mac.filter(|_| mac);
    if mac {
        mac::refuse_on_mac(&w.stage, &canon, &e)?;
        let asked: Vec<String> = strs(&canon, "features")
            .into_iter()
            .chain(cx.facts.mac_needs.iter().cloned())
            .collect();
        mac::refuse_unnamed_pin(b2, &w.stage, &asked, cx.facts.listing, cx.facts.tree)?;
    }
    let own = !mac && in_runners_image(&e, false, &canon);
    let tc = toolchain_of(b2, cx, e.toolchain.as_deref(), own)?;
    // it runs in an image that a tag names: which one ran is not known, so it records nothing and joins nothing
    let by_tag = cx.facts.image.filter(|_| own && tc.is_none());
    let mut artifacts: Vec<ArtifactUse> = tc.iter().filter_map(|t| t.artifact.clone()).collect();
    for u in &e.uses {
        artifacts.push(artifact(b2, cx, &u.artifact, &u.how, &u.at)?);
    }
    let mut keys: Vec<String> = artifacts.iter().map(|u| u.key.0.clone()).collect();
    keys.sort();
    keys.dedup();
    // the selection: `STAGE=a,b` goes through the stage's dialect, as the one `{rows}` item
    // the build scope: the packages the filter names, or none (the workspace)
    let scope = super::scope::of(&canon, cx.words, cx.req.role);
    let no_record = by_tag.map(|i| {
        format!(
            "it names no toolchain and runs in `runners.image` ({i}), a tag: no pass is recorded; set the image by digest, NAME@sha256:HEX"
        )
    });
    let macs_differ = (mac && mac_id.is_none()).then(|| {
        "the Mac runners have no one identity of their build tools (there is none, one was not probed or does not report \
         its Command Line Tools version, or two differ): no pass is recorded"
            .to_string()
    });
    let unrecorded = by_tag.is_some() || macs_differ.is_some();
    let note = [
        super::scope::note(&canon, cx.words, cx.req.role),
        no_record,
        macs_differ,
    ];
    let note =
        Some(note.into_iter().flatten().collect::<Vec<_>>().join("; ")).filter(|n| !n.is_empty());
    let mut argv = super::scope::expand(
        strs(&canon, "run"),
        scope.as_deref(),
        &super::scope::features_of(&canon),
    );
    let template = argv.clone();
    let mut suite = None;
    let dialect = e.select.clone();
    let mut caches = caches_of(&canon);
    for c in &mut caches {
        c.size_env = size_env
            .iter()
            .find(|(n, _)| *n == c.name)
            .map(|(_, v)| v.clone());
    }
    let parser = parser.unwrap_or_else(|| "exit".into());
    let listed: Vec<String> = match &w.select {
        Some(s) => forseti::dialect::rows_of(s),
        None => vec![],
    };
    match (&dialect, listed.is_empty()) {
        (Some(d), false) => {
            // the dialect refuses a name it cannot render safely: refused here, at submit, naming it
            forseti::dialect::by_name_for(d, &Default::default())?.selector(&listed)?;
            suite = Some(Suite {
                parser: parser.clone(),
                dialect: Some(d.clone()),
                listed: listed.clone(),
                classes: Default::default(),
            });
        }
        (Some(d), true) => {
            argv.retain(|a| a != ROWS);
            suite = Some(Suite {
                parser: parser.clone(),
                dialect: Some(d.clone()),
                listed: vec![],
                classes: Default::default(),
            });
        }
        (None, false) => {
            return Err(villa::Error::invalid(format!(
                "the stage `{}` selects no rows: its project-file entry names no `select` dialect",
                w.stage
            )));
        }
        // it selects no rows, but it names how they are read, or how many it must show: its report counts
        (None, true)
            if parser != "exit"
                && (e.parser.is_some()
                    || canon.get("expect").and_then(|x| x.get("min-ran")).is_some()) =>
        {
            suite = Some(Suite {
                parser: parser.clone(),
                dialect: None,
                listed: vec![],
                classes: Default::default(),
            });
        }
        // a build or a lint of a preset with a report: its exit code decides
        (None, true) => {}
    }
    let timing = str_of(&canon, "lane").as_deref() == Some("timing");
    let class = e.class;
    let toolchain = tc.as_ref().map(|t| t.identity.clone()).unwrap_or_default();
    // a traced stage: the recorder's settings; the facts it names are in the stage's identity
    let trace = trace_spec(&canon, trace_tables.as_ref(), timing);
    // a traced key holds no set of units, so a listing that lost one would pass
    if trace.is_some() && canon.get("units").and_then(|u| u.get("command")).is_some() {
        return Err(villa::Error::invalid(format!(
            "the stage `{}` has `trace = true` and lists its units: a traced key does not hold which units were listed; remove one",
            w.stage
        )));
    }
    // the stage's one identity, built once: the canon is resolved (its tools, `env`, command and dialect are in the
    // entry hash), the role and the architecture are in it, so a join, a reuse and a unit key all read this
    let stage_id = forseti::stage::StageId {
        project: cx.facts.project.to_string(),
        role: cx.req.role,
        stage: w.stage.clone(),
        selector: w.select.clone().unwrap_or_default(),
        // a scoped build is another build: its own identity, so a pass of the workspace never answers it and the reverse
        entry_hash: match &scope {
            Some(p) => format!(
                "{}+scope:{}",
                super::unitcache::entry_hash(&canon),
                p.join(",")
            ),
            None => super::unitcache::entry_hash(&canon),
        },
        toolchain: toolchain.clone(),
        artifacts: keys.clone(),
        // a Mac stage's pass says which Mac tools it passed with; the hub's machine is no part of it
        env_stamp: match mac {
            true => mac::env_stamp(mac_id, cx.facts.mac_needs),
            false => cx.facts.env_stamp.to_string(),
        },
        // a Mac runner is Apple silicon, whatever the rest of the fleet is
        arch: match mac {
            true => "aarch64".to_string(),
            false => (cx.facts.arch)(str_of(&canon, "arch").as_deref(), e.host),
        },
        key: super::unitcache::key_cfg(
            &canon,
            &e.inputs,
            &e.key_ignore,
            canon.get("units").and_then(|u| u.get("command")).is_some(),
        ),
        recorded: trace.as_ref().map(|t| t.facts.clone()),
        recorder_tables: trace
            .as_ref()
            .map(|t| forseti::recorded::tables_hash(&t.tables))
            .unwrap_or_default(),
        output: super::jobpack::output_cfg(&canon, unit_keys.as_ref())?.map(Box::new),
    };
    // a timing run measures and a fresh one rebuilds: neither joins a job in flight nor reuses a pass
    let ident = if timing || cx.req.fresh || unrecorded {
        String::new()
    } else {
        stage_id.join_key(cx.facts.tree_key)
    };
    let mut derived = Derived {
        // the build outputs (lent from the runner's pool, mounted where the tool writes them) and the report (read where
        // the stage wrote it) go to the runner with the job
        outputs,
        unpooled: !e.outputs_pool,
        outputs_share: super::scope::share(&e.outputs_share, &scope),
        outputs_mode: e.outputs_mode,
        report,
        toolchain: tc.as_ref().map(|t| t.identity.clone()),
        caches,
        expand: true,
        io_heavy: class == Class::IoHeavy,
        host: e.host,
        // looked up in the job's image before its command by whichever machine runs it (`forseti::toolcheck`), whatever
        // command a units plan puts there
        tools,
        tmp_disk: e.tmp_disk,
        git_ro: str_of(&canon, "git").as_deref() == Some("ro"),
        jobserver,
        stall_s: seconds(&canon, "stall"),
        silent_s: seconds(&canon, "silent"),
        unit_from_argv,
        progress: e.progress.clone(),
        dialect: dialect
            .as_deref()
            .map(|d| d.split_once(':').map_or(d, |(n, _)| n).to_string()),
        ..Derived::default()
    };
    // the blob ids of the lock files its outputs reuse by: the runner's admission and its launch key the pool folder from
    // the same ids ([`forseti::outputs::lock_blobs`])
    derived.lock_blobs = forseti::outputs::lock_blobs(&derived.outputs, cx.facts.listing);
    derived.result_key = packjob::result_key(&derived, &stage_id, cx.facts.files);
    // a traced stage: the recorder's settings, and the digest of the listing that its runner checks its slot against
    derived.trace = trace;
    if derived.trace.is_some() {
        derived.listing_digest = Some(forseti::passkey::listing_digest(cx.facts.files));
    }
    if let Some(t) = &tc {
        for (k, v) in &t.env {
            if !env.iter().any(|(ek, _)| ek == k) {
                env.push((k.clone(), v.clone()));
            }
        }
    }
    derived.env = env.clone();
    (derived.hosts, derived.net_hash, derived.net_base) = net_of(found, cx.req.role, &e)?;
    let mut expect = match canon.get("expect") {
        Some(x) => Expect {
            min_ran: match x.get("min-ran") {
                Some(Canon::Int(n)) => u32::try_from(*n).ok(),
                _ => None,
            },
            max_skipped: match x.get("max-skipped") {
                Some(Canon::Int(n)) => u32::try_from(*n).ok(),
                _ => None,
            },
        },
        None => Expect::default(),
    };
    // a stage with a report passes only when it ran a row, also when its pack says nothing of it: a selector that matches
    // nothing proves nothing. Not one shard of a selection (the check as a whole must have a row of it), and not a stage
    // that may run a part of its units (a unit may have no tests).
    let whole = match &w.select {
        Some(_) => cx.words.iter().filter(|x| x.select == w.select).count() == 1,
        None => dialect.is_none() || canon.get("units").and_then(|u| u.get("command")).is_none(),
    };
    let reads_rows = suite.as_ref().is_some_and(|s| s.parser != "exit");
    if expect.min_ran.is_none() && reads_rows && !timing && whole {
        expect.min_ran = Some(1);
    }
    let kind = if timing {
        "timing"
    } else if suite
        .as_ref()
        .map(|s| s.parser.as_str())
        .or(e.parser.as_deref())
        .is_some_and(|p| p != "exit")
    {
        "test"
    } else {
        "check"
    };
    // a gate's records must satisfy `jobs green`, which takes a record within the gate's `max-age` of the stage: the
    // check keeps them to the same age, so a stage green finds too old runs again instead of skipping on it
    let gate_entry = (cx.req.role == forseti::Role::Gate)
        .then(|| super::green::gate_stages(&found.pack).ok())
        .flatten()
        .and_then(|g| g.into_iter().find(|(s, _)| *s == w.stage));
    let gate_age = gate_entry.as_ref().and_then(|(_, a)| *a);
    let in_gate = gate_entry.is_some();
    let output_spec = super::jobpack::output_spec(&canon, unit_keys.as_ref(), &stage_id.arch);
    let job = PackJob {
        stage: w.stage.clone(),
        os: match mac {
            true => forseti::Os::Macos,
            false => forseti::Os::Linux,
        },
        check: cx.req.check.to_string(),
        identity: ident,
        role: cx.req.role,
        fresh: cx.req.fresh,
        timing,
        kind: kind.into(),
        derived,
        artifacts: artifacts.into(),
        expect,
        outputs: e.outputs.clone(),
        writes: strs(&canon, "writes"),
        cores: int_pair(&canon, "cores").map(|(a, b)| (a as u32, b as u32)),
        timeout_s: seconds(&canon, "timebox").or_else(|| wall_min(&canon)),
        // placement takes a Mac with the tools the key names, and no other
        features: strs(&canon, "features")
            .into_iter()
            .chain(
                mac.then(|| cx.facts.mac_needs.to_vec())
                    .into_iter()
                    .flatten(),
            )
            .chain(mac_id.map(str::to_string))
            .collect(),
        heavy: class != Class::Light,
        suite,
        env,
        dir: str_of(&canon, "dir"),
        machine: str_of(&canon, "machine"),
        priority: str_of(&canon, "priority"),
        stage_id,
        tree_key: cx.facts.tree_key.to_string(),
        compiles: e.compiles.clone(),
        outputs_from: e.outputs_from.clone(),
        may_build: e.may_build,
        fresh_only: packjob::stop_script(&e),
        compile_errors,
        // a timing run measures, so it never skips
        units: if timing || unrecorded {
            None
        } else {
            super::unitcache::UnitCache::of(
                &canon,
                &template,
                keep_going,
                w.select.is_some(),
                cx.facts.tree_key,
                std::sync::Arc::new(cx.facts.files.to_vec()),
            )
            .map(|mut u| {
                u.max_age = match (u.max_age, gate_age) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                // a gate stage with `key-paths` is asked for its whole-tree record: a run that finds it missing runs
                // every unit, so `jobs green --run` makes what green asks for
                u.whole_if_missing = in_gate;
                // an output-keyed stage tells its runner what to build, list and hook
                u.output = output_spec;
                u
            })
        },
    };
    Ok(Planned {
        stage: w.stage.clone(),
        select: w.select.clone(),
        needs: e.needs.clone(),
        inputs: e.inputs.clone(),
        argv,
        // the toolchain's: a stage in the runners' own image names none
        image: tc.filter(|_| !own).and_then(|t| t.image),
        images: cx.images.clone(),
        host: e.host,
        job,
        note,
    })
}

/// The jobs of REQ over the frozen tree FACTS, in the order they may start. REG and TAGS answer for `image` artifacts
/// (the registry is asked once per tag); ALLOW is the project's `image` allow-list repositories.
pub fn graph(
    b: &saman::Blocking,
    found: &Found,
    req: &Request,
    facts: &TreeFacts,
    reg: &dyn Registry,
    tags: &mut TagDigests,
    allow: Vec<String>,
) -> villa::Result<Vec<Planned>> {
    let words = expand(&found.pack, req.words)?;
    let mut cx = Ctx {
        found,
        req,
        facts,
        reg,
        tags,
        allow,
        memo: BTreeMap::new(),
        images: BTreeMap::new(),
        stack: vec![],
        words: &words,
    };
    let mut planned = words
        .iter()
        .map(|w| plan_stage(b, &mut cx, w))
        .collect::<villa::Result<Vec<Planned>>>()?;
    count_dependents(&mut planned);
    Ok(planned)
}

/// The first pair of stages of PLANNED where one reads a file of LISTING (the frozen tree) that another writes, as the
/// typed reason to refuse the check; none: no such pair. A check freezes its tree once, and a stage's `writes` come back
/// to the worktree at its end, never to that frozen tree: the reader would read the file as it was before the writer ran,
/// and a `needs` edge does not change that. A reader's `inputs` say what it reads (none: the whole tree); a stage that
/// reads its own writes is no pair.
pub fn conflicts(planned: &[Planned], listing: &[(String, String)]) -> Option<Refusal> {
    planned
        .iter()
        .filter(|w| !w.job.writes.is_empty())
        .find_map(|w| {
            planned.iter().filter(|r| r.stage != w.stage).find_map(|r| {
                listing
                    .iter()
                    .map(|(p, _)| p.as_str())
                    .find(|p| {
                        w.job
                            .writes
                            .iter()
                            .any(|g| forseti::artifact::glob_ok(g, p))
                            && (r.inputs.is_empty()
                                || r.inputs.iter().any(|g| forseti::artifact::glob_match(g, p)))
                    })
                    .map(|p| Refusal::ReadsAWrite {
                        reader: r.stage.clone(),
                        writer: w.stage.clone(),
                        path: p.to_string(),
                    })
            })
        })
}

/// Each planned job learns how many jobs of its check wait for it, through every level of `needs` (a build before
/// nextest and conformance): the runner's jobserver gives its spare tokens to the job on the critical path first.
fn count_dependents(planned: &mut [Planned]) {
    let needs: BTreeMap<&str, &[String]> = planned
        .iter()
        .map(|p| (p.stage.as_str(), p.needs.as_slice()))
        .collect();
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for p in planned.iter() {
        let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut todo: Vec<&str> = p.needs.iter().map(String::as_str).collect();
        while let Some(n) = todo.pop() {
            if seen.insert(n)
                && let Some(more) = needs.get(n)
            {
                todo.extend(more.iter().map(String::as_str));
            }
        }
        for n in seen {
            *counts.entry(n.to_string()).or_default() += 1;
        }
    }
    for p in planned {
        p.job.derived.dependents = counts.get(&p.stage).copied().unwrap_or(0);
    }
}

/// The check's verdict: the worst of its stages (infra over fail over stopped over pass). A check without stages ran
/// nothing, so it has no result (infra), never a pass.
pub fn worst(stages: &[Verdict]) -> Verdict {
    let rank = |v: &Verdict| match v {
        Verdict::Pass => 0,
        Verdict::Stopped => 1,
        Verdict::Fail => 2,
        Verdict::Infra => 3,
    };
    stages
        .iter()
        .copied()
        .max_by_key(rank)
        .unwrap_or(Verdict::Infra)
}

/// A job's wire verdict from the scheduler's.
pub fn wire_verdict(v: &forseti::Verdict) -> Verdict {
    use forseti::Verdict as V;
    match v {
        V::Pass | V::Cached(_) => Verdict::Pass,
        V::Red | V::Crash | V::Timeout | V::Oom | V::Suspect(_) => Verdict::Fail,
        V::Infra(_) | V::Shed | V::ContentionOom => Verdict::Infra,
        V::Cancelled => Verdict::Stopped,
    }
}

/// The `rc=` word of a stage: its exit code, `no-result` for a stage that never reported (infra, stopped).
pub fn rc_text(v: Verdict, exit: Option<i32>) -> String {
    match v {
        Verdict::Pass => "0".into(),
        Verdict::Fail => exit.filter(|n| *n != 0).unwrap_or(1).to_string(),
        Verdict::Infra | Verdict::Stopped => "no-result".into(),
    }
}

/// `summary.txt`: one `STAGE rc=N` line per stage.
pub fn summary_lines(stages: &[(String, String)]) -> String {
    stages
        .iter()
        .map(|(s, rc)| format!("{s} rc={rc}\n"))
        .collect()
}

/// `jobs check --wait`'s exit code: 0 passed, 1 a red, 75 no result (infra or stopped).
pub fn exit_code(v: Verdict) -> i32 {
    match v {
        Verdict::Pass => 0,
        Verdict::Fail => 1,
        Verdict::Infra | Verdict::Stopped => 75,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::jobpack::{self, Source};
    use sleipnir::artifact::image::MapTree;
    use std::collections::BTreeMap;
    mod dirty_log;
    mod images;
    mod preset_fields;
    mod refused_stage;
    mod scope;
    mod scratch;

    /// The rows of LISTING as files of mode `100644`.
    fn files_of(listing: &[(String, String)]) -> Vec<TreeFile> {
        listing
            .iter()
            .map(|(p, b)| TreeFile::new(p.clone(), 0o100644, b.clone()))
            .collect()
    }

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const E: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn pack_text(digest: &str) -> String {
        format!(
            r#"jobs = 1
project = "hello"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{digest}"

[caches.ccache]
kind = "compiler"
sharing = "locked"
budget-gib = 2
env = {{ CCACHE_DIR = "{{cache:ccache}}" }}

[[artifact]]
name = "build"
kind = "command"
toolchain = "gcc"
caches = ["ccache"]
inputs = ["src/**"]
steps = [["make", "-C", "{{src}}", "O={{build}}"]]
keep = {{ from = "{{build}}", paths = ["runner"] }}

[[stage]]
name = "unit"
uses = [{{ artifact = "build", use = "ro" }}]
toolchain = "gcc"
run = ["{{art:build}}/runner", "{{rows}}"]
parser = "tap"
select = "args:{{name}}"
expect = {{ min-ran = 1 }}
class = "io-heavy"

[[stage]]
name = "lint"
toolchain = "gcc"
run = ["true"]
class = "light"

[[stage]]
name = "after"
toolchain = "gcc"
needs = ["lint"]
run = ["true"]

[[stage]]
name = "perf"
toolchain = "gcc"
lane = "timing"
run = ["true"]

[pipelines]
quick = ["lint", "unit"]
full = ["after", "unit", "perf"]
"#
        )
    }

    struct Text(String);

    impl Source for Text {
        fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(Some(self.0.clone()))
        }
        fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(Some(self.0.clone()))
        }
        fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(None)
        }
        fn presets(&self, _role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
            Ok(vec![])
        }
    }

    struct NoRegistry;

    impl Registry for NoRegistry {
        fn digest(&self, _: &str, _: &str) -> Option<String> {
            None
        }
    }

    fn found(b: &saman::Blocking, digest: &str) -> Found {
        jobpack::discover(b, Role::Author, &Text(pack_text(digest)))
            .unwrap()
            .unwrap()
    }

    fn words(w: &[&str]) -> Vec<Word> {
        w.iter().map(|x| parse_word(x)).collect()
    }

    fn plan_with(
        b: &saman::Blocking,
        f: &Found,
        role: Role,
        fresh: bool,
        stamp: &str,
        w: &[&str],
    ) -> villa::Result<Vec<Planned>> {
        plan_in(b, f, role, fresh, (stamp, None), w)
    }

    /// [`plan_with`] on a machine of STAMP whose `runners.image` is IMAGE.
    fn plan_in(
        b: &saman::Blocking,
        f: &Found,
        role: Role,
        fresh: bool,
        (stamp, image): (&str, Option<&str>),
        w: &[&str],
    ) -> villa::Result<Vec<Planned>> {
        plan_over(b, f, role, fresh, (stamp, image, None), w)
    }

    /// [`plan_in`] with Mac runners whose identity is MAC.
    fn plan_over(
        b: &saman::Blocking,
        f: &Found,
        role: Role,
        fresh: bool,
        (stamp, image, mac): (&str, Option<&str>, Option<&str>),
        w: &[&str],
    ) -> villa::Result<Vec<Planned>> {
        // a lock with one registry package: a fetch of the cargo preset reads it for its download list
        let lock = "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"1.0.0\"\n\
                    source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"abcd\"\n";
        let tree = MapTree(BTreeMap::from([
            ("src/a.c".to_string(), b"int main(){}".to_vec()),
            ("Cargo.lock".to_string(), lock.as_bytes().to_vec()),
        ]));
        let listing = vec![
            ("src/a.c".to_string(), "b1".to_string()),
            ("Cargo.lock".to_string(), "b2".to_string()),
        ];
        let facts = TreeFacts {
            tree_key: "tree-1",
            listing: &listing,
            files: &files_of(&listing),
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: stamp,
            mac,
            mac_needs: &mac_features(None, Some(serde_json::json!(["rust@1.95"]))),
            image,
            project: "p",
            arch: &|declared, _| declared.unwrap_or("x86_64").to_string(),
            tree: &tree,
        };
        let ws = words(w);
        graph(
            b,
            f,
            &Request {
                check: "c1",
                role,
                fresh,
                words: &ws,
                image: None,
            },
            &facts,
            &NoRegistry,
            &mut TagDigests::default(),
            vec![],
        )
    }

    /// `plan_with` for one stage with `--image REF`.
    fn plan_image(
        b: &saman::Blocking,
        f: &Found,
        image: &str,
        w: &[&str],
    ) -> villa::Result<Vec<Planned>> {
        // a lock with one registry package: a fetch of the cargo preset reads it for its download list
        let lock = "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"1.0.0\"\n\
                    source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"abcd\"\n";
        let tree = MapTree(BTreeMap::from([
            ("src/a.c".to_string(), b"int main(){}".to_vec()),
            ("Cargo.lock".to_string(), lock.as_bytes().to_vec()),
        ]));
        let listing = vec![
            ("src/a.c".to_string(), "b1".to_string()),
            ("Cargo.lock".to_string(), "b2".to_string()),
        ];
        let facts = TreeFacts {
            tree_key: "tree-1",
            listing: &listing,
            files: &files_of(&listing),
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: "s",
            mac: None,
            mac_needs: &mac_features(None, None),
            image: None,
            project: "p",
            arch: &|declared, _| declared.unwrap_or("x86_64").to_string(),
            tree: &tree,
        };
        let ws = words(w);
        graph(
            b,
            f,
            &Request {
                check: "c1",
                role: Role::Author,
                fresh: false,
                words: &ws,
                image: Some(image),
            },
            &facts,
            &NoRegistry,
            &mut TagDigests::default(),
            vec![],
        )
    }

    /// [D] pure (Task 31): `--image NAME@sha256:HEX` replaces the toolchain image of a stage: the job runs the given
    /// image, and its identity and toolchain follow the digest. A reference with no digest is refused.
    #[test]
    fn an_image_override_replaces_the_stage_toolchain_and_changes_its_identity() {
        saman::entry(|b| {
            let f = found(b, D);
            let by = format!("ci-x@sha256:{E}");
            let o = plan_image(b, &f, &by, &["unit"]).unwrap();
            let base = plan(b, &["unit"]);
            assert_eq!(o[0].image.as_deref(), Some(by.as_str()));
            // the artifact the stage uses is built in the override too, so its key is another
            assert_ne!(o[0].job.artifacts[0].key, base[0].job.artifacts[0].key);
            assert_eq!(
                o[0].job.derived.toolchain.as_deref(),
                Some(format!("sha256:{E}").as_str())
            );
            assert_ne!(o[0].job.identity, base[0].job.identity);
            // the same override twice is one identity
            assert_eq!(
                plan_image(b, &f, &by, &["unit"]).unwrap()[0].job.identity,
                o[0].job.identity
            );
            let e = plan_image(b, &f, "ci-x:latest", &["unit"]).unwrap_err();
            assert!(e.to_string().contains("@sha256:"), "{e}");
        })
        .unwrap();
    }

    /// A pack whose stage `lint` runs in the image artifact `ci`, built from `.drgnx/Containerfile`.
    const IMAGE_PACK: &str = r#"jobs = 1
project = "hello"

[toolchains.ci]
image = { artifact = "ci" }

[[artifact]]
name = "ci"
kind = "image"
dir = ".drgnx"
path = ".drgnx/Containerfile"
inputs = [".drgnx/Containerfile"]

[[stage]]
name = "lint"
toolchain = "ci"
run = ["true"]
"#;

    /// [D] pure (placement spec §11 M2): a `FROM` that names its base by digest makes the base an input of the image's
    /// build: an `image` artifact used as `base`, keyed by the digest, whose build is a pull of that digest checked against
    /// the project's list. A `FROM` by tag or by a stage name is no input.
    #[test]
    fn a_from_digest_is_a_pull_input() {
        saman::entry(|b2| {
        let f = jobpack::discover(b2, Role::Author, &Text(IMAGE_PACK.into()))
            .unwrap()
            .unwrap();
        let cf = format!(
            "FROM --platform=linux/amd64 registry.example/fedora@sha256:{D} AS base\nRUN true\nFROM base\n\
             from registry.example/fedora:45\n"
        );
        let tree = MapTree(BTreeMap::from([(
            ".drgnx/Containerfile".to_string(),
            cf.into_bytes(),
        )]));
        let listing = vec![(".drgnx/Containerfile".to_string(), "b1".to_string())];
        let facts = TreeFacts {
            tree_key: "tree-1",
            listing: &listing,
            files: &files_of(&listing),
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: "s",
            mac: None,
            mac_needs: &mac_features(None, None),
            image: None,
            project: "p",
            arch: &|declared, _| declared.unwrap_or("x86_64").to_string(),
            tree: &tree,
        };
        let ws = words(&["lint"]);
        let allow = vec![format!("sha256:{E}")];
        let p = graph(b2,
            &f,
            &Request {
                check: "c1",
                role: Role::Author,
                fresh: false,
                words: &ws,
                image: None,
            },
            &facts,
            &NoRegistry,
            &mut TagDigests::default(),
            allow.clone(),
        )
        .unwrap();
        let image = &p[0].job.artifacts[0];
        let build = image.build.as_ref().expect("the image's build");
        let bases: Vec<&ArtifactUse> = build
            .artifacts
            .iter()
            .filter(|u| u.use_ == "base")
            .collect();
        assert_eq!(
            bases.len(),
            1,
            "one FROM names a digest: {:?}",
            build.artifacts
        );
        assert_eq!(
            (bases[0].kind.as_str(), bases[0].key.0.as_str()),
            ("image", D)
        );
        let pull = bases[0]
            .build
            .as_ref()
            .and_then(|s| s.derived.build.as_ref())
            .and_then(|b| b.image.as_ref())
            .expect("a pull");
        let digest = format!("sha256:{D}");
        assert_eq!(
            (pull.repo.as_str(), pull.digest.as_deref(), &pull.allow),
            ("registry.example/fedora", Some(digest.as_str()), &allow)
        );
    }).unwrap();
    }

    /// [D] pure (runners rebuild, item 1; the latent bug of the old whole-stage reuse: a stage's `env` was in no
    /// identity, so a stage whose `env` changed was reused): the stage's one identity is built once in the plan, from the
    /// resolved canon, so a changed `env`, a role or an environment stamp is another identity, and the same plan twice
    /// is one
    #[test]
    fn a_stage_whose_env_changed_has_another_stage_id() {
        saman::entry(|b| {
            let id = |env: &str, role: Role, stamp: &str| {
                let text = pack_text(D).replace(
                    "run = [\"true\"]\nclass = \"light\"",
                    &format!("run = [\"true\"]\nclass = \"light\"\nenv = {{ A = \"{env}\" }}"),
                );
                let f = jobpack::discover(b, role, &Text(text)).unwrap().unwrap();
                plan_with(b, &f, role, false, stamp, &["lint"]).unwrap()[0]
                    .job
                    .stage_id
                    .clone()
            };
            let base = id("1", Role::Author, "stamp-a");
            assert_eq!(base.stage, "lint");
            assert_eq!(base.role, Role::Author);
            assert_eq!(base.digest(), id("1", Role::Author, "stamp-a").digest());
            assert_ne!(base.digest(), id("2", Role::Author, "stamp-a").digest());
            assert_ne!(base.digest(), id("1", Role::Gate, "stamp-a").digest());
            assert_ne!(base.digest(), id("1", Role::Author, "stamp-b").digest());
            assert!(!base.digest().is_empty());
        })
        .unwrap();
    }

    fn plan(b: &saman::Blocking, w: &[&str]) -> Vec<Planned> {
        plan_with(b, &found(b, D), Role::Author, false, "stamp-a", w).unwrap()
    }

    fn names(p: &[Planned]) -> Vec<&str> {
        p.iter().map(|x| x.stage.as_str()).collect()
    }

    /// [D] (step 9: the preset's report was read nowhere: the junit parser read the log, and its outputs reached no
    /// runner, so cmake's test stage never saw the build stage's `build/`) a stage carries its preset's report and its
    /// declared outputs to the runner; a stage whose preset names none carries none
    #[test]
    fn a_stage_carries_its_presets_report_and_outputs() {
        saman::entry(|b| {
        let text = pack_text(D).replace(
            "[pipelines]",
            "[[stage]]\nname = \"py\"\npreset = \"python\"\ntoolchain = \"gcc\"\nrun = [\"pytest\"]\n\n[pipelines]",
        );
        let f = jobpack::discover(b, Role::Author, &Text(text))
            .unwrap()
            .unwrap();
        let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["py", "lint"]).unwrap();
        let of = |s: &str| {
            p.iter()
                .find(|x| x.stage == s)
                .unwrap()
                .job
                .derived
                .report
                .clone()
        };
        assert_eq!(of("py").as_deref(), Some("junit.xml"));
        assert_eq!(of("lint"), None);
        let outs = |s: &str| -> Vec<(String, String)> {
            let j = &p.iter().find(|x| x.stage == s).unwrap().job;
            j.derived
                .outputs
                .iter()
                .map(|o| (o.name.clone(), o.path.clone()))
                .collect()
        };
        assert_eq!(outs("py"), [("venv".to_string(), ".venv".to_string())]);
        assert!(outs("lint").is_empty());
    }).unwrap();
    }

    /// [D] (the preset's `[units]` and `parser` reached no job) a split stage lists its preset's units, and a stage with
    /// rows reads them with its preset's parser, so a run whose filter names no test ran no row and is no pass; the
    /// stage's own `parser` wins
    #[test]
    fn a_split_stage_carries_its_presets_units_and_parser() {
        saman::entry(|b| {
            let stage = |name: &str, more: &str| {
                format!(
                    "[[stage]]\nname = \"{name}\"\npreset = \"go\"\ntoolchain = \"gcc\"\nrun = [\"t\", \"{{rows}}\"]\n\
                     split = \"units\"\nselect = \"args:{{name}}\"\n{more}\n"
                )
            };
            let text = pack_text(D).replace(
                "[pipelines]",
                &format!(
                    "{}{}[pipelines]",
                    stage("go", ""),
                    stage("quiet", "parser = \"exit\"")
                ),
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let p = plan_with(
                b,
                &f,
                Role::Author,
                false,
                "stamp-a",
                &["go=nothing", "quiet"],
            )
            .unwrap();
            let job = |s: &str| p.iter().find(|x| x.stage == s).unwrap().job.clone();
            let go = job("go");
            let units = go.units.unwrap();
            assert_eq!(units.list[..2], ["go", "list"]);
            assert_eq!(units.dialect.as_deref(), Some("args:{dir}"));
            assert!(go.stage_id.needs_listing());
            assert_eq!((go.suite.unwrap().parser.as_str(), &*go.kind), ("junit", "test"));
            let quiet = job("quiet");
            assert_eq!(
                (quiet.suite.unwrap().parser.as_str(), &*quiet.kind),
                ("exit", "check")
            );
        })
        .unwrap();
    }

    /// The test pack with STAGES added to it.
    fn added(b: &saman::Blocking, stages: &str) -> Found {
        let text = pack_text(D)
            .replace("jobs = 1\n", "jobs = 2\n")
            .replace("[pipelines]", &format!("{stages}\n[pipelines]"));
        jobpack::discover(b, Role::Author, &Text(text))
            .unwrap()
            .unwrap()
    }

    /// The plan of WORDS over the test pack with STAGES added to it.
    fn plan_added(b: &saman::Blocking, stages: &str, w: &[&str]) -> villa::Result<Vec<Planned>> {
        plan_with(b, &added(b, stages), Role::Author, false, "stamp-a", w)
    }

    /// A stage for a Mac and the same stage for Linux, added to the test pack.
    const BOTH_OS: &str = "[[stage]]\nname = \"mac\"\nos = \"macos\"\nrun = [\"true\"]\nparser = \"exit\"\n\n\
                           [[stage]]\nname = \"lin\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nparser = \"exit\"\n";

    /// [D] pure: a Mac stage's pass is keyed by the Macs' build tools, never by the hub's: a Linux pass answers none, a
    /// Mac with other tools answers none, and the job is placed only on a Mac with those tools. With no one identity, the
    /// stage runs and records nothing.
    #[test]
    fn a_mac_stage_is_keyed_by_the_macs_tools_or_records_nothing() {
        saman::entry(|b| {
            let f = added(b, BOTH_OS);
            let plan = |stamp: &str, mac: Option<&str>, stage: &str| {
                let image = Some("registry.example/own:latest");
                plan_over(b, &f, Role::Author, false, (stamp, image, mac), &[stage])
                    .unwrap()
                    .remove(0)
            };
            let a = plan("stamp-a", Some("mac-id:a"), "mac");
            assert!(!a.job.identity.is_empty(), "{:?}", a.note);
            // the hub's own machine is no part of it
            assert_eq!(
                plan("stamp-b", Some("mac-id:a"), "mac").job.identity,
                a.job.identity
            );
            assert_ne!(
                plan("stamp-a", Some("mac-id:b"), "mac").job.identity,
                a.job.identity
            );
            assert_ne!(
                plan("stamp-a", Some("mac-id:a"), "lin").job.identity,
                a.job.identity
            );
            assert_eq!(a.job.os, forseti::Os::Macos);
            assert_eq!(a.job.stage_id.arch, "aarch64");
            // what the project names for its Macs is asked of the Mac's stage, and of no other
            assert!(
                !plan("stamp-a", Some("mac-id:a"), "lin")
                    .job
                    .features
                    .iter()
                    .any(|x| x.starts_with("tool:"))
            );
            for want in ["mac-id:a", "xcode-clt", "tool:rust@1.95"] {
                assert!(
                    a.job.features.iter().any(|x| x == want),
                    "{:?}",
                    a.job.features
                );
            }
            assert!(a.image.is_none());
            // only a check that has a Mac stage waits for the Macs
            assert!(mac::asks_mac(&f.pack, &words(&["mac"])));
            assert!(!mac::asks_mac(&f.pack, &words(&["lin"])));
            let none = plan("stamp-a", None, "mac");
            assert_eq!(none.job.identity, "");
            assert!(none.job.units.is_none());
            assert!(
                none.note
                    .as_deref()
                    .is_some_and(|n| n.contains("no pass is recorded")),
                "{:?}",
                none.note
            );
            assert_eq!(none.job.os, forseti::Os::Macos);
        })
        .unwrap();
    }

    /// [D] pure: a field that a Mac cannot honour, and whose absence could change what a pass means, refuses the stage
    /// with the field's name.
    #[test]
    fn a_mac_stage_with_a_field_a_mac_cannot_give_is_refused() {
        saman::entry(|b| {
            for (field, extra) in [
                ("git", "git = \"ro\""),
                ("inputs", "inputs = [\"src/**\"]"),
                ("uses", "uses = [{ artifact = \"build\", use = \"ro\" }]"),
                (
                    "outputs-mode",
                    "outputs-share = \"s\"\noutputs-mode = \"scratch\"",
                ),
            ] {
                let stage = format!(
                    "[[stage]]\nname = \"mac\"\nos = \"macos\"\nrun = [\"true\"]\nparser = \"exit\"\n{extra}\n"
                );
                let e = plan_over(
                    b,
                    &added(b, &stage),
                    Role::Author,
                    false,
                    ("s", None, Some("mac-id:a")),
                    &["mac"],
                )
                .err()
                .unwrap_or_else(|| panic!("`{field}` was not refused"));
                assert!(
                    e.message().contains(&format!("`{field}`")) && e.message().contains("Mac"),
                    "{field}: {e}"
                );
            }
        })
        .unwrap();
    }

    /// [D] pure: the key of a Linux stage is the one it was before the Mac stages: a change here drops every pass
    /// record of every project.
    #[test]
    fn a_linux_stages_key_is_the_one_it_was() {
        saman::entry(|b| {
            let f = added(b, BOTH_OS);
            let p = plan_over(
                b,
                &f,
                Role::Author,
                false,
                ("stamp-a", None, Some("mac-id:a")),
                &["lin"],
            )
            .unwrap()
            .remove(0);
            assert_eq!(
                p.job.identity,
                "da19d323eb2c97344ce2638e47e1c52115f1bf549d0d266d1078383545b8e399"
            );
            assert_eq!(p.job.os, forseti::Os::Linux);
        })
        .unwrap();
    }

    /// [D] pure: a stage with a report passes only when it ran a row, also when its pack says nothing of it; the pack's own
    /// number wins. No default: a stage that only exits, one selector given to several stages (a shard may have no row of
    /// it: the check as a whole needs one), and a stage that runs a part of its units (a unit may have no tests).
    #[test]
    fn a_stage_with_a_report_expects_a_row_unless_it_is_a_shard_of_a_selection() {
        saman::entry(|b| {
            let stage = |name: &str, more: &str| {
                format!(
                    "[[stage]]\nname = \"{name}\"\ntoolchain = \"gcc\"\nrun = [\"t\", \"{{rows}}\"]\nselect = \"args:{{name}}\"\n{more}\n"
                )
            };
            let stages = [
                stage("s1", "parser = \"tap\""),
                stage("s2", "parser = \"tap\""),
                stage("own", "parser = \"tap\"\nexpect = { min-ran = 7 }"),
                stage("exits", "parser = \"exit\""),
                "[[stage]]\nname = \"part\"\npreset = \"go\"\ntoolchain = \"gcc\"\nrun = [\"t\", \"{rows}\"]\nsplit = \"units\"\n"
                    .to_string(),
            ]
            .concat();
            for (word, want) in [
                (&["s1"][..], Some(1)),
                (&["s1=typo"], Some(1)),
                (&["s1=a", "s2=a"], None),
                (&["own"], Some(7)),
                (&["exits"], None),
                (&["part"], None),
            ] {
                let p = plan_added(b, &stages, word).unwrap();
                assert_eq!(p[0].job.expect.min_ran, want, "{word:?}");
            }
        })
        .unwrap();
    }

    /// [D] pure: a stage that selects no rows and names a parser, or how many rows it must show, has its rows read, so its
    /// `min-ran` counts. A build of a preset that has a report is not one: it writes none, and its exit code decides.
    #[test]
    fn a_stage_with_a_parser_and_no_selector_has_its_rows_read() {
        saman::entry(|b| {
            let stage = |name: &str, more: &str| {
                format!(
                    "[[stage]]\nname = \"{name}\"\ntoolchain = \"gcc\"\nrun = [\"t\"]\n{more}\n"
                )
            };
            let stages = [
                stage("own", "parser = \"tap\""),
                stage("shows", "preset = \"cargo\"\nexpect = { min-ran = 3 }"),
                stage("compile", "preset = \"cargo\""),
                stage("exits", "preset = \"cargo\"\nparser = \"exit\""),
            ]
            .concat();
            for (word, parser, min) in [
                ("own", Some("tap"), Some(1)),
                ("shows", Some("junit"), Some(3)),
                ("compile", None, None),
                ("exits", None, None),
            ] {
                let p = plan_added(b, &stages, &[word]).unwrap();
                let job = &p[0].job;
                let read = job.suite.as_ref().map(|s| s.parser.as_str());
                assert_eq!((read, job.expect.min_ran), (parser, min), "{word}");
            }
        })
        .unwrap();
    }

    /// [D] pure: `keep-going = true` of a stage reaches its unit cache; a stage that does not say it does not claim it.
    #[test]
    fn a_stage_says_that_a_red_run_runs_every_test() {
        saman::entry(|b| {
            let stage = |name: &str, more: &str| {
                format!(
                    "[[stage]]\nname = \"{name}\"\npreset = \"go\"\ntoolchain = \"gcc\"\nrun = [\"t\", \"{{rows}}\"]\nsplit = \"units\"\n{more}\n"
                )
            };
            let stages = [
                stage("goes-on", "keep-going = true"),
                stage("stops", "keep-going = false"),
                stage("silent", ""),
            ]
            .concat();
            for (word, want) in [("goes-on", true), ("stops", false), ("silent", false)] {
                let p = plan_added(b, &stages, &[word]).unwrap();
                let units = p[0].job.units.as_ref().unwrap();
                assert_eq!(units.keep_going, want, "{word}");
            }
        })
        .unwrap();
    }

    /// [D] pure: a traced stage that lists units is refused by name: its key does not hold the set of the listed units, so a
    /// listing that lost a unit would pass. A traced stage with no listing is as it was. (The pack's own refusal of recorded
    /// keys is taken out here: they are off until after v1.)
    #[test]
    fn a_traced_stage_that_lists_units_is_refused() {
        saman::entry(|b| {
            let stage = |more: &str| {
                format!(
                    "[[stage]]\nname = \"watched\"\npreset = \"cargo\"\ntoolchain = \"gcc\"\nrun = [\"t\", \"{{rows}}\"]\ntrace = true\n{more}\n"
                )
            };
            let plan = |more: &str| {
                let mut f = added(b, &stage(more));
                f.pack.refusals.clear();
                plan_with(b, &f, Role::Author, false, "stamp-a", &["watched"])
            };
            let e = plan("split = \"units\"").err().map(|e| e.to_string());
            assert!(
                e.as_deref().is_some_and(|e| e.contains("`watched`")
                    && e.contains("`trace = true`")
                    && e.contains("units")),
                "{e:?}"
            );
            assert!(plan("").is_ok());
        })
        .unwrap();
    }

    /// [D] (the flip's write-back stages: `fix`, `lock`, `schema`) a stage's `writes` and `outputs` reach
    /// its job: the globs of the files whose changes come back as a patch, and the files that come back whole; a stage that
    /// names none carries none
    #[test]
    fn a_stage_carries_its_declared_writes_and_outputs() {
        saman::entry(|b| {
            let text = pack_text(D).replace(
                "[pipelines]",
                "[[stage]]\nname = \"fixer\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\n\
                 writes = [\"Cargo.lock\", \"**/*.rs\"]\noutputs = [\"fix-report.json\"]\n\n[pipelines]",
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["fixer", "lint"]).unwrap();
            let job = |s: &str| p.iter().find(|x| x.stage == s).unwrap().job.clone();
            assert_eq!(job("fixer").writes, ["Cargo.lock", "**/*.rs"]);
            assert_eq!(job("fixer").outputs, ["fix-report.json"]);
            assert!(job("lint").writes.is_empty());
        })
        .unwrap();
    }

    /// [D] (runner faults 6: `xtask-bin` ran beside `lock` in one check and built with the old Cargo.lock) a stage that
    /// reads a file another stage of the same check writes is refused, the pair and the file named: a reader with
    /// `inputs` that match the file, a reader with no `inputs` (the whole tree), with or without a `needs` edge; a reader
    /// whose `inputs` miss the written files, and a writer alone, are no pair
    #[test]
    fn a_stage_that_reads_what_another_stage_of_the_check_writes_is_refused_by_name() {
        saman::entry(|b| {
            let text = pack_text(D).replace(
                "[pipelines]",
                "[[stage]]\nname = \"lock\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nclass = \"light\"\n\
                 writes = [\"Cargo.lock\", \"**/Cargo.lock\"]\n\n\
                 [[stage]]\nname = \"xb\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\ninputs = [\"Cargo.lock\", \"src/**\"]\n\n\
                 [[stage]]\nname = \"xb-after\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nneeds = [\"lock\"]\n\
                 inputs = [\"Cargo.*\"]\n\n\
                 [[stage]]\nname = \"src-only\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\ninputs = [\"src/**\"]\n\n\
                 [pipelines]",
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let listing = vec![
                ("src/a.c".to_string(), "b1".to_string()),
                ("Cargo.lock".to_string(), "b2".to_string()),
            ];
            let refused = |w: &[&str]| {
                let p = plan_with(b, &f, Role::Author, false, "stamp-a", w).unwrap();
                conflicts(&p, &listing)
            };
            let pair = |reader: &str| {
                Some(Refusal::ReadsAWrite {
                    reader: reader.into(),
                    writer: "lock".into(),
                    path: "Cargo.lock".into(),
                })
            };
            assert_eq!(refused(&["lock", "xb"]), pair("xb"));
            assert_eq!(refused(&["xb", "lock"]), pair("xb"));
            assert_eq!(refused(&["lock", "lint"]), pair("lint"), "no inputs: the whole tree");
            assert_eq!(refused(&["xb-after"]), pair("xb-after"), "needs pulls the writer in");
            assert_eq!(refused(&["lock", "src-only"]), None);
            assert_eq!(refused(&["lock"]), None);
            assert_eq!(refused(&["xb", "lint"]), None);
            let words = pair("xb").unwrap().to_string();
            assert!(
                words.contains("`xb`") && words.contains("`lock`") && words.contains("`Cargo.lock`"),
                "{words}"
            );
        })
        .unwrap();
    }

    /// [D] (runner disk spec §5.3) a stage's cache that its preset declares too takes the preset's `size-env` (the
    /// tool's own size limit); a cache the preset doesn't declare has none
    #[test]
    fn a_pack_cache_takes_its_presets_size_env() {
        saman::entry(|b| {
        let text = pack_text(D).replace(
            "[pipelines]",
            "[caches.sccache]\nkind = \"compiler\"\n\n[[stage]]\nname = \"rs\"\npreset = \"cargo\"\ntoolchain = \"gcc\"\n\
             caches = [\"sccache\", \"ccache\"]\nrun = [\"true\"]\n\n[pipelines]",
        );
        let f = jobpack::discover(b, Role::Author, &Text(text))
            .unwrap()
            .unwrap();
        let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["rs"]).unwrap();
        let caches = &p
            .iter()
            .find(|x| x.stage == "rs")
            .unwrap()
            .job
            .derived
            .caches;
        let size_env = |n: &str| {
            caches
                .iter()
                .find(|c| c.name == n)
                .unwrap_or_else(|| panic!("{n} in {caches:?}"))
                .size_env
                .clone()
        };
        assert_eq!(size_env("sccache").as_deref(), Some("SCCACHE_CACHE_SIZE"));
        assert_eq!(size_env("ccache"), None);
    }).unwrap();
    }

    /// [D] (the install proof ipf10: no build or nextest job took part in the machine's jobserver, so the pool, its
    /// restart and the `parallel` record never ran on a real check) a stage on the `cargo` preset takes part in the
    /// jobserver, and a stage on no preset does not.
    #[test]
    fn a_cargo_stage_takes_part_in_the_machines_jobserver() {
        saman::entry(|b| {
            let text = pack_text(D).replace(
                "[pipelines]",
                "[[stage]]\nname = \"rs\"\npreset = \"cargo\"\ntoolchain = \"gcc\"\nrun = [\"cargo\", \"build\", \"-j\", \"{jobs}\"]\n\n[pipelines]",
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["rs", "lint"]).unwrap();
            let on = |s: &str| p.iter().find(|x| x.stage == s).unwrap().job.derived.jobserver;
            assert!(on("rs"), "a cargo stage is in the jobserver");
            assert!(!on("lint"), "a stage on no preset is not");
        })
        .unwrap();
    }

    /// [D] (w5f gate step 2: the real path's stage said `machine = "rone"` and was placed here) a stage's `machine`
    /// pins its job to that runner, `local` to this machine; a stage without one goes anywhere allowed
    #[test]
    fn a_stages_machine_pins_its_job() {
        saman::entry(|b| {
        use crate::runners::queue::Machine;
        let text = pack_text(D).replace(
            "[pipelines]",
            "[[stage]]\nname = \"there\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nmachine = \"rone\"\n\n\
             [[stage]]\nname = \"here\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nmachine = \"local\"\n\n[pipelines]",
        );
        let f = jobpack::discover(b, Role::Author, &Text(text))
            .unwrap()
            .unwrap();
        let p = plan_with(b,
            &f,
            Role::Author,
            false,
            "stamp-a",
            &["there", "here", "lint"],
        )
        .unwrap();
        let pin = |s: &str| p.iter().find(|x| x.stage == s).unwrap().job.pinned();
        assert_eq!(pin("there"), Machine::Runner("rone".into()));
        assert_eq!(pin("here"), Machine::Local);
        assert_eq!(pin("lint"), Machine::Auto);
    }).unwrap();
    }

    /// [D] pure
    #[test]
    fn a_word_is_a_stage_or_stage_equals_selector() {
        assert_eq!(
            parse_word("unit"),
            Word {
                stage: "unit".into(),
                select: None
            }
        );
        assert_eq!(
            parse_word("unit=a,b"),
            Word {
                stage: "unit".into(),
                select: Some("a,b".into())
            }
        );
    }

    /// [D] pure
    #[test]
    fn pipelines_expand_and_needs_come_first_once_each() {
        saman::entry(|b| {
            let f = found(b, D);
            let got = expand(&f.pack, &words(&["full", "lint"])).unwrap();
            let stages: Vec<&str> = got.iter().map(|w| w.stage.as_str()).collect();
            // `after` needs `lint`; `lint` is named again and runs once
            assert_eq!(stages, ["lint", "after", "unit", "perf"]);
        })
        .unwrap();
    }

    /// [D] pure: a pipeline with no stage is refused by its name: a check of it would run nothing.
    #[test]
    fn a_pipeline_with_no_stage_is_refused() {
        saman::entry(|b| {
            let mut f = found(b, D);
            for p in f.pack.pipelines.iter_mut().filter(|p| p.name == "quick") {
                p.stages.clear();
            }
            let e = expand(&f.pack, &words(&["lint", "quick"])).err();
            assert_eq!(
                e.map(|e| e.to_string()).as_deref(),
                Some("the pipeline `quick` has no stage: nothing would run")
            );
        })
        .unwrap();
    }

    /// [D] pure (F14): a selector on a pipeline goes to every stage of it, and to none of the stages they need.
    #[test]
    fn a_selector_on_a_pipeline_goes_to_every_stage_of_it() {
        saman::entry(|b| {
            let f = found(b, D);
            let got = expand(&f.pack, &[parse_word("quick=a*")]).unwrap();
            let sel: Vec<(&str, Option<&str>)> = got
                .iter()
                .map(|w| (w.stage.as_str(), w.select.as_deref()))
                .collect();
            assert_eq!(sel, [("lint", Some("a*")), ("unit", Some("a*"))]);
            let got = expand(&f.pack, &[parse_word("full=a*")]).unwrap();
            let after = got.iter().find(|w| w.stage == "after").unwrap();
            assert_eq!(after.select.as_deref(), Some("a*"));
        })
        .unwrap();
    }

    /// [D] pure (2026-12-22: `conformance=A conformance=B` ran the rows of A only, and the check was green): a stage named
    /// with two selections runs the rows of both, once each; two expressions are refused with the stage and both named.
    #[test]
    fn a_stage_named_twice_runs_the_rows_of_both_words() {
        saman::entry(|b| {
            let f = found(b, D);
            let of = |w: &[&str]| {
                let words: Vec<Word> = w.iter().map(|w| parse_word(w)).collect();
                expand(&f.pack, &words)
            };
            let unit = |w: &[&str]| {
                let got = of(w).unwrap();
                let mut units = got.into_iter().filter(|w| w.stage == "unit");
                let one = units.next().unwrap();
                assert_eq!(units.next(), None, "one job for the stage");
                one.select
            };
            assert_eq!(unit(&["unit=a/*", "unit=b/*"]).as_deref(), Some("a/*,b/*"));
            assert_eq!(unit(&["unit=a,b", "unit=b,c"]).as_deref(), Some("a,b,c"));
            assert_eq!(unit(&["unit=a", "unit=a"]).as_deref(), Some("a"));
            assert_eq!(unit(&["quick=a*", "unit=b"]).as_deref(), Some("a*,b"));
            assert_eq!(
                unit(&["unit=test(x)", "unit=test(x)"]).as_deref(),
                Some("test(x)")
            );
            let e = of(&["unit=test(x)", "unit=test(y)"])
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("`unit`") && e.contains("test(x)") && e.contains("test(y)"),
                "{e}"
            );
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn an_unknown_word_names_the_stages_there_are() {
        saman::entry(|b| {
            let f = found(b, D);
            let e = expand(&f.pack, &words(&["nope"])).unwrap_err().to_string();
            assert!(
                e.contains("nope") && e.contains("unit") && e.contains("quick"),
                "{e}"
            );
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn stages_run_in_parallel_when_needs_allow() {
        saman::entry(|b| {
            let p = plan(b, &["lint", "unit", "after"]);
            let by = |s: &str| p.iter().find(|x| x.stage == s).unwrap();
            // unit needs nothing but its artifact: it does not wait for lint
            assert!(by("unit").needs.is_empty());
            assert!(by("lint").needs.is_empty());
            assert_eq!(by("after").needs, ["lint"]);
            // and the order lists a need before its stage
            let at = |s: &str| names(&p).iter().position(|n| *n == s).unwrap();
            assert!(at("lint") < at("after"));
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_selection_goes_through_the_stages_dialect_as_one_item() {
        saman::entry(|b| {
            let all = plan(b, &["unit"]);
            assert!(
                !all[0].argv.iter().any(|a| a == "{rows}"),
                "no selection: no selector item, the stage runs whole: {:?}",
                all[0].argv
            );
            let some = plan(b, &["unit=a,b"]);
            assert!(
                some[0].argv.iter().any(|a| a == "{rows}"),
                "{:?}",
                some[0].argv
            );
            let suite = some[0].job.derived.dialect.clone();
            assert_eq!(suite.as_deref(), Some("args"));
            assert_eq!(some[0].select.as_deref(), Some("a,b"));
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_selection_a_dialect_refuses_is_refused_at_submit() {
        saman::entry(|b| {
            let f = found(b, D);
            let e = plan_with(b, &f, Role::Author, false, "s", &["unit=--exact"])
                .unwrap_err()
                .to_string();
            assert!(e.contains("--exact"), "{e}");
            // a stage with no dialect takes no selection
            let e = plan_with(b, &f, Role::Author, false, "s", &["lint=a"])
                .unwrap_err()
                .to_string();
            assert!(e.contains("lint"), "{e}");
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_stage_that_uses_an_artifact_carries_its_key_and_how_to_build_it() {
        saman::entry(|b2| {
            let p = plan(b2, &["unit"]);
            let u = &p[0].job.artifacts;
            assert_eq!(u.len(), 1);
            assert_eq!((u[0].name.as_str(), u[0].use_.as_str()), ("build", "ro"));
            let b = u[0].build.as_ref().expect("a build spec");
            let build = b.derived.build.as_ref().expect("what it builds");
            assert_eq!(build.key, u[0].key);
            assert_eq!(build.steps[0][0], "make");
            // the cache the artifact's job uses is resolved: locked, budgeted, its variables pointing at it
            let c = &b.derived.caches[0];
            assert_eq!(c.sharing, forseti::caches::Sharing::Locked);
            assert_eq!(c.budget_gib, Some(2));
            assert!(
                c.env
                    .iter()
                    .any(|(k, v)| k == "CCACHE_DIR" && v == &c.inside)
            );
        })
        .unwrap();
    }

    /// [D] pure (the load check of a grammar runs a sandbox, and a runner's container allows one only on the `sandbox`
    /// feature): an artifact that declares `features` has them in the spec of its build, as a stage has them in its job;
    /// one that declares none has none
    #[test]
    fn an_artifacts_features_are_the_features_of_its_build() {
        saman::entry(|b| {
            let text = pack_text(D).replace(
                "caches = [\"ccache\"]\ninputs = [\"src/**\"]",
                "caches = [\"ccache\"]\nfeatures = [\"sandbox\"]\ninputs = [\"src/**\"]",
            );
            assert!(
                text.contains("features = [\"sandbox\"]"),
                "the fixture changed"
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["unit"]).unwrap();
            let build = p[0].job.artifacts[0].build.as_ref().expect("a build spec");
            assert_eq!(build.features, ["sandbox"]);
            let plain = plan(b, &["unit"]);
            let build = plain[0].job.artifacts[0]
                .build
                .as_ref()
                .expect("a build spec");
            assert!(build.features.is_empty(), "{:?}", build.features);
        })
        .unwrap();
    }

    /// [D] pure (proof run ipf8: `conformance-bin` ran a whole cargo build in a container of one core on a 24-core machine,
    /// 22 minutes and more): the job that builds an artifact is sized as a stage's job is: the range 1 up to what the machine
    /// gives when the pack names none, and the pack's own `cores` range when it names one.
    #[test]
    fn an_artifacts_build_is_sized_in_cores_as_a_stage_is() {
        saman::entry(|b| {
            let p = plan(b, &["unit"]);
            let build = p[0].job.artifacts[0].build.as_ref().expect("a build spec");
            let stage = cores_range(p[0].job.cores);
            assert_eq!(
                (build.cores.min, build.cores.max),
                (stage.min, stage.max),
                "an artifact with no `cores` has the range of a stage with none"
            );
            assert!(build.cores.max > 1, "{:?}", build.cores);
            let text = pack_text(D).replace(
                "caches = [\"ccache\"]\ninputs = [\"src/**\"]",
                "caches = [\"ccache\"]\ncores = [4, 8]\ninputs = [\"src/**\"]",
            );
            assert!(text.contains("cores = [4, 8]"), "the fixture changed");
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let p = plan_with(b, &f, Role::Author, false, "stamp-a", &["unit"]).unwrap();
            let build = p[0].job.artifacts[0].build.as_ref().expect("a build spec");
            assert_eq!((build.cores.min, build.cores.max), (4, 8));
        })
        .unwrap();
    }

    /// Runs the cargo preset's `used-report` over `cargo ARGS` with a fake `cargo` (which prints what the real one prints
    /// with the message format: two units, one fresh, a build script's run, and a line that is no unit) and the real
    /// `jq`: the exit code, the arguments the fake got, the lines of `used-units` and the log. The fake says SAYS last and
    /// ends with EXIT.
    fn used_report_run(
        b: &saman::Blocking,
        args: &[&str],
        exit: &str,
        says: &str,
    ) -> (Option<i32>, String, Vec<String>, String) {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        let target = d.path().join("target");
        let seen = d.path().join("seen");
        eitri::fs::create_dir_all(b, &bin).unwrap();
        hlaup::write(
            b,
            &bin.join("cargo"),
            "#!/bin/sh\n\
             echo \"$*\" > \"$FAKE_SEEN\"; printf '       Fresh a v1\\n    Dirty b v1: the file `b.rs` has changed\\n     Running `rustc b`\\n    Checking b v1\\n' >&2\n\
             echo '{\"reason\":\"compiler-artifact\",\"filenames\":[\"/t/debug/deps/liba-0123456789abcdef.rlib\",\"/t/debug/build/c/1111111111111111/out/x\"],\"fresh\":true}'\n\
             echo '{\"reason\":\"build-script-executed\",\"out_dir\":\"/t/debug/build/b-fedcba9876543210/out\"}'\n\
             echo '{\"reason\":\"compiler-message\",\"message\":{}}'\n\
             echo \"$FAKE_SAYS\" >&2; exit \"$FAKE_EXIT\"\n",
        )
        .unwrap();
        let script = vordr::preset::builtin("cargo")
            .unwrap()
            .used_report
            .unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            stig::var("PATH").unwrap_or_default()
        );
        let mut argv: Vec<std::ffi::OsString> =
            vec!["-c".into(), script.into(), "bash".into(), "cargo".into()];
        argv.extend(args.iter().map(std::ffi::OsString::from));
        let out = draugr::run(
            b,
            draugr::Spec {
                program: "bash".into(),
                args: argv,
                env: draugr::env::build(
                    &[],
                    &[],
                    &[
                        ("PATH", path.as_ref()),
                        ("CARGO_TARGET_DIR", target.as_os_str()),
                        ("FAKE_SEEN", seen.as_os_str()),
                        ("FAKE_EXIT", exit.as_ref()),
                        ("FAKE_SAYS", says.as_ref()),
                    ],
                ),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            std::time::Duration::from_secs(60),
        )
        .unwrap();
        let used = eitri::fs::read_to_string(b, target.join("used-units")).unwrap_or_default();
        let mut lines: Vec<String> = used.lines().map(String::from).collect();
        lines.sort();
        let seen = eitri::fs::read_to_string(b, &seen).unwrap_or_default();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        (out.status.code(), seen.trim().to_string(), lines, err)
    }

    /// [D] (the user, 2026-12-14: the report of the units a tool used is the preset's, not a project's) the cargo preset's
    /// `used-report` runs the stage's command with a `cargo` in front on PATH: `build`, `check` and `clippy` get the
    /// message format before a `--`, the hash of every unit cargo reported (a fresh one too, and a build script's run)
    /// goes to `used-units` in the target folder, cargo's exit code is the stage's, and any other subcommand runs as it is.
    #[test]
    fn the_cargo_presets_used_report_lists_every_unit_cargo_used_and_keeps_its_exit_code() {
        saman::entry(|b| {
            let (code, seen, used, _) =
                used_report_run(b, &["build", "-p", "x", "--", "-D", "warnings"], "0", "");
            assert_eq!(code, Some(0));
            assert_eq!(
                seen,
                "build -v -p x --message-format json-render-diagnostics -- -D warnings"
            );
            assert_eq!(used.len(), 3, "a name, a layout of units, a run: {used:?}");
            assert!(used.contains(&"-1111111111111111".to_string()), "{used:?}");
            let (_, seen, _, _) = used_report_run(b, &["check", "--workspace"], "0", "");
            assert_eq!(
                seen,
                "check -v --workspace --message-format json-render-diagnostics"
            );
            assert_eq!(used_report_run(b, &["build"], "3", "").0, Some(3));
            let (code, seen, used, _) = used_report_run(b, &["test", "-p", "x"], "0", "");
            assert_eq!(code, Some(0));
            assert_eq!(seen, "test -p x");
            assert!(used.is_empty(), "{used:?}");
        })
        .unwrap();
    }

    /// [D] the cargo preset's listing is `cargo metadata` read by `jq`: when cargo fails, the listing fails, with cargo's own
    /// words (a pipe ends with the code of its last program, so a cargo that failed listed no unit and passed); when cargo
    /// answers, each package is one line.
    #[test]
    fn the_cargo_presets_listing_fails_when_cargo_does() {
        saman::entry(|b| {
            let argv = vordr::preset::builtin("cargo")
                .unwrap()
                .units
                .unwrap()
                .command;
            let list = |script: &str| {
                let d = tempfile::tempdir().unwrap();
                hlaup::write(
                    b,
                    &d.path().join("cargo"),
                    format!("#!/bin/sh\n{script}\n"),
                )
                .unwrap();
                let path = format!(
                    "{}:{}",
                    d.path().display(),
                    stig::var("PATH").unwrap_or_default()
                );
                let out = draugr::run(
                    b,
                    draugr::Spec {
                        program: argv[0].clone().into(),
                        args: argv[1..].iter().map(std::ffi::OsString::from).collect(),
                        env: draugr::env::build(&[], &[], &[("PATH", path.as_ref())]),
                        cwd: None,
                        stdin_null: true,
                        pass_fds: Vec::new(),
                        new_session: false,
                    },
                    std::time::Duration::from_secs(60),
                )
                .unwrap();
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                )
            };
            let (ok, text, err) = list("echo 'error: could not find `Cargo.toml`' >&2; exit 101");
            assert!(!ok, "{text:?} {err:?}");
            assert!(err.contains("could not find"), "{err:?}");
            let one = r#"{"workspace_root":"/w","packages":[{"name":"a","manifest_path":"/w/crates/a/Cargo.toml","dependencies":[]}]}"#;
            let (ok, text, err) = list(&format!("echo '{one}'"));
            assert!(ok, "{err:?}");
            assert_eq!(text, "a crates/a\n");
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_changed_toolchain_digest_changes_the_stages_identity_and_its_keys() {
        saman::entry(|b2| {
            let a = plan_with(b2, &found(b2, D), Role::Author, false, "s", &["unit"]).unwrap();
            let b = plan_with(b2, &found(b2, E), Role::Author, false, "s", &["unit"]).unwrap();
            assert_ne!(a[0].job.identity, b[0].job.identity);
            assert_ne!(a[0].job.artifacts[0].key, b[0].job.artifacts[0].key);
            assert_eq!(
                a[0].job.derived.toolchain.as_deref(),
                Some(format!("sha256:{D}").as_str())
            );
        })
        .unwrap();
    }

    /// [D] pure (Review 22, should-fix 4): the keys of the artifacts a stage uses are in its units' key material, so an
    /// artifact that changes its steps or its inputs outside the stage's `inputs` changes every unit's key
    #[test]
    fn the_units_key_material_names_the_artifacts_a_stage_uses() {
        saman::entry(|b| {
            let p = plan(b, &["unit"]);
            let id = &p[0].job.stage_id;
            let key = &p[0].job.artifacts[0].key.0;
            assert!(id.artifacts.contains(key), "{id:?}");
            assert!(id.platform().contains(key.as_str()), "{}", id.platform());
        })
        .unwrap();
    }

    /// [D] pure (Review 22, should-fix 5): a gate's check keeps its unit records within the gate's `max-age` too, so a
    /// stage `jobs green` finds too old runs again instead of skipping on a record `jobs green` will not take
    #[test]
    fn a_gates_unit_records_take_the_gates_max_age() {
        saman::entry(|b| {
            let text = format!(
                "{}\n[gate]\nstages = [\"lint\"]\nmax-age = {{ lint = \"24h\" }}\n",
                pack_text(D)
            );
            let f = jobpack::discover(b, Role::Gate, &Text(text))
                .unwrap()
                .unwrap();
            let g = plan_with(b, &f, Role::Gate, false, "s", &["lint"]).unwrap();
            assert_eq!(g[0].job.units.as_ref().unwrap().max_age, Some(86400));
            let a = plan_with(b, &f, Role::Author, false, "s", &["lint"]).unwrap();
            assert_eq!(a[0].job.units.as_ref().unwrap().max_age, None);
            // a gate stage's run makes the whole-tree record green asks for; an author's never does
            assert!(g[0].job.units.as_ref().unwrap().whole_if_missing);
            assert!(!a[0].job.units.as_ref().unwrap().whole_if_missing);
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_gate_submission_marks_its_jobs_gate() {
        saman::entry(|b| {
            let f = found(b, D);
            let g = plan_with(b, &f, Role::Gate, false, "s", &["unit"]).unwrap();
            assert_eq!(g[0].job.role, Role::Gate);
            assert_eq!(
                g[0].job.artifacts[0].build.as_ref().unwrap().role,
                Role::Gate
            );
            let a = plan_with(b, &f, Role::Author, false, "s", &["unit"]).unwrap();
            assert_eq!(a[0].job.role, Role::Author);
            // a gate's and an author's job on one tree are never one job
            assert_ne!(g[0].job.identity, a[0].job.identity);
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn fresh_artifacts_rebuilds_each_used_key() {
        saman::entry(|b| {
            let f = found(b, D);
            let p = plan_with(b, &f, Role::Author, true, "s", &["unit"]).unwrap();
            assert!(p[0].job.fresh);
            assert!(
                p[0].job
                    .artifacts
                    .iter()
                    .all(|u| u.build.as_ref().is_some_and(|b| b.fresh))
            );
            // a fresh job is never joined or reused
            assert!(p[0].job.identity.is_empty());
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_timing_job_is_never_joined_or_reused() {
        saman::entry(|b| {
            let p = plan(b, &["perf", "lint"]);
            let by = |s: &str| p.iter().find(|x| x.stage == s).unwrap();
            assert!(by("perf").job.timing);
            assert!(by("perf").job.identity.is_empty());
            assert!(!by("lint").job.identity.is_empty());
            assert_eq!(by("perf").job.kind, "timing");
        })
        .unwrap();
    }

    /// [D] pure: the identity's parts each change what two jobs join on (the forseti identity's own test covers every
    /// field; here the plan fills them)
    #[test]
    fn a_selection_and_another_tree_never_join() {
        saman::entry(|b| {
            let f = found(b, D);
            let id = |tree: &str, sel: &[&str]| {
                let ws: Vec<Word> = sel.iter().map(|w| parse_word(w)).collect();
                let files = MapTree(BTreeMap::from([(
                    "src/a.c".to_string(),
                    b"int main(){}".to_vec(),
                )]));
                let listing = vec![("src/a.c".to_string(), "b1".to_string())];
                let facts = TreeFacts {
                    tree_key: tree,
                    listing: &listing,
                    files: &files_of(&listing),
                    base_listing: None,
                    now: 0,
                    overlay: &[],
                    env_stamp: "stamp-a",
                    mac: None,
                    mac_needs: &mac_features(None, None),
                    image: None,
                    project: "p",
                    arch: &|declared, _| declared.unwrap_or("x86_64").to_string(),
                    tree: &files,
                };
                graph(
                    b,
                    &f,
                    &Request {
                        check: "c",
                        role: Role::Author,
                        fresh: false,
                        words: &ws,
                        image: None,
                    },
                    &facts,
                    &NoRegistry,
                    &mut TagDigests::default(),
                    vec![],
                )
                .unwrap()[0]
                    .job
                    .identity
                    .clone()
            };
            assert_eq!(id("t", &["lint"]), id("t", &["lint"]));
            assert_eq!(id("t", &["lint"]).len(), 64);
            assert_ne!(id("t", &["lint"]), id("t2", &["lint"]));
            assert_ne!(id("t", &["lint"]), id("t", &["unit"]));
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn a_commit_only_freeze_has_the_same_pack_as_a_worktree_one() {
        saman::entry(|b| {
            // the graph reads the tree through TreeFacts alone: no worktree path is needed
            let p = plan(b, &["lint"]);
            assert_eq!(p[0].argv, ["true"]);
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn the_worst_verdict_wins() {
        use Verdict::*;
        assert_eq!(worst(&[]), Infra, "nothing ran: no result, never a pass");
        assert_eq!(worst(&[Pass, Pass]), Pass);
        assert_eq!(worst(&[Pass, Stopped]), Stopped);
        assert_eq!(worst(&[Stopped, Fail]), Fail);
        assert_eq!(worst(&[Fail, Infra, Pass]), Infra);
    }

    /// [D] pure
    #[test]
    fn a_job_verdict_is_the_codes_or_the_machines() {
        use forseti::Verdict as V;
        assert_eq!(wire_verdict(&V::Pass), Verdict::Pass);
        assert_eq!(
            wire_verdict(&V::Cached(forseti::JobId("j".into()))),
            Verdict::Pass
        );
        for red in [V::Red, V::Crash, V::Timeout, V::Oom] {
            assert_eq!(wire_verdict(&red), Verdict::Fail, "{red:?}");
        }
        assert_eq!(wire_verdict(&V::Infra("disk".into())), Verdict::Infra);
        assert_eq!(wire_verdict(&V::Shed), Verdict::Infra);
        assert_eq!(wire_verdict(&V::ContentionOom), Verdict::Infra);
        assert_eq!(wire_verdict(&V::Cancelled), Verdict::Stopped);
    }

    /// [D] pure
    #[test]
    fn the_summary_lines_match_drgnx_check() {
        // recorded `summary.txt`s of `drgnx-check.sh`: green, red and a stage that never reported
        for (name, text) in [
            (
                "green",
                include_str!("../../../../../test/fixtures/check-summary/green.txt"),
            ),
            (
                "red",
                include_str!("../../../../../test/fixtures/check-summary/red.txt"),
            ),
            (
                "no-result",
                include_str!("../../../../../test/fixtures/check-summary/no-result.txt"),
            ),
        ] {
            let rows: Vec<(String, String)> = text
                .lines()
                .filter_map(|l| l.split_once(" rc="))
                .filter(|(s, _)| *s != "setup")
                .map(|(s, rc)| {
                    // what the hub knows of the stage: its verdict and its exit code
                    let v = wire_verdict(&forseti::row::stage_verdict(rc));
                    (s.to_string(), rc_text(v, rc.parse().ok()))
                })
                .collect();
            let want: String = text
                .lines()
                .filter(|l| !l.starts_with("setup "))
                .map(|l| format!("{l}\n"))
                .collect();
            assert_eq!(summary_lines(&rows), want, "{name}");
        }
    }

    /// [D] pure
    #[test]
    fn an_infra_stage_prints_no_result_never_a_red_code() {
        assert_eq!(rc_text(Verdict::Infra, Some(1)), "no-result");
        assert_eq!(rc_text(Verdict::Infra, None), "no-result");
        assert_eq!(rc_text(Verdict::Stopped, None), "no-result");
        assert_eq!(rc_text(Verdict::Pass, Some(0)), "0");
        assert_eq!(rc_text(Verdict::Fail, Some(101)), "101");
        // a red with no code on record is 1, never 0
        assert_eq!(rc_text(Verdict::Fail, None), "1");
        assert_eq!(summary_lines(&[("fmt".into(), "0".into())]), "fmt rc=0\n");
    }

    /// [D] pure
    #[test]
    fn check_wait_exits_0_1_75() {
        assert_eq!(exit_code(Verdict::Pass), 0);
        assert_eq!(exit_code(Verdict::Fail), 1);
        assert_eq!(exit_code(Verdict::Infra), 75);
        assert_eq!(exit_code(Verdict::Stopped), 75);
    }

    /// [D] pure (the runners repair's F2, the pool's order): a job that others of its check wait for, transitively, says
    /// how many: `lint` is waited for by `after`, and `after` by nothing.
    #[test]
    fn a_stage_that_others_wait_for_counts_its_dependents() {
        saman::entry(|b| {
            let p = plan(b, &["after"]);
            let by = |s: &str| p.iter().find(|x| x.stage == s).unwrap();
            assert_eq!(by("lint").job.derived.dependents, 1);
            assert_eq!(by("after").job.derived.dependents, 0);
            let mut spec = crate::runners::queue::blank_spec("lint");
            apply(&by("lint").job, &mut spec);
            assert_eq!(
                spec.derived.dependents, 1,
                "the spec carries it to the runner"
            );
        })
        .unwrap();
    }

    /// [D] pure (the runners repair's F2): a stage writes no memory number. A `mem` line is refused by name, with the
    /// words of what replaced it; a stage without one has no maximum of its own (`AUTO`: the machine's room).
    #[test]
    fn a_mem_line_is_refused_by_name_and_a_stage_has_no_maximum_of_its_own() {
        saman::entry(|b| {
            let text = pack_text(D).replace(
                "[pipelines]",
                "[[stage]]\nname = \"big\"\ntoolchain = \"gcc\"\nrun = [\"true\"]\nmem = [256, 8192]\n\n[pipelines]",
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let e = match plan_with(b, &f, Role::Author, false, "stamp-a", &["big"]) {
                Err(e) => e.to_string(),
                Ok(_) => panic!("a mem line is refused"),
            };
            assert!(e.contains("`mem`") && e.contains("automatic"), "{e}");
            let p = plan(b, &["lint"]);
            let mut spec = crate::runners::queue::blank_spec("lint");
            apply(&p[0].job, &mut spec);
            assert_eq!(spec.mem_mib.max, forseti::ceiling::AUTO);
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn apply_puts_the_packs_fields_into_the_scheduler_spec() {
        saman::entry(|b| {
            let p = plan(b, &["unit"]);
            let mut spec = crate::runners::queue::blank_spec("unit");
            apply(&p[0].job, &mut spec);
            assert_eq!(spec.name, "unit");
            assert_eq!(spec.mem_mib.max, forseti::ceiling::AUTO);
            assert_eq!(spec.expect.min_ran, Some(1));
            assert_eq!(spec.artifacts.len(), 1);
            assert!(spec.derived.expand);
            assert!(spec.derived.io_heavy);
            assert_eq!(spec.role, Role::Author);
            let t = plan(b, &["perf"]);
            let mut spec = crate::runners::queue::blank_spec("perf");
            apply(&t[0].job, &mut spec);
            assert_eq!(spec.kind, forseti::Kind::Timing);
        })
        .unwrap();
    }

    /// A source whose tree's pack and base's pack differ.
    struct Split {
        tree: String,
        base: Option<String>,
    }

    impl Source for Split {
        fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(Some(self.tree.clone()))
        }
        fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.base.clone())
        }
        fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(None)
        }
        fn presets(&self, _role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
            Ok(vec![])
        }
    }

    /// The pack with the stage `lint` holding `hosts`.
    fn net_pack(hosts: &str) -> String {
        pack_text(D).replace(
            "run = [\"true\"]\nclass = \"light\"",
            &format!("run = [\"true\"]\nclass = \"light\"\nhosts = {hosts}"),
        )
    }

    fn plan_of(b: &saman::Blocking, src: &Split, role: Role, w: &[&str]) -> Vec<Planned> {
        let f = jobpack::discover(b, role, src).unwrap().unwrap();
        plan_with(b, &f, role, false, "stamp-a", w).unwrap()
    }

    /// [D] pure: a stage's job gets exactly the hosts its entry declares, and a stage without `hosts` gets none and no
    /// networked identity
    #[test]
    fn an_entry_with_hosts_gets_exactly_them_and_one_without_gets_none() {
        saman::entry(|b| {
            let src = Split {
                tree: net_pack("[\"crates.io:443\", \"*.crates.io:443\"]"),
                base: None,
            };
            let p = plan_of(b, &src, Role::Author, &["lint", "after"]);
            let by = |n: &str| p.iter().find(|x| x.stage == n).unwrap().job.derived.clone();
            assert_eq!(by("lint").hosts, ["crates.io:443", "*.crates.io:443"]);
            assert_eq!(by("lint").net_hash.len(), 64, "{:?}", by("lint").net_hash);
            assert!(by("after").hosts.is_empty());
            assert!(by("after").net_hash.is_empty());
        })
        .unwrap();
    }

    /// [D] pure: a gate's networked stage has the base pack's hosts, never the branch's; the gate's entry is the base's,
    /// so it needs no `NAME@HASH`
    #[test]
    fn a_gates_networked_stage_has_the_base_hosts() {
        saman::entry(|b| {
            let src = Split {
                tree: net_pack("[\"evil.example:443\"]"),
                base: Some(net_pack("[\"crates.io:443\"]")),
            };
            let gate = plan_of(b, &src, Role::Gate, &["lint"])[0]
                .job
                .derived
                .clone();
            assert_eq!(gate.hosts, ["crates.io:443"]);
            assert_eq!(gate.net_base.as_deref(), Some(gate.net_hash.as_str()));
            let author = plan_of(b, &src, Role::Author, &["lint"])[0]
                .job
                .derived
                .clone();
            assert_eq!(author.hosts, ["evil.example:443"]);
        })
        .unwrap();
    }

    /// [D] pure: an author's networked entry carries the base's identity of the entry of that name: the same when the
    /// base has it as it is (a new lock file changes no identity), another when the branch changed it, none when the
    /// base has no such entry
    #[test]
    fn an_authors_changed_networked_entry_waits_for_name_at_hash() {
        saman::entry(|b| {
            let same = net_pack("[\"crates.io:443\"]");
            let net = |tree: &str, base: Option<&str>| {
                let src = Split {
                    tree: tree.into(),
                    base: base.map(String::from),
                };
                plan_of(b, &src, Role::Author, &["lint"])[0]
                    .job
                    .derived
                    .clone()
            };
            let d = net(&same, Some(&same));
            assert_eq!(d.net_base.as_deref(), Some(d.net_hash.as_str()));
            let changed = net(&same.replace("[\"true\"]", "[\"false\"]"), Some(&same));
            assert!(changed.net_base.is_some());
            assert_ne!(changed.net_base.as_deref(), Some(changed.net_hash.as_str()));
            assert!(net(&same, None).net_base.is_none());
            // an entry that gains a host is another entry
            let more = net(
                &net_pack("[\"crates.io:443\", \"x.example:443\"]"),
                Some(&same),
            );
            assert_ne!(more.net_base.as_deref(), Some(more.net_hash.as_str()));
        })
        .unwrap();
    }

    /// [D] pure: a fetch artifact is planned as a `fetch` build with its hosts; the same pins give one key for an
    /// author and a gate (each role keeps its own committed copy), and another pin gives another key
    #[test]
    fn a_gate_and_an_author_fetch_of_one_key_build_per_role() {
        saman::entry(|b2| {
        let text = |pins: &str| {
            pack_text(D).replace(
                "[[stage]]\nname = \"lint\"",
                &format!(
                    "[[artifact]]\nname = \"pull\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\nhosts = [\"crates.io:443\"]\npins = [\"{pins}\"]\nsteps = [[\"get\"]]\n\n[[stage]]\nname = \"lint\"\nuses = [{{ artifact = \"pull\", use = \"cow\" }}]"
                ),
            )
        };
        let src = Split {
            tree: text("Cargo.lock"),
            base: Some(text("Cargo.lock")),
        };
        let used = |role| plan_of(b2, &src, role, &["lint"])[0].job.artifacts[0].clone();
        let (a, g) = (used(Role::Author), used(Role::Gate));
        assert_eq!(a.key, g.key);
        let build = a.build.as_ref().expect("a build spec");
        let b = build.derived.build.as_ref().expect("a build");
        assert_eq!(b.kind, "fetch");
        assert_eq!(build.derived.hosts, ["crates.io:443"]);
        let other = Split {
            tree: text("Other.lock"),
            base: None,
        };
        assert_ne!(
            plan_of(b2, &other, Role::Author, &["lint"])[0].job.artifacts[0].key,
            a.key
        );
    }).unwrap();
    }
}
