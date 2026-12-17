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

use forseti::caches::{CacheSpec, Sharing};
use forseti::{
    ArtifactBuild, ArtifactKey, ArtifactUse, Canon, Derived, Expect, JobSpec, Keep, Kind, Range,
    Role, Weight,
};
use runstav::methods::runners::Verdict;
use serde::{Deserialize, Serialize};
use sleipnir::artifact::image::{ImageEntry, TreeFiles};
use sleipnir::proto::ManifestEntry;
use vordr::jobs::{Class, Entry, ImageSrc, JobPack};

use super::images::{self, Registry, TagDigests};
use super::jobpack::{self, Found};
use super::queue::{ROWS, Suite, blank_spec};

/// One stage word of a check: a stage or pipeline, and the rows `STAGE=A,B` selects (through the stage's dialect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub stage: String,
    pub select: Option<String>,
}

/// What the hub keeps with a stage's job beyond what `exec/start` says: the fields its pack entry declares. It rides in
/// the job's [`super::queue::Placement`], so a restart starts the same job.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackJob {
    pub stage: String,
    /// The check this job belongs to.
    pub check: String,
    /// What makes two jobs one ([`identity`]); empty: never joined, never reused.
    pub identity: String,
    pub role: Role,
    pub fresh: bool,
    pub timing: bool,
    /// `build`, `test`, `check` or `timing`.
    pub kind: String,
    pub derived: Derived,
    pub artifacts: std::sync::Arc<Vec<ArtifactUse>>,
    pub expect: Expect,
    pub outputs: Vec<String>,
    /// The stage's `writes` (globs): the job runs in a private copy of the tree, and its changes to the files these name
    /// come back as a patch ([`super::returned`]).
    #[serde(default)]
    pub writes: Vec<String>,
    /// The cores the pack asks for (memory is automatic: no maximum in the spec, [`forseti::ceiling::AUTO`]).
    pub cores: Option<(u32, u32)>,
    pub timeout_s: Option<u64>,
    pub features: Vec<String>,
    pub heavy: bool,
    /// The rows a stage reports and how a selection of them is rendered; none: the stage has no rows to select.
    pub suite: Option<Suite>,
    /// The job's own environment (the stage's, then its toolchain's), placeholders unexpanded.
    pub env: Vec<(String, String)>,
    /// The folder the stage runs in, relative to the tree's top.
    pub dir: Option<String>,
    /// The stage keeps a pass record per unit ([`super::unitcache`]); none: it has no `units` listing.
    pub units: Option<super::unitcache::UnitCache>,
    /// The stage's `machine`: a runner's name, or `local`; none: anywhere allowed ([`PackJob::pinned`]).
    #[serde(default)]
    pub machine: Option<String>,
    /// The stage's `priority` (`gate`, `author` or `background`; its own, else the project's `[defaults]`), as the pack
    /// wrote it: what a check's request does not name ([`super::check_priority::resolve`]).
    #[serde(default)]
    pub priority: Option<String>,
    /// The stage's one identity, built once here ([`forseti::stage::StageId`]): what a job of it joins, what a pass of
    /// it is kept under, where it may be placed (its arch).
    #[serde(default)]
    pub stage_id: forseti::stage::StageId,
    /// The frozen tree's key the job runs at: with the identity, where the job sits in the store's pass index.
    #[serde(default)]
    pub tree_key: String,
}

impl PackJob {
    /// Where the stage's `machine` pins its job: the placement's machine.
    pub fn pinned(&self) -> super::queue::Machine {
        super::queue::Machine::parse(self.machine.as_deref())
    }
}

/// One job of a check, before it has an id.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub stage: String,
    pub select: Option<String>,
    /// The stages it waits for.
    pub needs: Vec<String>,
    /// The command, `{rows}` kept as one item when a selection is made.
    pub argv: Vec<String>,
    /// The toolchain's image by digest (`name@sha256:…`), when it is a reference; an image artifact is a use instead.
    pub image: Option<String>,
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
    /// A gate's: `(path, blob id)` of the base commit's files (what a fetch's `config` reads); none for an author.
    pub base_listing: Option<&'a [(String, String)]>,
    /// Seconds since the epoch at the freeze: the period of a `refresh` (one number for every job of the check).
    pub now: u64,
    /// The pack overlay's frozen files.
    pub overlay: &'a [ManifestEntry],
    /// This machine's toolchain stamp ([`crate::exec::env_stamp`]), with the platform.
    pub env_stamp: &'a str,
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

/// WORDS as stages: a pipeline becomes its stages, each stage follows the stages it `needs`, none twice. A word that is
/// no stage or pipeline is refused with the names the pack has.
pub fn expand(pack: &JobPack, words: &[Word]) -> villa::Result<Vec<Word>> {
    fn add(
        pack: &JobPack,
        w: &Word,
        out: &mut Vec<Word>,
        stack: &mut Vec<String>,
    ) -> villa::Result<()> {
        if let Some(have) = out.iter_mut().find(|o| o.stage == w.stage) {
            if have.select.is_none() {
                have.select = w.select.clone();
            }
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

fn strs(c: &Canon, key: &str) -> Vec<String> {
    match c.get(key) {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn str_of(c: &Canon, key: &str) -> Option<String> {
    match c.get(key) {
        Some(Canon::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn pairs_of(c: &Canon, key: &str) -> Vec<(String, String)> {
    match c.get(key) {
        Some(Canon::Plist(kv)) => kv
            .iter()
            .filter_map(|(k, v)| match v {
                Canon::Str(s) => Some((k.clone(), s.clone())),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn int_pair(c: &Canon, key: &str) -> Option<(u64, u64)> {
    match c.get(key) {
        Some(Canon::List(l)) => match l.as_slice() {
            [Canon::Int(a), Canon::Int(b)] => {
                Some((u64::try_from(*a).ok()?, u64::try_from(*b).ok()?))
            }
            [Canon::Int(a)] => {
                let a = u64::try_from(*a).ok()?;
                Some((a, a))
            }
            _ => None,
        },
        Some(Canon::Int(a)) => {
            let a = u64::try_from(*a).ok()?;
            Some((a, a))
        }
        _ => None,
    }
}

/// A duration in seconds: an integer, or `90s`, `10m`, `2h`.
fn seconds(c: &Canon, key: &str) -> Option<u64> {
    match c.get(key)? {
        Canon::Int(n) => u64::try_from(*n).ok(),
        Canon::Str(s) => {
            let (n, unit) = s.split_at(s.trim_end_matches(['s', 'm', 'h', 'd']).len());
            let n: u64 = n.parse().ok()?;
            Some(match unit {
                "" | "s" => n,
                "m" => n * 60,
                "h" => n * 3600,
                "d" => n * 86400,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// `wall-min`: the stage's wall-clock limit in minutes, as seconds.
fn wall_min(c: &Canon) -> Option<u64> {
    match c.get("wall-min")? {
        Canon::Int(n) => u64::try_from(*n).ok().filter(|m| *m > 0).map(|m| m * 60),
        _ => None,
    }
}

fn steps_of(c: &Canon) -> Vec<Vec<String>> {
    match c.get("steps") {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|s| match s {
                Canon::List(w) => Some(
                    w.iter()
                        .filter_map(|x| match x {
                            Canon::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect(),
                ),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn keep_of(c: &Canon) -> Option<Keep> {
    let k = c.get("keep")?;
    Some(Keep {
        from: str_of(k, "from")?,
        paths: strs(k, "paths"),
    })
}

/// The caches the entry uses, resolved: where each appears in the container, and the variables pointing the tool at it.
fn caches_of(c: &Canon) -> Vec<CacheSpec> {
    let Some(Canon::List(l)) = c.get("caches") else {
        return vec![];
    };
    l.iter()
        .filter_map(|x| {
            let name = str_of(x, "name")?;
            let inside = format!("/cache/{name}");
            let expand = |v: &str| v.replace(&format!("{{cache:{name}}}"), &inside);
            Some(CacheSpec {
                inside: inside.clone(),
                kind: str_of(x, "kind"),
                sharing: str_of(x, "sharing")
                    .and_then(|s| Sharing::parse(&s))
                    .unwrap_or_default(),
                budget_gib: match x.get("budget-gib") {
                    Some(Canon::Int(n)) => u64::try_from(*n).ok(),
                    _ => None,
                },
                env: pairs_of(x, "env")
                    .into_iter()
                    .map(|(k, v)| (k, expand(&v)))
                    .collect(),
                readonly_env: vec![],
                // a pack's cache names no size variable: the stage's preset gives it (`plan_stage`)
                size_env: None,
                stats: x.get("stats").and_then(|s| {
                    Some(forseti::StatsSpec {
                        command: strs(s, "command"),
                        reader: str_of(s, "reader")?,
                    })
                }),
                name,
            })
        })
        .collect()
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
    stack: Vec<String>,
    /// The check's stages as [`expand`] made them: a stage's `scope-from` reads the selector of one of them.
    words: &'a [Word],
}

fn toolchain_of(
    b: &saman::Blocking,
    cx: &mut Ctx,
    name: Option<&str>,
) -> villa::Result<Option<Tc>> {
    let Some(name) = name else {
        return Ok(None);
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
        return Ok(Some(Tc {
            image: Some(r.to_string()),
            identity: forseti::toolchain_identity(&format!("sha256:{digest}"))?,
            artifact: None,
            env: tc.env.clone(),
        }));
    }
    Ok(Some(match &tc.image {
        ImageSrc::Ref(r) => {
            let digest = r.rsplit_once('@').map_or(r.as_str(), |(_, d)| d);
            Tc {
                image: Some(r.clone()),
                identity: forseti::toolchain_identity(digest)?,
                artifact: None,
                env: tc.env.clone(),
            }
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
    cx.stack.push(name.to_string());
    let tc = toolchain_of(b, cx, e.toolchain.as_deref())?;
    let mut uses = vec![];
    for u in &e.uses {
        uses.push(artifact(b, cx, &u.artifact, &u.how, &u.at)?);
    }
    cx.stack.pop();
    let kind = e.kind.clone().unwrap_or_else(|| "command".into());
    let identity = tc.as_ref().map(|t| t.identity.clone()).unwrap_or_default();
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
    spec.derived.build = Some(jobpack::view_of(cx.found, &e, &mut spec.derived, build)?);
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

/// The preset of the stage E of FOUND's pack (none: it names none) and its caches, resolved from CANON: a cache the preset
/// declares too keeps the preset's `size-env` (the tool's own size limit; the key has it in the preset's canon). What
/// the stage's job carries as its `outputs` and `caches` comes from here, for the plan and for the pack's own test.
fn preset_and_caches(
    found: &Found,
    e: &Entry,
    canon: &Canon,
) -> villa::Result<(
    Option<vordr::preset::Preset>,
    Vec<CacheSpec>,
    Option<String>,
)> {
    // the preset's report, unless the stage's parser is `exit`: the exit code decides there, and a report that the stage
    // never writes would only be said as missing
    let (preset, report) = match &e.preset {
        Some(_) => {
            let r = vordr::preset::resolve(&found.pack, e, canon.clone())?;
            let report = r
                .parser
                .as_deref()
                .is_some_and(|p| p != "exit")
                .then(|| r.preset.results.report.clone())
                .flatten();
            (Some(r.preset), report)
        }
        None => (None, None),
    };
    let mut caches = caches_of(canon);
    for c in caches.iter_mut().filter(|c| c.size_env.is_none()) {
        c.size_env = preset
            .as_ref()
            .and_then(|p| p.caches.iter().find(|d| d.name == c.name))
            .and_then(|d| d.size_env.clone());
    }
    Ok((preset, caches, report))
}

/// A stage or an artifact writes no memory number (the user, 2026-12-16: "all this max min calculations should be
/// automatic for all steps"): the ceiling is the machine's room and the figure is the key's measured history. A `mem` line
/// is refused by name, with what replaced it.
fn no_mem_line(canon: &Canon, name: &str) -> villa::Result<()> {
    if canon.get("mem").is_some() {
        return Err(villa::Error::invalid(format!(
            "`{name}`: the `mem` line is not read any more: the memory limits are automatic (the machine's room is the \
             ceiling, the key's measured history is the figure); remove it, and use the `jobs.sizing` table \
             (`light-cap`, `cap-margin`, `oom-bump`) for the rules"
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
    let canon = found.pack.resolve(&w.stage)?;
    no_mem_line(&canon, &w.stage)?;
    let tc = toolchain_of(b2, cx, e.toolchain.as_deref())?;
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
    let note = super::scope::note(&canon, cx.words, cx.req.role);
    let mut argv = super::scope::expand(
        strs(&canon, "run"),
        scope.as_deref(),
        &super::scope::features_of(&canon),
    );
    let template = argv.clone();
    let mut suite = None;
    let dialect = e.select.clone();
    let parser = e.parser.clone().unwrap_or_else(|| "exit".into());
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
        (None, true) => {}
    }
    // the programs the stage's image must have (the pack's, then the stage's own): the job's own, looked up in its image
    // before its command by whichever machine runs it (`forseti::toolcheck`), whatever command a units plan puts there
    let mut tools: Vec<String> = vec![];
    if !e.host {
        tools = found.pack.tools.clone();
        tools.extend(strs(&canon, "tools"));
        tools.sort();
        tools.dedup();
    }
    let timing = str_of(&canon, "lane").as_deref() == Some("timing");
    let class = e.class;
    let toolchain = tc.as_ref().map(|t| t.identity.clone()).unwrap_or_default();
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
        env_stamp: cx.facts.env_stamp.to_string(),
        arch: (cx.facts.arch)(str_of(&canon, "arch").as_deref(), e.host),
        key: super::unitcache::key_cfg(
            &canon,
            &e.inputs,
            &e.key_ignore,
            canon.get("units").and_then(|u| u.get("command")).is_some(),
        ),
    };
    // a timing run measures and a fresh one rebuilds: neither joins a job in flight nor reuses a pass
    let ident = if timing || cx.req.fresh {
        String::new()
    } else {
        stage_id.join_key(cx.facts.tree_key)
    };
    // the preset's build outputs (lent from the runner's pool, mounted where the tool writes them) and its report (read
    // where the stage wrote it) go to the runner with the job
    let (preset, caches, report) = preset_and_caches(found, &e, &canon)?;
    // the stage's own `unit-mib`, else its preset's (a rustc of the `cargo` preset peaks near 2.5 GiB)
    let preset_unit_mib = preset.as_ref().and_then(|p| p.unit_mib);
    let mut derived = Derived {
        outputs: preset
            .as_ref()
            .map(|p| p.outputs.clone())
            .unwrap_or_default(),
        unpooled: !e.outputs_pool,
        // a scoped build unifies features its own way: its pool folder is its own (the stages of one scope share it)
        outputs_share: match &scope {
            Some(p) if !e.outputs_share.is_empty() => {
                format!("{}-{}", e.outputs_share, super::scope::salt(p))
            }
            _ => e.outputs_share.clone(),
        },
        outputs_mode: e.outputs_mode,
        report,
        toolchain: tc.as_ref().map(|t| t.identity.clone()),
        caches,
        expand: true,
        io_heavy: class == Class::IoHeavy,
        host: e.host,
        tools,
        tmp_disk: e.tmp_disk,
        git_ro: str_of(&canon, "git").as_deref() == Some("ro"),
        unit_mib: match canon.get("unit-mib") {
            Some(Canon::Int(n)) => u64::try_from(*n).ok(),
            _ => preset_unit_mib,
        },
        jobserver: preset.as_ref().is_some_and(|p| p.jobserver),
        stall_s: seconds(&canon, "stall"),
        silent_s: seconds(&canon, "silent"),
        unit_from_argv: str_of(&canon, "unit-from-argv"),
        progress: e.progress.clone(),
        dialect: dialect
            .as_deref()
            .map(|d| d.split_once(':').map_or(d, |(n, _)| n).to_string()),
        ..Derived::default()
    };
    let mut env = pairs_of(&canon, "env");
    if let Some(t) = &tc {
        for (k, v) in &t.env {
            if !env.iter().any(|(ek, _)| ek == k) {
                env.push((k.clone(), v.clone()));
            }
        }
    }
    derived.env = env.clone();
    (derived.hosts, derived.net_hash, derived.net_base) = net_of(found, cx.req.role, &e)?;
    let expect = match canon.get("expect") {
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
    let kind = if timing {
        "timing"
    } else if e.parser.as_deref().is_some_and(|p| p != "exit") {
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
    let job = PackJob {
        stage: w.stage.clone(),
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
        features: strs(&canon, "features"),
        heavy: class != Class::Light,
        suite,
        env,
        dir: str_of(&canon, "dir"),
        machine: str_of(&canon, "machine"),
        priority: str_of(&canon, "priority"),
        stage_id,
        tree_key: cx.facts.tree_key.to_string(),
        // a timing run measures, so it never skips
        units: if timing {
            None
        } else {
            super::unitcache::UnitCache::of(
                &canon,
                &template,
                w.select.is_some(),
                cx.facts.tree_key,
                std::sync::Arc::new(cx.facts.listing.to_vec()),
            )
            .map(|mut u| {
                u.max_age = match (u.max_age, gate_age) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                // a gate stage with `key-paths` is asked for its whole-tree record: a run that finds it missing runs
                // every unit, so `jobs green --run` makes what green asks for
                u.whole_if_missing = in_gate;
                u
            })
        },
    };
    Ok(Planned {
        stage: w.stage.clone(),
        select: w.select.clone(),
        needs: e.needs.clone(),
        argv,
        image: tc.and_then(|t| t.image),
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

/// The check's verdict: the worst of its stages (infra over fail over stopped over pass); a check without stages passes.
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
        .unwrap_or(Verdict::Pass)
}

/// A job's wire verdict from the scheduler's.
pub fn wire_verdict(v: &forseti::Verdict) -> Verdict {
    use forseti::Verdict as V;
    match v {
        V::Pass | V::Cached(_) => Verdict::Pass,
        V::Red | V::Crash | V::Timeout | V::Oom | V::Suspect(_) => Verdict::Fail,
        V::Infra(_) | V::Evicted => Verdict::Infra,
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

/// The cores a job asks for: the default range is 1 up to the cores the machine can give, so the grant's `cores` and
/// `{jobs}` follow the machine (job-sizing design §5.3); a pack that names a range keeps it. A stage's job and the job that
/// builds an artifact are sized by this one function (proof run ipf8: an artifact's build had the blank spec's one core).
fn cores_range(pack: Option<(u32, u32)>) -> Range<u32> {
    match pack {
        Some((min, max)) => Range { min, max },
        None => Range { min: 1, max: 1024 },
    }
}

/// A pack's job as the scheduler runs it: JOB's fields over SPEC (the starter's request keeps its own limits).
pub fn apply(job: &PackJob, spec: &mut JobSpec) {
    spec.name = job.stage.clone();
    // a stage's runs are one history, whatever the folder or the commit
    spec.suite = Some(job.stage.clone());
    spec.role = job.role;
    spec.fresh = job.fresh;
    spec.kind = match job.kind.as_str() {
        "timing" => Kind::Timing,
        "test" => Kind::Test,
        _ => Kind::Check,
    };
    spec.expect = job.expect;
    spec.outputs = job.outputs.clone();
    spec.mem_mib.max = forseti::ceiling::AUTO;
    spec.cores = cores_range(job.cores);
    if let Some(t) = job.timeout_s {
        spec.timeout_s = t;
    }
    spec.features.extend(job.features.iter().cloned());
    if job.heavy {
        spec.weight = Weight::Heavy;
    }
    spec.artifacts = job.artifacts.clone();
    let (bucket, stall, silent) = (
        spec.derived.tree_bucket,
        spec.derived.stall_s,
        spec.derived.silent_s,
    );
    spec.derived = job.derived.clone();
    spec.derived.tree_bucket = bucket;
    spec.derived.stall_s = job.derived.stall_s.or(stall);
    spec.derived.silent_s = job.derived.silent_s.or(silent);
    // a `locked` cache is held by one job at a time: its folder is the job's `state`
    spec.state.extend(forseti::caches::locked_state(
        &spec.project.0,
        spec.role,
        &job.derived.caches,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::jobpack::{self, Source};
    use sleipnir::artifact::image::MapTree;
    use std::collections::BTreeMap;
    mod dirty_log;
    mod scope;
    mod scratch;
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
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: stamp,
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
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: "s",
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
            base_listing: None,
            now: 0,
            overlay: &[],
            env_stamp: "s",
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

    /// [D] (proof run 2026-12-13: a runner's container refuses the parse worker's sandbox unless the job asked for the
    /// `sandbox` feature) only `hub-grammars` and the `fsmatrix` stage (with `fs-matrix`) of the pack ask for it
    #[test]
    fn only_the_hub_grammars_artifact_of_the_repos_own_pack_asks_for_the_sandbox() {
        saman::entry(|b| {
            let text = include_str!("../../../../../.drgnx/jobs.toml").to_string();
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            for e in f.pack.artifacts.iter().chain(f.pack.stages.iter()) {
                let asked = strs(&f.pack.resolve(&e.name).unwrap(), "features");
                let want: &[&str] = match e.name.as_str() {
                    "hub-grammars" => &["sandbox"],
                    "fsmatrix" => &["sandbox", "fs-matrix"],
                    _ => &[],
                };
                assert_eq!(asked, want, "`{}`", e.name);
            }
        })
        .unwrap();
    }

    /// Runs the cargo preset's `used-report` over `cargo ARGS` with a fake `cargo` (which prints what the real one prints
    /// with the message format: two units, one fresh, a build script's run, and a line that is no unit) and the real
    /// `jq`: the exit code, the arguments the fake got, and the lines of `used-units`.
    fn used_report_run(
        b: &saman::Blocking,
        args: &[&str],
        exit: &str,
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
             exit \"$FAKE_EXIT\"\n",
        )
        .unwrap();
        let script = vordr::preset::builtin("cargo")
            .unwrap()
            .used_report
            .unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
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
                used_report_run(b, &["build", "-p", "x", "--", "-D", "warnings"], "0");
            assert_eq!(code, Some(0));
            assert_eq!(
                seen,
                "build -v -p x --message-format json-render-diagnostics -- -D warnings"
            );
            assert_eq!(used.len(), 3, "a name, a layout of units, a run: {used:?}");
            assert!(used.contains(&"-1111111111111111".to_string()), "{used:?}");
            let (_, seen, _, _) = used_report_run(b, &["check", "--workspace"], "0");
            assert_eq!(
                seen,
                "check -v --workspace --message-format json-render-diagnostics"
            );
            assert_eq!(used_report_run(b, &["build"], "3").0, Some(3));
            let (code, seen, used, _) = used_report_run(b, &["test", "-p", "x"], "0");
            assert_eq!(code, Some(0));
            assert_eq!(seen, "test -p x");
            assert!(used.is_empty(), "{used:?}");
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
                    base_listing: None,
                    now: 0,
                    overlay: &[],
                    env_stamp: "stamp-a",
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
        assert_eq!(worst(&[]), Pass);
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
        assert_eq!(wire_verdict(&V::Evicted), Verdict::Infra);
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

    /// [D] (the switch proof run of 2026-12-11: clippy, build, xtask and bundle ended `infra: setup` on the pack's `stats`
    /// output, and no test had run the repository's own pack through a runner's setup) every container stage of the
    /// repository's own `.drgnx/jobs.toml`, resolved as `plan_stage` resolves it, passes the setup checks of
    /// `podman::argv`, the function `sleipnir serve` builds a job's container with: its outputs and caches, and the folder
    /// of its stats command's output, which the runner adds as `launch` does (`cachestats::attach`).
    #[test]
    fn every_stage_of_the_repos_own_pack_passes_the_runners_setup() {
        use sleipnir::linux::podman::{
            CacheMount, Caps, ContainerImage, ContainerReq, OutputMount, RunnerArgs, RunnerMounts,
        };
        use sleipnir::linux::{cachestats, overlay, podman};
        saman::entry(|b| {
            let text = include_str!("../../../../../.drgnx/jobs.toml").to_string();
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let caps = Caps {
                images: vec![ContainerImage {
                    name: "tools".into(),
                    image: format!("registry.example/tools@sha256:{D}"),
                }],
                memory: "4G".into(),
                cpus: 2,
                pids: podman::PIDS,
                proxy: None,
                net_hosts: vec![],
                pins: vec![],
            };
            let ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
            let mut with_stats = 0;
            for e in f.pack.stages.iter().filter(|e| !e.host) {
                let canon = f.pack.resolve(&e.name).unwrap();
                let (preset, caches, _) = preset_and_caches(&f, e, &canon).unwrap();
                let mut outputs: Vec<OutputMount> = preset
                    .map(|p| p.outputs)
                    .unwrap_or_default()
                    .iter()
                    .map(|d| OutputMount {
                        layer: None,
                        host: format!("/r/attempt/{}", d.name).into(),
                        inside: overlay::output_inside(std::path::Path::new(""), d),
                    })
                    .collect();
                let mut argv = vec!["true".to_string()];
                let stats = cachestats::attach(
                    &caches,
                    std::path::Path::new("/r/attempt/cache-stats"),
                    &mut argv,
                    &mut outputs,
                );
                let wants = caches.iter().any(|c| c.stats.is_some());
                assert_eq!(stats.is_some(), wants, "stage {}: its stats file", e.name);
                with_stats += usize::from(wants);
                let req = ContainerReq {
                    features: vec![],
                    image: "tools".into(),
                    argv,
                    worktree: "/r/slots/k1".into(),
                    subdir: Default::default(),
                    job: "x1a".into(),
                    net: false,
                    keys: None,
                    runner: Some(RunnerMounts {
                        writes_tree: false,
                        overlay: None,
                        outputs,
                        caches: caches
                            .iter()
                            .map(|c| CacheMount {
                                host: format!("/r/cache/{}", c.name).into(),
                                inside: c.inside.clone(),
                                gate_ro: None,
                            })
                            .collect(),
                        git_ro: None,
                        jobserver: None,
                        uses: vec![],
                        out: None,
                        env: vec![],
                    }),
                };
                if let Err(r) = podman::argv(&req, &caps, &ra) {
                    panic!("stage {}: the runner refuses it: {}", e.name, r.message);
                }
            }
            assert!(with_stats > 0, "no stage of the pack has a stats command");
        })
        .unwrap();
    }

    /// [D] (the switch proof run of 2026-12-11: conformance ran without the pack grammars that nextest got, and `deny` got
    /// a flag that cargo-deny 0.20 no longer has, and a report it never writes) each stage of the repository's own pack
    /// has the inputs and the arguments that its command needs:
    /// - a stage that runs the hub's search rows (`nextest`, `conformance`) uses the `hub-grammars` and `test-models`
    ///   artifacts, reads the grammars' variables from the one script (`test/packs/hub-grammars.sh`) and names the
    ///   artifact's folder to it;
    /// - the `deny` stage's command is `cargo deny` with the flags of the version the image pins, and its job reads no
    ///   report (the exit code decides);
    /// - the `hub-grammars` artifact, a compile of the hub, has the compiler cache and the tarballs the build script reads.
    #[test]
    fn every_stage_of_the_repos_own_pack_has_the_inputs_and_arguments_its_command_needs() {
        saman::entry(|b| {
            let text = include_str!("../../../../../.drgnx/jobs.toml").to_string();
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let stage = |n: &str| f.pack.stages.iter().find(|s| s.name == n).unwrap();
            let runs = |n: &str| strs(&f.pack.resolve(n).unwrap(), "run");
            for n in ["nextest", "conformance-1", "conformance-2", "conformance-3"] {
                let uses: Vec<&str> = stage(n).uses.iter().map(|u| u.artifact.as_str()).collect();
                for a in ["hub-grammars", "test-models"] {
                    assert!(uses.contains(&a), "stage {n} does not use `{a}`: {uses:?}");
                }
                let run = runs(n);
                assert!(
                    run.iter().any(|a| a.contains("test/packs/hub-grammars.sh"))
                        && run.iter().any(|a| a == "{art:hub-grammars}"),
                    "stage {n} does not read the grammars' variables: {run:?}"
                );
            }
            // cargo-deny 0.20: the flags before `check` are the global ones; `check` takes no `--disable-fetch`
            let deny = runs("deny").join(" ");
            assert!(
                deny.contains("cargo deny --locked --offline check"),
                "{deny}"
            );
            assert!(!deny.contains("--disable-fetch"), "{deny}");
            let (_, _, report) =
                preset_and_caches(&f, stage("deny"), &f.pack.resolve("deny").unwrap()).unwrap();
            assert_eq!(report, None, "the deny stage reads no report");
            let (_, _, report) =
                preset_and_caches(&f, stage("nextest"), &f.pack.resolve("nextest").unwrap())
                    .unwrap();
            assert_eq!(report.as_deref(), Some("target/nextest/ci/junit.xml"));
            // `hub-grammars` runs `cargo run -p ratatoskr`: the hub's build script needs the tarballs
            let g = f
                .pack
                .artifacts
                .iter()
                .find(|a| a.name == "hub-grammars")
                .unwrap();
            let uses: Vec<&str> = g.uses.iter().map(|u| u.artifact.as_str()).collect();
            assert!(uses.contains(&"ghostty-vt-tarballs"), "{uses:?}");
            let canon = f.pack.resolve("hub-grammars").unwrap();
            assert!(caches_of(&canon).iter().any(|c| c.name == "sccache"));
        })
        .unwrap();
    }

    /// [D] (the switch proof run of 2026-12-12: `deny` copied the advisory database with `cp -a`, which keeps the
    /// artifact store's read-only modes, and cargo-deny could not take its lock) the files a job reads exist, and a
    /// script of the pack never copies an input with its modes: an input is read-only by design, and what a stage writes
    /// it makes, writable, in its own place.
    /// - every file an artifact's `inputs` and `pins` name is in the tree (a glob: its folder is);
    /// - no step or `run` of the pack keeps modes in a copy (`cp -a`, `cp -p`, `--preserve`).
    #[test]
    fn the_repos_own_pack_reads_files_that_exist_and_never_copies_an_input_with_its_modes() {
        saman::entry(|b| {
            let text = include_str!("../../../../../.drgnx/jobs.toml").to_string();
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
            for a in &f.pack.artifacts {
                for p in a.inputs.iter().chain(a.pins.iter()) {
                    // the folder before the first wildcard, or the file itself
                    let fixed: std::path::PathBuf = p
                        .split('/')
                        .take_while(|c| !c.contains(['*', '?', '[']))
                        .collect();
                    assert!(
                        eitri::fs::present(b, top.join(&fixed)),
                        "artifact {}: `{p}` names nothing in the tree",
                        a.name
                    );
                }
            }
            for e in f.pack.artifacts.iter().chain(f.pack.stages.iter()) {
                let script = format!("{:?}", f.pack.resolve(&e.name).unwrap());
                for kept in ["cp -a", "cp -p", "--preserve"] {
                    assert!(
                        !script.contains(kept),
                        "`{}` copies with `{kept}`: an input's modes are read-only, so the copy is too",
                        e.name
                    );
                }
            }
        })
        .unwrap();
    }

    /// The runner's refusal of one attempt, or none: ARGV (or the artifact's STEPS) and the variables of D, with the
    /// placeholders expanded as `prepare` expands them (the same `sleipnir::artifact::expand`), then the container's
    /// argument list as `sleipnir serve` builds it (`podman::argv`, which refuses a variable of its own kind).
    fn runner_refusal(
        argv: &[String],
        steps: Option<&[Vec<String>]>,
        d: &forseti::Derived,
        arts: &[ArtifactUse],
    ) -> Option<String> {
        use sleipnir::artifact::{art_inside, command, expand};
        use sleipnir::linux::podman::{
            CacheMount, Caps, ContainerImage, ContainerReq, OutputMount, RunnerArgs, RunnerMounts,
        };
        use sleipnir::linux::{overlay, podman};
        let mut ctx = expand::Ctx {
            src: "/work".into(),
            jobs: 4,
            island: Some("0-3".into()),
            ..expand::Ctx::default()
        };
        if steps.is_some() {
            ctx.out = Some("/out".into());
            ctx.build = "/outputs/build".into();
        }
        for o in &d.outputs {
            let inside = overlay::output_inside(std::path::Path::new(""), o);
            ctx.outputs.insert(o.name.clone(), inside);
        }
        for u in arts {
            let inside = match &u.at {
                Some(at) => format!("/work/{at}"),
                None => art_inside(&u.name),
            };
            ctx.arts.insert(u.name.clone(), inside);
        }
        for c in &d.caches {
            ctx.caches.insert(c.name.clone(), c.inside.clone());
        }
        let argv = match steps {
            Some(s) => command::container_argv(s, &ctx),
            None => expand::expand(argv, &ctx),
        };
        let argv = match argv {
            Ok(a) => a,
            Err(e) => return Some(e.message().to_string()),
        };
        let mut pairs: Vec<(String, String)> = vec![];
        for c in &d.caches {
            pairs.extend(c.env.iter().cloned());
        }
        pairs.extend(d.env.iter().cloned());
        let vars = match expand::expand_env(&pairs, &ctx) {
            Ok(e) => e.vars,
            Err(e) => return Some(e.message().to_string()),
        };
        let outputs: Vec<OutputMount> = d
            .outputs
            .iter()
            .map(|o| OutputMount {
                layer: None,
                host: format!("/r/attempt/{}", o.name).into(),
                inside: overlay::output_inside(std::path::Path::new(""), o),
            })
            .collect();
        let req = ContainerReq {
            features: vec![],
            image: "tools".into(),
            argv,
            worktree: "/r/slots/k1".into(),
            subdir: Default::default(),
            job: "x1a".into(),
            net: false,
            keys: None,
            runner: Some(RunnerMounts {
                writes_tree: false,
                overlay: None,
                outputs,
                caches: d
                    .caches
                    .iter()
                    .map(|c| CacheMount {
                        host: format!("/r/cache/{}", c.name).into(),
                        inside: c.inside.clone(),
                        gate_ro: None,
                    })
                    .collect(),
                git_ro: None,
                jobserver: None,
                uses: vec![],
                out: None,
                env: vars,
            }),
        };
        let caps = Caps {
            images: vec![ContainerImage {
                name: "tools".into(),
                image: format!("registry.example/tools@sha256:{D}"),
            }],
            memory: "4G".into(),
            cpus: 2,
            pins: vec![],
            pids: podman::PIDS,
            proxy: None,
            net_hosts: vec![],
        };
        let ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
        podman::argv(&req, &caps, &ra).err().map(|r| r.message)
    }

    /// [D] (the switch proof run of 2026-12-12: a pack that every text check passed ended `infra: pack` in the runner, on
    /// a `DRGNX_` variable of its own and on a `{rows}` that no selection filled; and its clippy and doctest stages kept
    /// the report of nextest) the repository's own `.drgnx/jobs.toml`, planned as the hub plans a check (both roles, every
    /// stage), gives each stage's attempt and each artifact's build to the runner's own placeholder expansion and
    /// container argument list, and every report that a stage keeps is one its parser reads.
    #[test]
    fn every_attempt_of_the_repos_own_pack_starts_in_the_runner_and_reads_the_report_its_parser_reads()
     {
        saman::entry(|b| {
            // the toolchain's image is an artifact the runner builds; here it is a digest (the planner needs no registry)
            let text = include_str!("../../../../../.drgnx/jobs.toml").replace(
                "image = { artifact = \"ci-rust-image\" }",
                &format!("image = \"registry.example/ci@sha256:{D}\""),
            );
            let f = jobpack::discover(b, Role::Author, &Text(text))
                .unwrap()
                .unwrap();
            let names: Vec<&str> = f.pack.stages.iter().map(|s| s.name.as_str()).collect();
            let mut seen = 0;
            // every fault, so one run shows them all
            let mut faults: Vec<String> = vec![];
            // the key of `conformance-bin` that each conformance shard of a role starts from
            let mut bins: std::collections::BTreeMap<String, Vec<ArtifactKey>> = Default::default();
            // the plugin tests of brokkr and stjorn build WASM fixtures, which `drgnx-check.sh` gives the container by
            // `wasm_steps` (the proof run of 2026-12-12: 30 tests failed in the runner): the stages have no network, so the
            // image has the target, and the offline crates (`deps-cargo`) hold the dependencies of every workspace of its
            // own below the tree (the fixtures' and the template's lockfiles)
            if !include_str!("../../../../../test/container/mise.toml").contains("wasm32-wasip2") {
                faults.push(
                    "the toolchain image (test/container/mise.toml) lacks the wasm32-wasip2 target the plugin tests build for"
                        .into(),
                );
            }
            let cargo_preset = include_str!("../../../vordr/presets/cargo.toml");
            if !(cargo_preset.contains("**/Cargo.lock") && cargo_preset.contains("--sync")) {
                faults.push(
                    "the cargo preset's `deps-cargo` vendors the root lockfile alone: the plugin fixtures' own workspaces \
                     (crates/hub/plugins/*/Cargo.lock) would resolve against the network, which a stage has not"
                        .into(),
                );
            }
            for role in [Role::Author, Role::Gate] {
                let planned = plan_with(b, &f, role, false, "stamp", &names).unwrap();
                for pl in &planned {
                    seen += 1;
                    let d = &pl.job.derived;
                    if !pl.host
                        && let Some(why) = runner_refusal(&pl.argv, None, d, &pl.job.artifacts)
                    {
                        faults.push(format!(
                            "stage {} ({role:?}): the runner refuses it: {why}",
                            pl.stage
                        ));
                    }
                    // the runner's check equals `drgnx-check.sh`, whose tree has its git history in every stage (`hrafn`'s
                    // `usage_golden` and `history_set` read it; xtask standards and the workflow check read git): a stage
                    // with no `git = "ro"` has no repository (the proof run of 2026-12-12: 3 tests failed)
                    if !d.git_ro {
                        faults.push(format!(
                            "stage {} ({role:?}) has no `git = \"ro\"`: its job has no git history, which \
                             `drgnx-check.sh`'s tree has",
                            pl.stage
                        ));
                    }
                    // a conformance shard compiles nothing (proof run ipf6: three shards compiled the hub at once and one
                    // ran out of memory): it starts the binaries of the one artifact `conformance-bin`, which holds the
                    // workspace's binaries (`drgnx-term` for the `term/*` rows, beside the hub) and the plugin fixtures
                    // the `hooks/*` rows install (target/plugin-fixtures)
                    if pl.stage.starts_with("conformance-") {
                        let script = pl.argv.join(" ");
                        if script.contains("cargo") {
                            faults.push(format!(
                                "stage {} ({role:?}) runs cargo: a shard runs `domr` from the artifact \
                                 `conformance-bin` and builds nothing",
                                pl.stage
                            ));
                        }
                        match pl
                            .job
                            .artifacts
                            .iter()
                            .find(|u| u.name == "conformance-bin")
                            .and_then(|u| u.build.as_deref())
                            .and_then(|s| s.derived.build.as_ref())
                        {
                            Some(build) => {
                                bins.entry(format!("{role:?}"))
                                    .or_default()
                                    .push(build.key.clone());
                                let steps = format!("{:?}", build.steps);
                                for want in ["cargo build", "--workspace", "--test host", "plugin-fixtures"]
                                {
                                    if !steps.contains(want) {
                                        faults.push(format!(
                                            "artifact conformance-bin ({role:?}) has no {want:?} in its steps: the \
                                             rows start every binary of the workspace and the plugin fixtures"
                                        ));
                                    }
                                }
                            }
                            None => faults.push(format!(
                                "stage {} ({role:?}) does not use the artifact conformance-bin",
                                pl.stage
                            )),
                        }
                    }
                    if d.report.is_some() && pl.job.kind != "test" {
                        faults.push(format!(
                            "stage {} ({role:?}) keeps the report {:?} but its parser is `exit` (kind {})",
                            pl.stage, d.report, pl.job.kind
                        ));
                    }
                    // the artifact builds the stage waits for, and theirs
                    let mut todo: Vec<&ArtifactUse> = pl.job.artifacts.iter().collect();
                    while let Some(u) = todo.pop() {
                        let Some(spec) = u.build.as_deref() else {
                            continue;
                        };
                        todo.extend(spec.artifacts.iter());
                        let Some(build) = &spec.derived.build else {
                            continue;
                        };
                        // (the proof run of 2026-12-12: `from = "{build}"` is a folder of that name, and `paths = ["."]`
                        // matches no file: the artifact was empty, and no stage found its grammars)
                        if let Some(k) = &build.keep
                            && (k.from.contains('{') || k.paths.iter().any(|p| p == "."))
                        {
                            faults.push(format!(
                                "artifact {} ({role:?}): its keep {k:?} keeps no file; `from` is a folder of the build \
                                 (\".\" is all of it) and `paths` are globs of files (\"**\" is all of them)",
                                u.name
                            ));
                        }
                        if build.kind == "image" || build.steps.is_empty() {
                            continue;
                        }
                        if let Some(why) =
                            runner_refusal(&[], Some(&build.steps), &spec.derived, &spec.artifacts)
                        {
                            faults.push(format!(
                                "artifact {} ({role:?}): the runner refuses it: {why}",
                                u.name
                            ));
                        }
                    }
                }
            }
            // three shards start from the one artifact: the same key for each, so one build
            for (role, keys) in &bins {
                let mut one = keys.clone();
                one.sort();
                one.dedup();
                if keys.len() != 3 || one.len() != 1 {
                    faults.push(format!(
                        "the conformance shards of {role} use {} builds of conformance-bin for {} shards: three shards \
                         start from one artifact",
                        one.len(),
                        keys.len()
                    ));
                }
            }
            if bins.is_empty() {
                faults.push("no conformance shard uses the artifact conformance-bin".into());
            }
            assert!(seen > 0, "the planner made no job");
            faults.sort();
            faults.dedup();
            assert!(faults.is_empty(), "{}", faults.join("\n"));
        })
        .unwrap();
    }
}
