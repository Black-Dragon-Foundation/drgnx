//! What an attempt gets from the artifact store, the named caches and its pack's variables, resolved on the runner for
//! `launch` (docs/develop/sleipnir.md, "Artifacts"), and what happens to an artifact build when it ends.
//!
//! - A **container job** runs its argv with the placeholders expanded when its pack made it (`Derived::expand`), the
//!   artifacts it uses mounted read-only, its caches mounted by role, and its variables set; a toolchain (an image
//!   artifact used as `toolchain` or `image`) is the image it runs in, by ID and only when the label names the key.
//! - A **command artifact build** is a container job whose `{out}` is the artifact's part folder; [`done`] commits the
//!   part when the job passed and drops it when it did not.
//! - An **image artifact build** is no container job: the runner pulls the registry's image by digest (checked against
//!   the project's allow-list) or builds it from the tree, and [`done`] records the image in the store.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use forseti::{ArtifactKey, ArtifactUse, JobSpec, Role};

use crate::artifact::expand::{self, Ctx};
use crate::artifact::image::{self, RECORD, Recorded};
use crate::artifact::store::{Begun, Store};
use crate::artifact::{command, name_ok};
use jord::linux::overlay::Overlay;
use jord::linux::podman::{
    ART_INSIDE, BUILD_CACHE_INSIDE, CacheMount, GATE_CACHE_INSIDE, ImageRef, OUT_INSIDE,
    OutputMount, RunnerArgs, UseMount, WORK,
};
use jord::ownvar::OwnVar;

use super::OUTPUTS_DIR;
/// Where an artifact build sees its build folder (`{build}`).
const BUILD_INSIDE: &str = "/outputs/build";
/// A fetch's copy of its newest earlier folder (`{prev}`): the mount's name (a fetch that also uses an artifact of
/// this name is refused) and where the job sees it.
const PREV_NAME: &str = "_prev";
const PREV_INSIDE: &str = "/art/_prev";

/// An artifact build's build folder on the host: one folder of the attempt's outputs.
fn build_dir(dir: &Path) -> PathBuf {
    dir.join(OUTPUTS_DIR).join("build")
}
use crate::sync::cache::{self, CacheJob, MountKind, SuiteCache};
use crate::sync::register::{Change, Register, epoch_s};

/// What `launch` runs.
pub(super) enum Plan {
    /// A container job.
    Run(Box<Run>),
    /// The runner's own command line (`podman pull`, `podman build`): an image artifact's build.
    /// A `host` stage's command: no container, in its own transient scope. Its folders are the host's.
    Host {
        argv: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    },
}

/// A container job's resolved parts.
pub(super) struct Run {
    pub image: ImageRef,
    pub argv: Vec<String>,
    pub uses: Vec<UseMount>,
    pub out: Option<PathBuf>,
    /// The stage's declared outputs, and an artifact build's build folder.
    pub outputs: Vec<OutputMount>,
    pub caches: Vec<CacheMount>,
    pub env: Vec<(String, String)>,
    /// `(key name, variable)` for the keys an environment entry names (`{key:NAME}`).
    pub key_vars: Vec<(String, String)>,
}

fn bad(why: impl Into<String>) -> villa::Error {
    villa::Error::invalid(why.into())
}

/// The folder of the committed artifact of USE for a job of ROLE: the first variant that serves it
/// ([`forseti::artifact::serving`]: a fetch is `any`; an author's job may be served from the gate's build).
fn committed(
    b: &saman::Blocking,
    store: &Store,
    project: &str,
    role: Role,
    kind: &str,
    key: &ArtifactKey,
) -> Option<PathBuf> {
    forseti::artifact::serving(kind, role)
        .iter()
        .find_map(|v| store.path(b, project, *v, kind, key))
}

/// The variant a build of KIND by SPEC's job makes ([`forseti::artifact::variant_of`]).
fn variant(spec: &JobSpec, kind: &str) -> forseti::artifact::Variant {
    forseti::artifact::variant_of(kind, spec.role)
}

/// The image of a committed `image` artifact at DIR: its ID, and the label it proves it by.
fn image_of(
    b: &saman::Blocking,
    dir: &Path,
    key: &ArtifactKey,
) -> villa::Result<(String, Option<String>)> {
    let text = eitri::read_string(
        b,
        std::path::Path::new(&dir.join(RECORD)),
        eitri::SMALL_FILE,
    )
    .map_err(|e| villa::Error::io(format!("{}: {e}", dir.join(RECORD).display())))?;
    let rec: Recorded = serde_json::from_str(&text).map_err(|e| {
        bad(format!(
            "{} does not parse: {e}",
            dir.join(RECORD).display()
        ))
    })?;
    let label = match rec.source.as_str() {
        // built here: the image's own label is the proof
        "built" => image::label_of(b, &rec.id)?,
        // pulled by digest from the allow-listed registry, which this runner checked and recorded for this key
        "pulled" => Some(key.0.clone()),
        // copied from another runner, its image ID checked against the source's digest at the import: the source's proof
        // holds (placement spec §6.2)
        "copied" => Some(key.0.clone()),
        other => return Err(bad(format!("an image record of source {other:?}"))),
    };
    Ok((rec.id, label))
}

/// The attempt `prepare` resolves: its id (`<job>.<attempt>`) and the folders the output pool lent it, by output name.
pub(super) struct Attempt<'a> {
    pub id: &'a str,
    pub pooled: &'a [crate::sync::outputs::Pooled],
    /// The `{jobs}` the grant ran the job at ([`forseti::size`]; 0 reads as one).
    pub jobs: u32,
    /// An overlay mounts in its folder ([`super::LaunchReq::layers`]); without one a `cow` use is a copy.
    pub layers: bool,
}

/// The output mounts of MOUNTS (`mounts_for`'s, outputs first, one per declared output of OUTPUTS): an output the pool
/// lent a folder for (POOLED: its name and the folder, `Lease::path`) mounts that folder; the others keep the attempt's
/// own. The runner reads the build output from these, never from the slot.
fn output_mounts(
    mounts: &[cache::Mount],
    outputs: &[forseti::OutputDecl],
    pooled: &[crate::sync::outputs::Pooled],
) -> Vec<OutputMount> {
    mounts
        .iter()
        .filter(|m| m.kind == MountKind::Output)
        .zip(outputs)
        .map(|(m, o)| {
            let lent = pooled.iter().find(|p| p.name == o.name);
            OutputMount {
                layer: lent.and_then(|p| p.layer.as_ref()).map(|l| Overlay {
                    upper: l.upper.clone(),
                    work: l.work.clone(),
                    below: l.below.clone(),
                }),
                host: lent.map_or_else(|| m.host.clone(), |p| p.path.clone()),
                inside: m.inside.clone(),
            }
        })
        .collect()
}

/// The output mounts OUTPUTS (`output_mounts`'s: one per declared output of DECLS, in order, then any other) as a stage
/// with its own layer over its tree mounts them: each declared one at its path under the stage's folder CWD, where the
/// tool writes it ([`jord::linux::overlay::output_inside`]); the others (an artifact build's folder) as they are.
fn in_layer(
    outputs: Vec<OutputMount>,
    decls: &[forseti::OutputDecl],
    cwd: &Path,
) -> Vec<OutputMount> {
    outputs
        .into_iter()
        .enumerate()
        .map(|(i, mut m)| {
            if let Some(d) = decls.get(i) {
                m.inside = jord::linux::overlay::output_inside(cwd, d);
            }
            m
        })
        .collect()
}

/// The caches SPEC's job uses, as the mounts read them ([`cache::spec_caches`]).
fn suite_caches(spec: &JobSpec) -> Vec<SuiteCache> {
    cache::spec_caches(spec)
}

/// An attempt of SPEC (id ATTEMPT, `<job>.<attempt>`) in DIR ended: its private caches go with it (a private cache's
/// `keep` is `0s`; every cache of a networked job is private, so what its network brought is never read by another job).
pub(super) fn attempt_ended(
    b: &saman::Blocking,
    root: &Path,
    dir: &Path,
    spec: &JobSpec,
    attempt: &str,
) -> villa::Result<()> {
    let caches = suite_caches(spec);
    if !caches
        .iter()
        .any(|c| c.sharing == forseti::Sharing::Private)
    {
        return Ok(());
    }
    let outputs_dir = dir.join(OUTPUTS_DIR);
    let job = CacheJob {
        root,
        project: spec.project.as_str(),
        trust: spec.trust,
        role: spec.role,
        id: attempt,
        outputs_dir: &outputs_dir,
    };
    let mut reg = Register::open(b, root)?;
    cache::remove_private(b, &mut reg, &job, &caches)
}

/// The command line of a `files` download (a fetch with no steps): the runner's own `EXE files-fetch`, which reads the
/// lists the pins name in SRC and downloads them through a proxy of its own into the artifact's part. None for any other
/// job.
pub(super) fn files_job(
    b2: &saman::Blocking,
    root: &Path,
    exe: &Path,
    dir: &Path,
    src: &Path,
    spec: &JobSpec,
    net_hosts: &[String],
) -> villa::Result<Option<Vec<String>>> {
    let Some(b) = spec.derived.build.as_ref() else {
        return Ok(None);
    };
    if b.kind != "fetch" || !b.steps.is_empty() {
        return Ok(None);
    }
    let part = match Store::at(root).begin_at(
        b2,
        dir,
        spec.project.as_str(),
        variant(spec, &b.kind),
        &b.kind,
        &b.key,
    )? {
        Begun::Part(p) => p.release(),
        // the key is here already: the download goes to a folder of its attempt's, which [`done`] never commits
        Begun::Present(_) => {
            let spare = dir.join(OUTPUTS_DIR).join("present");
            eitri::fs::create_dir_all(b2, &spare)
                .map_err(|e| villa::Error::io(format!("{}: {e}", spare.display())))?;
            spare
        }
    };
    let at = DownloadAt {
        root,
        exe,
        dir,
        src,
    };
    Ok(Some(download_argv(b2, &at, spec, net_hosts, &part)?))
}

/// The attempt's file of the hub's download list (`derived.fetch.list`).
const LIST_FILE: &str = "download-list";

/// Where a download phase runs: the runner's folder ROOT (the blob store is under it), its binary EXE, the attempt's
/// folder DIR and the source SRC.
#[derive(Clone, Copy)]
pub(super) struct DownloadAt<'a> {
    pub root: &'a Path,
    pub exe: &'a Path,
    pub dir: &'a Path,
    pub src: &'a Path,
}

/// The command line of the download phase of a fetch (`EXE files-fetch`): it reads the lists the pins name in SRC, or the
/// list the hub made from the preset's `[fetch.list]` (`derived.fetch.list`, written to the attempt's folder DIR as a
/// file the command names with `--list-file`, and then the pins are not read), and writes the files into OUT, the
/// artifact's part, through a proxy of its own. It runs with the hosts NET_HOSTS and records what it reached in DIR.
pub(super) fn download_argv(
    b2: &saman::Blocking,
    at: &DownloadAt,
    spec: &JobSpec,
    net_hosts: &[String],
    out: &Path,
) -> villa::Result<Vec<String>> {
    let DownloadAt {
        root,
        exe,
        dir,
        src,
    } = *at;
    let text = |p: &Path| p.display().to_string();
    let mut argv = vec![
        text(exe),
        "files-fetch".to_string(),
        "--src".into(),
        text(src),
        "--out".into(),
        text(out),
        "--reached".into(),
        text(&dir.join(crate::net::REACHED_FILE)),
        "--refused".into(),
        text(&dir.join(crate::net::REFUSED_FILE)),
        "--store".into(),
        text(root),
    ];
    let fetch = spec.derived.fetch.as_ref();
    if let Some(list) = fetch.and_then(|f| f.list.as_deref()) {
        // the hub's list, in a file of the attempt: the download reads it and no pin
        let file = dir.join(LIST_FILE);
        eitri::replace_file(b2, &file, list.as_bytes())
            .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))?;
        argv.extend(["--list-file".to_string(), text(&file)]);
    } else {
        for p in fetch.iter().flat_map(|f| &f.pins) {
            argv.extend(["--pin".to_string(), p.clone()]);
        }
    }
    for h in net_hosts {
        argv.extend(["--host".to_string(), h.clone()]);
    }
    Ok(argv)
}

/// The host plan of a health check's canary that the hub gave no image (this machine's own runner has none): the
/// canary `true`, run with no container. None for any other job: a job with no image stays a container job, refused.
pub(super) fn canary_on_host(spec: &JobSpec, image: Option<&str>) -> Option<Plan> {
    let canary = spec.kind == forseti::Kind::Canary && spec.command == ["true"];
    (canary && image.is_none()).then(|| Plan::Host {
        argv: spec.command.clone(),
        env: vec![],
        cwd: None,
    })
}

/// Resolves SPEC for `launch`: ATTEMPT is `<job>.<attempt>`, SRC the source the job reads, DIR its folder under ROOT.
pub(super) fn prepare(
    b2: &saman::Blocking,
    root: &Path,
    dir: &Path,
    src: &Path,
    spec: &JobSpec,
    at: &Attempt,
    ra: &RunnerArgs,
) -> villa::Result<Plan> {
    let (attempt, pooled) = (at.id, at.pooled);
    let store = Store::at(root);
    let project = spec.project.as_str();
    if let Some(b) = &spec.derived.build
        && b.kind == "image"
    {
        return image_job(b2, root, dir, src, spec, at, ra).map(|argv| Plan::Host {
            argv,
            env: vec![],
            cwd: None,
        });
    }
    if spec.derived.host {
        return host_stage(b2, root, dir, src, spec, at, &ra.own);
    }
    let mut image = ImageRef::Name("job".into());
    let mut uses: Vec<UseMount> = vec![];
    let mut ctx = Ctx {
        src: WORK.into(),
        // only an artifact build has a build folder; a stage's outputs are its preset's (`{out:NAME}`)
        build: spec
            .derived
            .build
            .as_ref()
            .map_or_else(String::new, |_| BUILD_INSIDE.into()),
        outputs: spec
            .derived
            .outputs
            .iter()
            .map(|o| {
                (
                    o.name.clone(),
                    forseti::outputs::contract(&spec.cwd, o).inside,
                )
            })
            .collect(),
        jobs: at.jobs.max(1),
        keys: spec.keys.iter().cloned().collect::<BTreeSet<_>>(),
        island: jord::ownvar::island(&ra.own).map(String::from),
        ..Ctx::default()
    };
    let using = Using {
        b: b2,
        store: &store,
        spec,
        job_dir: dir,
        layers: at.layers,
    };
    for u in spec.artifacts.iter() {
        use_of(b2, &using, u, &mut image, &mut uses, &mut ctx.arts)?;
    }
    // the caches, by role
    let outputs_dir = dir.join(OUTPUTS_DIR);
    let job = CacheJob {
        root,
        project,
        trust: spec.trust,
        role: spec.role,
        id: attempt,
        outputs_dir: &outputs_dir,
    };
    // a networked job (its entry has `hosts`) keeps nothing in common with another: its caches are private, and no pooled
    // output folder is lent to it (what the network brought is gone with the attempt)
    let networked = !spec.derived.hosts.is_empty();
    let specs = suite_caches(spec);
    let mounts = cache::mounts_for(&job, &spec.derived.outputs, &specs);
    let pooled: &[crate::sync::outputs::Pooled] = if networked { &[] } else { pooled };
    let mut outputs = output_mounts(&mounts, &spec.derived.outputs, pooled);
    // every pooled output is mounted by the one contract, whatever the stage writes: at the tool's default path
    // (`/work/<cwd>/<path>`), and named by the point's variable (below)
    outputs = in_layer(outputs, &spec.derived.outputs, &spec.cwd);
    for o in &outputs {
        eitri::fs::create_dir_all(b2, &o.host)
            .map_err(|e| villa::Error::io(format!("{}: {e}", o.host.display())))?;
    }
    // an artifact build writes its build folder (`{build}`), which `done` reads its `keep` from
    if spec.derived.build.is_some() {
        let host = build_dir(dir);
        eitri::fs::create_dir_all(b2, &host)
            .map_err(|e| villa::Error::io(format!("{}: {e}", host.display())))?;
        outputs.push(OutputMount {
            layer: None,
            host,
            inside: BUILD_INSIDE.into(),
        });
    }
    // R1: each cache is in the register before its folder is made (a folder that is made and not registered is `unknown`)
    if mounts.iter().any(|m| m.kind == MountKind::Cache) {
        let mut reg = Register::open(b2, root)?;
        cache::register(b2, &mut reg, &job, &specs, &mounts, epoch_s())?;
    }
    let mut caches = vec![];
    for m in mounts.iter().filter(|m| m.kind == MountKind::Cache) {
        for d in std::iter::once(&m.host).chain(m.gate_ro.as_ref().map(|(h, _)| h)) {
            eitri::fs::create_dir_all(b2, d)
                .map_err(|e| villa::Error::io(format!("{}: {e}", d.display())))?;
        }
        caches.push(CacheMount {
            host: m.host.clone(),
            inside: m.inside.clone(),
            gate_ro: m.gate_ro.clone(),
        });
    }
    for c in &spec.derived.caches {
        ctx.caches.insert(c.name.clone(), c.inside.clone());
        if spec.role == Role::Author && c.sharing != forseti::Sharing::Private && !networked {
            ctx.gates
                .insert(c.name.clone(), format!("{GATE_CACHE_INSIDE}/{}", c.name));
        }
    }
    // a command artifact's build writes the artifact's part folder
    let build = spec.derived.build.as_ref();
    let mut out = None;
    if let Some(b) = build {
        let part =
            match store.begin_at(b2, dir, project, variant(spec, &b.kind), &b.kind, &b.key)? {
                Begun::Part(p) => p.release(),
                // the key is here already: the build writes a folder of its attempt's, which [`done`] never commits
                Begun::Present(_) => {
                    let spare = dir.join(OUTPUTS_DIR).join("present");
                    eitri::fs::create_dir_all(b2, &spare)
                        .map_err(|e| villa::Error::io(format!("{}: {e}", spare.display())))?;
                    spare
                }
            };
        ctx.out = Some(OUT_INSIDE.into());
        out = Some(part);
        // a fetch whose steps name `{prev}` starts from the newest earlier folder of its entry: the job's own copy of it
        // (hard links), so a removal of the original during the job takes nothing from it; none is an empty folder
        if b.kind == "fetch" && b.steps.iter().flatten().any(|s| s.contains("{prev}")) {
            if ctx.arts.contains_key(PREV_NAME) {
                return Err(villa::Error::invalid(format!(
                    "a fetch that names {{prev}} may not use an artifact named {PREV_NAME}"
                )));
            }
            let fetch = variant(spec, "fetch");
            let earlier =
                crate::artifact::fetch::newest(b2, &store, project, fetch, &b.name, &b.key);
            let host = dir.join("prev");
            // a prepare made again in the same folder makes its copy again
            if eitri::fs::present(b2, &host) {
                eitri::fs::remove_dir_all(b2, &host)
                    .map_err(|e| villa::Error::io(format!("{}: {e}", host.display())))?;
            }
            crate::artifact::fetch::link_copy(b2, earlier.as_deref(), &host)?;
            uses.push(UseMount::Dir {
                host,
                name: PREV_NAME.into(),
            });
            ctx.prev = Some(PREV_INSIDE.into());
        }
    }
    // the argv and the variables; the job's tools are looked up in its image before its command, whatever command it is
    // now (the pack's, or a units plan's)
    let argv = match build {
        Some(b) => command::container_argv(&b.steps, &ctx)?,
        None => {
            let command = if spec.derived.expand {
                expand::expand(&command_of(spec), &ctx)?
            } else {
                spec.command.clone()
            };
            forseti::toolcheck::argv(&spec.derived.tools, image_name(spec), command)
        }
    };
    let mut pairs: Vec<(String, String)> = vec![];
    for c in &spec.derived.caches {
        pairs.extend(c.env.iter().cloned());
        if spec.role == Role::Author && !networked {
            pairs.extend(c.readonly_env.iter().cloned());
        }
    }
    // each cache whose tool keeps its own size gets its share (`size-env`): the tool trims at write time
    pairs.extend(cache::size_vars(&specs));
    // a tool that reads its output folder from a variable gets the contract's path, before the stage's own variables
    for o in &spec.derived.outputs {
        pairs.extend(forseti::outputs::contract(&spec.cwd, o).env);
    }
    pairs.extend(spec.derived.env.iter().cloned());
    let (env, key_vars) = if spec.derived.expand || !pairs.is_empty() {
        let e = expand::expand_env(&pairs, &ctx)?;
        (e.vars, e.keys)
    } else {
        (vec![], vec![])
    };
    Ok(Plan::Run(Box::new(Run {
        image,
        argv,
        uses,
        out,
        outputs,
        caches,
        env,
        key_vars,
    })))
}

/// The command a job runs, before its placeholders are expanded: a job in the machine's jobserver has no jobs flag of its
/// own ([`expand::without_jobs_flag`]).
fn command_of(spec: &JobSpec) -> Vec<String> {
    let stage = if spec.derived.jobserver {
        expand::without_jobs_flag(&spec.command)
    } else {
        spec.command.clone()
    };
    match &spec.derived.debug {
        Some(d) => super::debug_command::wrap(&d.adapter, stage),
        None => stage,
    }
}

/// The image that SPEC's job runs in, for a person: the image artifact, else the digest of its key (`Ctx::start` starts it
/// in no other), else the runners' own.
fn image_name(spec: &JobSpec) -> &str {
    spec.artifacts
        .iter()
        .find(|u| u.kind == "image" && matches!(u.use_.as_str(), "image" | "toolchain"))
        .map(|u| u.name.as_str())
        .or(spec.derived.toolchain.as_deref())
        .unwrap_or("the runners' own, runners.image")
}

/// A `host` stage's command: expanded with the host's own folders (the source, the output folders and caches the
/// container job would mount), run in the attempt's transient scope with no container. It uses no artifact and holds no
/// key: neither has a place without a container. OWN: what the runner itself sets, after the job's own variables.
fn host_stage(
    b: &saman::Blocking,
    root: &Path,
    dir: &Path,
    src: &Path,
    spec: &JobSpec,
    at: &Attempt,
    own: &[OwnVar],
) -> villa::Result<Plan> {
    if !spec.artifacts.is_empty() || !spec.keys.is_empty() {
        return Err(bad("a host stage uses no artifact and no key"));
    }
    let project = spec.project.as_str();
    let outputs_dir = dir.join(OUTPUTS_DIR);
    let job = CacheJob {
        root,
        project,
        trust: spec.trust,
        role: spec.role,
        id: at.id,
        outputs_dir: &outputs_dir,
    };
    let specs: Vec<SuiteCache> = spec.derived.caches.iter().map(SuiteCache::from).collect();
    let mounts = cache::mounts_for(&job, &spec.derived.outputs, &specs);
    let outputs = output_mounts(&mounts, &spec.derived.outputs, at.pooled);
    // R1: a host stage's caches are items before their folders are made, as a container job's are
    if mounts.iter().any(|m| m.kind == MountKind::Cache) {
        let mut reg = Register::open(b, root)?;
        cache::register(b, &mut reg, &job, &specs, &mounts, epoch_s())?;
    }
    let mut ctx = Ctx {
        src: src.display().to_string(),
        jobs: at.jobs.max(1),
        island: jord::ownvar::island(own).map(String::from),
        ..Ctx::default()
    };
    for (o, m) in spec.derived.outputs.iter().zip(&outputs) {
        eitri::fs::create_dir_all(b, &m.host)
            .map_err(|e| villa::Error::io(format!("{}: {e}", m.host.display())))?;
        ctx.outputs
            .insert(o.name.clone(), m.host.display().to_string());
    }
    for (c, m) in spec
        .derived
        .caches
        .iter()
        .zip(mounts.iter().filter(|m| m.kind == MountKind::Cache))
    {
        eitri::fs::create_dir_all(b, &m.host)
            .map_err(|e| villa::Error::io(format!("{}: {e}", m.host.display())))?;
        ctx.caches
            .insert(c.name.clone(), m.host.display().to_string());
    }
    let argv = if spec.derived.expand {
        expand::expand(&command_of(spec), &ctx)?
    } else {
        spec.command.clone()
    };
    let mut pairs: Vec<(String, String)> = vec![];
    for c in &spec.derived.caches {
        pairs.extend(c.env.iter().cloned());
    }
    // as a container job: each cache whose tool keeps its own size gets its share
    pairs.extend(cache::size_vars(&specs));
    pairs.extend(spec.derived.env.iter().cloned());
    let mut env = expand::expand_env(&pairs, &ctx)?.vars;
    env.extend(own.iter().map(|v| {
        let (name, value) = v.pair();
        (name.to_string(), value.to_string())
    }));
    let cwd = if spec.cwd == Path::new(".") || spec.cwd.as_os_str().is_empty() {
        src.to_path_buf()
    } else {
        src.join(&spec.cwd)
    };
    Ok(Plan::Host {
        argv,
        env,
        cwd: Some(cwd),
    })
}

/// The job whose artifact uses [`use_of`] resolves: the caller's blocking token B (an image use asks podman), the
/// runner's STORE, the job's SPEC and its folder JOB_DIR. A function at the argument limit carries the token in its
/// context.
struct Using<'a> {
    b: &'a saman::Blocking,
    store: &'a Store,
    spec: &'a JobSpec,
    job_dir: &'a Path,
    /// [`Attempt::layers`].
    layers: bool,
}

/// One use U of an artifact by the job of J: a read-only mount (into USES, its path inside in ARTS), or the IMAGE the
/// job runs in.
fn use_of(
    b2: &saman::Blocking,
    j: &Using<'_>,
    u: &ArtifactUse,
    image: &mut ImageRef,
    uses: &mut Vec<UseMount>,
    arts: &mut BTreeMap<String, String>,
) -> villa::Result<()> {
    let Using {
        b,
        store,
        spec,
        job_dir,
        layers,
    } = *j;
    let project = spec.project.as_str();
    if !name_ok(&u.name) {
        return Err(bad(format!(
            "an artifact's name is a plain word, not {:?}",
            u.name
        )));
    }
    let missing = || {
        villa::Error::unavailable(format!(
            "the artifact {} ({}) is not on this runner",
            u.name, u.key.0
        ))
    };
    let dir = committed(b2, store, project, spec.role, &u.kind, &u.key).ok_or_else(missing)?;
    // `at` places a `command` or `fetch` artifact under the job's tree: no other use takes it
    if u.at.is_some()
        && !(matches!(u.kind.as_str(), "command" | "fetch")
            && matches!(u.use_.as_str(), "ro" | "cow"))
    {
        return Err(bad(format!(
            "`at` is for a command or fetch artifact used ro or cow, not a {} used {}",
            u.kind, u.use_
        )));
    }
    match (u.kind.as_str(), u.use_.as_str()) {
        // a `command` or a `fetch` artifact: a read-only bind, or a `cow` overlay over it (a copy of it where none mounts), at
        // `/art/NAME` or under the job's tree (`at`)
        ("command" | "fetch", "ro") => {
            match &u.at {
                Some(at) => uses.push(UseMount::At {
                    host: dir,
                    name: u.name.clone(),
                    at: at.clone(),
                }),
                None => uses.push(UseMount::Dir {
                    host: dir,
                    name: u.name.clone(),
                }),
            }
            arts.insert(u.name.clone(), inside_of(u));
        }
        // no overlay mounts here: a copy of the attempt's own, at the same place (an artifact is never left out, whatever
        // its size)
        ("command" | "fetch", "cow") if !layers => {
            let cow = job_dir.join("cow").join(&u.name);
            let host = cow.join("copy");
            eitri::fs::create_dir_all(b2, &cow)
                .map_err(|e| villa::Error::io(format!("{}: {e}", cow.display())))?;
            crate::sync::slot::own_copy(b2, &dir, &host).map_err(|e| {
                villa::Error::io(format!("the job's copy of the artifact {}: {e}", u.name))
            })?;
            uses.push(UseMount::Copy {
                host,
                name: u.name.clone(),
                at: u.at.clone(),
            });
            arts.insert(u.name.clone(), inside_of(u));
        }
        ("command" | "fetch", "cow") => {
            // the changes are the attempt's own folders, gone with it; the artifact is never written
            let cow = job_dir.join("cow").join(&u.name);
            let (upper, work) = (cow.join("upper"), cow.join("work"));
            for d in [&upper, &work] {
                eitri::fs::create_dir_all(b2, d)
                    .map_err(|e| villa::Error::io(format!("{}: {e}", d.display())))?;
            }
            uses.push(UseMount::Cow {
                host: dir,
                name: u.name.clone(),
                at: u.at.clone(),
                upper,
                work,
            });
            arts.insert(u.name.clone(), inside_of(u));
        }
        ("image", "ro") => {
            let (id, label) = image_of(b, &dir, &u.key)?;
            if label.as_deref() != Some(u.key.0.as_str()) {
                return Err(bad(format!(
                    "the image of {} does not carry its key's label",
                    u.name
                )));
            }
            uses.push(UseMount::Image {
                id,
                name: u.name.clone(),
            });
            arts.insert(u.name.clone(), format!("{ART_INSIDE}/{}", u.name));
        }
        ("image", "image" | "toolchain") => {
            if !matches!(image, ImageRef::Name(_)) {
                return Err(bad("a job runs in one image: it names two"));
            }
            let (id, label) = image_of(b, &dir, &u.key)?;
            *image = ImageRef::Id {
                id,
                key: u.key.clone(),
                label,
            };
        }
        (kind, how) => {
            return Err(bad(format!(
                "a {kind} artifact has no use {how:?} (a command is used ro; an image ro, image or toolchain)"
            )));
        }
    }
    Ok(())
}

/// Where a job sees the artifact U: under its tree at `at`, else at `/art/NAME` (`{art:NAME}`).
fn inside_of(u: &ArtifactUse) -> String {
    match &u.at {
        Some(at) => format!("{WORK}/{at}"),
        None => format!("{ART_INSIDE}/{}", u.name),
    }
}

/// The command line of an image artifact's job: a pull by digest, or a build from the tree (the builder shared with
/// the hub's own machine, [`image::job_argv`]).
///
/// A build gets the runner's package cache of its project, trust and role (a `shared` cache of the runner's cache tree,
/// registered with the disk register like every cache, so its age and size follow the disk rules): what dnf and mise
/// download stays between builds. A package is named by its checksum, which dnf and mise check, and the image's key
/// does not read the cache. A gate's build never reads an author's cache.
fn image_job(
    b2: &saman::Blocking,
    root: &Path,
    dir: &Path,
    src: &Path,
    spec: &JobSpec,
    at: &Attempt,
    ra: &RunnerArgs,
) -> villa::Result<Vec<String>> {
    let b = spec.derived.build.as_ref().ok_or_else(|| bad("no build"))?;
    let outputs_dir = dir.join(OUTPUTS_DIR);
    let job = CacheJob {
        root,
        project: spec.project.as_str(),
        trust: spec.trust,
        role: spec.role,
        id: at.id,
        outputs_dir: &outputs_dir,
    };
    let specs = [image_build_cache()];
    let mounts = cache::mounts_for(&job, &[], &specs);
    let host = &mounts[0].host;
    // the entry first (R1), then the folder
    cache::register(
        b2,
        &mut Register::open(b2, root)?,
        &job,
        &specs,
        &mounts,
        epoch_s(),
    )?;
    eitri::fs::create_dir_all(b2, host)
        .map_err(|e| villa::Error::io(format!("{}: {e}", host.display())))?;
    // its first base input (the Containerfile's first `FROM` by digest), made present here by a pull or a copy: the
    // build's base by image ID, since a copied image has no repository digest for its `FROM` to find
    let store = Store::at(root);
    let from = match spec
        .artifacts
        .iter()
        .find(|u| u.kind == "image" && u.use_ == "base")
    {
        Some(u) => {
            let at = committed(
                b2,
                &store,
                spec.project.as_str(),
                spec.role,
                &u.kind,
                &u.key,
            )
            .ok_or_else(|| {
                villa::Error::unavailable(format!(
                    "the base {} ({}) is not on this runner",
                    u.name, u.key.0
                ))
            })?;
            Some(image_of(b2, &at, &u.key)?.0)
        }
        None => None,
    };
    let mut argv = vec!["podman".to_string()];
    argv.extend(image::job_argv(b2, b, src, host, dir, ra, from.as_deref())?);
    Ok(argv)
}

/// The image build's package cache's budget, GiB: what dnf and mise keep between builds.
const IMAGE_BUILD_BUDGET_GIB: u64 = 8;

/// The image build's package cache as the register holds it. A cache that has a budget is one its owner sized, which the
/// disk guard takes after every cheaper kind of item (`forseti::disk::plan`): the guard knows no cache by name.
fn image_build_cache() -> SuiteCache {
    SuiteCache {
        name: cache::IMAGE_BUILD_CACHE.into(),
        inside: BUILD_CACHE_INSIDE.into(),
        sharing: forseti::Sharing::Shared,
        budget_bytes: Some(IMAGE_BUILD_BUDGET_GIB << 30),
        size_env: None,
    }
}

/// An artifact build ended: PASSED (the job's verdict) commits what it made into the store, else drops it. A key the
/// store holds already answers [`super::ArtifactEnd::AlreadyPresent`] and leaves the store as it is.
pub(super) fn done(
    b2: &saman::Blocking,
    root: &Path,
    dir: &Path,
    spec: &JobSpec,
    passed: bool,
) -> villa::Result<super::ArtifactEnd> {
    done_with(b2, root, dir, spec, passed, &|id| {
        crate::sync::guard::remove_image(b2, id)
    })
}

/// [`done`] with RM_IMAGE as the way a podman image is removed (the guard's `image rm`), so a test needs no podman.
pub(super) fn done_with(
    b2: &saman::Blocking,
    root: &Path,
    dir: &Path,
    spec: &JobSpec,
    passed: bool,
    rm_image: &dyn Fn(&str) -> std::io::Result<()>,
) -> villa::Result<super::ArtifactEnd> {
    let Some(b) = &spec.derived.build else {
        return Ok(super::ArtifactEnd::Committed);
    };
    let store = Store::at(root);
    let project = spec.project.as_str();
    let mut reg = Register::open(b2, root)?;
    let now = epoch_s();
    match b.kind.as_str() {
        "command" => {
            let Begun::Part(part) = store.resume_at(
                b2,
                dir,
                project,
                variant(spec, "command"),
                "command",
                &b.key,
            )?
            else {
                return Ok(super::ArtifactEnd::AlreadyPresent);
            };
            command::finish(
                b2,
                part,
                passed,
                &build_dir(dir),
                b.keep.as_ref(),
                &mut reg,
                now,
            )?;
        }
        "fetch" => {
            let Begun::Part(part) =
                store.resume_at(b2, dir, project, variant(spec, "fetch"), "fetch", &b.key)?
            else {
                return Ok(super::ArtifactEnd::AlreadyPresent);
            };
            // the hosts its proxy connected to (a job that connected to none has no file)
            let reached = eitri::fs::read_to_string(b2, dir.join(crate::net::REACHED_FILE))
                .map(|t| crate::net::reached_hosts(&t))
                .unwrap_or_default();
            let of = crate::artifact::fetch::FetchOf {
                key: &b.key.0,
                name: &b.name,
            };
            crate::artifact::fetch::finish(b2, part, passed, of, &reached, &mut reg, now)?;
        }
        "image" => {
            // the image this job built (its iidfile) is named on the job folder's item before anything else happens, so
            // it has an owner until an artifact takes it: whatever ends without a commit drops it (design 3.6, R4)
            let job_item = dir
                .strip_prefix(root)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let built = if b.image.as_ref().is_some_and(|i| i.digest.is_none()) {
                image::built_id(b2, &dir.join(image::IIDFILE))
                    .ok()
                    .filter(|id| !id.is_empty())
            } else {
                None
            };
            if let Some(id) = &built
                && reg.get(&job_item).is_some()
            {
                reg.transition(b2, &job_item, Change::Image(id.clone()), now)?;
            }
            let drop_built = |reg: &Register| {
                if let Some(id) = &built
                    && !reg.image_owned_besides(id, &job_item)
                    && let Err(e) = rm_image(id)
                {
                    tracing::warn!(image = %id, error = %e, "a built image that no artifact names stays");
                }
            };
            let Begun::Part(part) =
                store.begin_at(b2, dir, project, variant(spec, "image"), "image", &b.key)?
            else {
                drop_built(&reg);
                return Ok(super::ArtifactEnd::AlreadyPresent);
            };
            if !passed {
                part.abandon(b2);
                drop_built(&reg);
                return Ok(super::ArtifactEnd::Committed);
            }
            let recorded = (|| {
                let i = b.image.as_ref().ok_or_else(|| bad("no image recipe"))?;
                let (id, source, reference) = match &i.digest {
                    Some(d) => {
                        let r = format!("{}@{d}", i.repo);
                        (image::id_of(b2, &r)?, "pulled", Some(r))
                    }
                    None => (
                        image::built_id(b2, &dir.join(image::IIDFILE))?,
                        "built",
                        None,
                    ),
                };
                if source == "built"
                    && image::label_of(b2, &id)?.as_deref() != Some(b.key.0.as_str())
                {
                    return Err(bad(format!(
                        "the image built for {} does not carry its key's label",
                        b.key.0
                    )));
                }
                Ok(Recorded {
                    id,
                    source: source.into(),
                    reference,
                })
            })();
            match recorded {
                Ok(rec) => commit_image(b2, part, &rec, &mut reg, now)?,
                Err(e) => {
                    part.abandon(b2);
                    drop_built(&reg);
                    return Err(e);
                }
            }
        }
        _ => {}
    }
    Ok(super::ArtifactEnd::Committed)
}

/// Commits an image artifact's PART with its RECORD (REC) into REG at NOW: one artifact item, whose part the podman
/// image is (artifact placement spec §7.1), so the guard removes the folder and the image together.
fn commit_image(
    b: &saman::Blocking,
    part: crate::artifact::store::PartDir,
    rec: &Recorded,
    reg: &mut Register,
    now: u64,
) -> villa::Result<()> {
    crate::artifact::image::commit(b, part, rec, reg, now).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::{OutputDecl, Point, Reuse, TrimDecl};

    /// A health check's canary as the hub sends it: `true`, of kind canary.
    fn canary() -> JobSpec {
        let mut s = crate::serve::tests_spec();
        s.kind = forseti::Kind::Canary;
        s.command = vec!["true".into()];
        s
    }

    fn host_argv(p: Option<Plan>) -> Option<Vec<String>> {
        match p {
            Some(Plan::Host { argv, .. }) => Some(argv),
            _ => None,
        }
    }

    /// [D] pure (health-check fault 2, since 84e4c8be0: this machine's runner has no image, and its canary was refused
    /// every 5 minutes): the canary `true` with no image runs on the host
    #[test]
    fn the_health_canary_runs_on_the_host_without_an_image() {
        assert_eq!(
            host_argv(canary_on_host(&canary(), None)),
            Some(vec!["true".to_string()])
        );
    }

    /// [D] pure: a user's job with no image stays refused (no host plan), whatever its command; a canary of another
    /// command, or one given an image, is no host plan either
    #[test]
    fn a_user_job_without_an_image_stays_refused() {
        let mut user = crate::serve::tests_spec();
        user.command = vec!["true".into()];
        for kind in [
            forseti::Kind::Other,
            forseti::Kind::Check,
            forseti::Kind::Test,
        ] {
            user.kind = kind;
            assert!(host_argv(canary_on_host(&user, None)).is_none(), "{kind:?}");
        }
        let mut other = canary();
        other.command = vec!["sh".into(), "-c".into(), "true".into()];
        assert!(host_argv(canary_on_host(&other, None)).is_none());
        assert!(host_argv(canary_on_host(&canary(), Some("img"))).is_none());
    }

    /// [D] tmpfs (placement spec §6.2, §11 M2): an image copied from another runner (its record's source `copied`, its ID
    /// checked against the source's digest at the import) is used by its key, as a pulled one is: a base or a
    /// toolchain copied here runs
    #[test]
    fn a_copied_image_is_used_by_its_key() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let key = ArtifactKey("c".repeat(64));
            let rec = Recorded {
                id: "0123456789ab".into(),
                source: "copied".into(),
                reference: None,
            };
            eitri::replace_file(
                b,
                &t.path().join(RECORD),
                serde_json::to_string(&rec).unwrap().as_bytes(),
            )
            .unwrap();
            let (id, label) = image_of(b, t.path(), &key).unwrap();
            assert_eq!((id.as_str(), label), ("0123456789ab", Some(key.0.clone())));
        })
        .unwrap();
    }

    /// [D] tmpfs root. A second build of a key the store holds is the same artifact (a key names its content): it
    /// passes as `already-present`, and the store is left as it was: no second commit, no infra (w5f step 9, where the
    /// hub's empty view rebuilt the desktop's six committed artifacts and every one ended `Infra: artifact`).
    #[test]
    fn a_second_build_of_a_committed_key_passes_and_leaves_the_store_unchanged() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir) = (t.path().join("runner"), t.path().join("job"));
            eitri::fs::create_dir_all(b, &root).unwrap();
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let store = Store::at(&root);
            for (kind, c) in [("command", 'a'), ("image", 'b')] {
                let key = ArtifactKey(c.to_string().repeat(64));
                let mut spec = crate::serve::tests_spec();
                spec.derived.build = Some(forseti::artifact::ArtifactBuild {
                    kind: kind.into(),
                    key: key.clone(),
                    name: "t".into(),
                    steps: vec![],
                    keep: None,
                    image: None,
                });
                let mut reg = Register::open(b, &root).unwrap();
                let part = store
                    .begin(b, spec.project.as_str(), variant(&spec, kind), kind, &key)
                    .unwrap()
                    .part()
                    .unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&part.path().join("made")),
                    "first".as_bytes(),
                )
                .unwrap();
                let at = part.commit(b, &mut reg, 1).unwrap();
                let before = (
                    eitri::fs::read_dir(b, store.dir()).unwrap().count(),
                    Register::open(b, &root).unwrap().items(),
                );
                let end = done(b, &root, &dir, &spec, true);
                assert!(
                    matches!(end, Ok(super::super::ArtifactEnd::AlreadyPresent)),
                    "{kind}: {end:?}"
                );
                assert_eq!(
                    eitri::read_string(
                        b,
                        std::path::Path::new(&at.join("made")),
                        eitri::SMALL_FILE
                    )
                    .unwrap(),
                    "first"
                );
                let after = (
                    eitri::fs::read_dir(b, store.dir()).unwrap().count(),
                    Register::open(b, &root).unwrap().items(),
                );
                assert_eq!(before, after, "{kind}: the store is unchanged");
            }
        })
        .unwrap();
    }

    /// [D] tmpfs root (artifact placement spec §7.1): an image artifact is one register item, its folder with its RECORD,
    /// and the podman image is a part of that item: no `image:<id>` item of its own the guard could remove apart from it.
    #[test]
    fn an_image_artifact_is_one_item_with_its_podman_image() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().join("runner");
            eitri::fs::create_dir_all(b, &root).unwrap();
            let store = Store::at(&root);
            let key = ArtifactKey("b".repeat(64));
            let part = store
                .begin(b, "p", forseti::artifact::Variant::Gate, "image", &key)
                .unwrap()
                .part()
                .unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            let rec = Recorded {
                id: "9".repeat(64),
                source: "built".into(),
                reference: None,
            };
            commit_image(b, part, &rec, &mut reg, 5).unwrap();
            let reg = Register::open(b, &root).unwrap();
            let items = reg.items();
            let id = forseti::artifact::item_id(forseti::artifact::Variant::Gate, "p", &key);
            assert_eq!(
                items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
                [id.as_str(), "blobs"],
                "one item of the artifact (the podman image is part of it), and the blob store its record file is linked to"
            );
            assert_eq!(reg.image_of(&id), Some(rec.id.clone()));
            let dir = store
                .path(b, "p", forseti::artifact::Variant::Gate, "image", &key)
                .unwrap();
            assert!(eitri::fs::is_file(b, dir.join(RECORD)));
        })
        .unwrap();
    }

    /// The folders of a runner, a job and a source, made.
    fn folders(b: &saman::Blocking, t: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let f = (t.join("runner"), t.join("job"), t.join("src"));
        for d in [&f.0, &f.1, &f.2] {
            eitri::fs::create_dir_all(b, d).unwrap();
        }
        f
    }

    fn fetch_spec(c: char) -> JobSpec {
        let mut spec = crate::serve::tests_spec();
        spec.derived.hosts = vec!["crates.io:443".into()];
        spec.derived.build = Some(forseti::artifact::ArtifactBuild {
            kind: "fetch".into(),
            key: ArtifactKey(c.to_string().repeat(64)),
            name: "pull".into(),
            steps: vec![vec!["get".into()]],
            keep: None,
            image: None,
        });
        spec
    }

    /// [D] tmpfs root. A fetch with no steps is the `files` download: the runner's own command (`sleipnir files-fetch`)
    /// with the pins, the hosts the hub sent, the attempt's reached and refused files and the artifact's part as its
    /// output. A fetch with steps, a `command` build and a stage run in a container as before.
    #[test]
    fn a_fetch_with_no_steps_is_the_files_download_and_runs_the_runners_own_command() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b2, t.path());
            let exe = t.path().join("sleipnir");
            let hosts = vec!["dl.example.test:443".to_string()];
            let mut files = fetch_spec('f');
            files.derived.hosts = hosts.clone();
            if let Some(b) = files.derived.build.as_mut() {
                b.steps = vec![];
            }
            files.derived.fetch = Some(forseti::FetchKeep {
                pins: vec!["lists/*.txt".into()],
                ..Default::default()
            });
            let argv = files_job(b2, &root, &exe, &dir, &src, &files, &hosts)
                .unwrap()
                .expect("a files job");
            let at = |flag: &str| {
                let i = argv
                    .iter()
                    .position(|a| a == flag)
                    .unwrap_or_else(|| panic!("{flag}: {argv:?}"));
                argv[i + 1].clone()
            };
            assert_eq!(
                &argv[..2],
                [exe.display().to_string(), "files-fetch".to_string()]
            );
            assert_eq!(at("--pin"), "lists/*.txt");
            assert_eq!(at("--host"), "dl.example.test:443");
            assert_eq!(at("--src"), src.display().to_string());
            assert_eq!(
                at("--reached"),
                dir.join(crate::net::REACHED_FILE).display().to_string()
            );
            assert_eq!(
                at("--refused"),
                dir.join(crate::net::REFUSED_FILE).display().to_string()
            );
            let out = std::path::PathBuf::from(at("--out"));
            assert!(
                out.starts_with(&dir) && eitri::fs::is_dir(b2, &out),
                "the artifact's part: {out:?}"
            );
            // steps: a container job; no build: none
            assert!(
                files_job(b2, &root, &exe, &dir, &src, &fetch_spec('g'), &hosts)
                    .unwrap()
                    .is_none(),
                "a fetch with steps"
            );
            assert!(
                files_job(
                    b2,
                    &root,
                    &exe,
                    &dir,
                    &src,
                    &crate::serve::tests_spec(),
                    &[]
                )
                .unwrap()
                .is_none(),
                "a stage"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (two-phase fetch). The download phase of a fetch whose spec holds the hub's list names it as a file of
    /// the attempt's folder (`--list-file`) that holds the list, and no pin: the fetch's own steps then run in a container
    /// after it. A spec with no list keeps its pins and no list file.
    #[test]
    fn the_download_phase_reads_the_hubs_list_from_a_file_and_no_pin() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b2, t.path());
            let exe = t.path().join("sleipnir");
            let hosts = vec!["static.example.test:443".to_string()];
            let out = root.join("part");
            let mut spec = fetch_spec('l');
            spec.derived.fetch = Some(forseti::FetchKeep {
                pins: vec!["Cargo.lock".into()],
                list: Some("https://static.example.test/a.crate abc crates/a.crate\n".into()),
                ..Default::default()
            });
            let at = DownloadAt {
                root: &root,
                exe: &exe,
                dir: &dir,
                src: &src,
            };
            let argv = download_argv(b2, &at, &spec, &hosts, &out).unwrap();
            assert!(!argv.contains(&"--pin".to_string()), "{argv:?}");
            let i = argv
                .iter()
                .position(|a| a == "--list-file")
                .unwrap_or_else(|| panic!("--list-file: {argv:?}"));
            assert_eq!(
                eitri::read_string(b2, std::path::Path::new(&argv[i + 1]), 1 << 20).unwrap(),
                "https://static.example.test/a.crate abc crates/a.crate\n"
            );
            assert!(std::path::Path::new(&argv[i + 1]).starts_with(&dir));
            spec.derived.fetch = Some(forseti::FetchKeep {
                pins: vec!["Cargo.lock".into()],
                ..Default::default()
            });
            let argv = download_argv(b2, &at, &spec, &hosts, &out).unwrap();
            assert!(
                argv.contains(&"--pin".to_string()) && !argv.contains(&"--list-file".to_string())
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root. A fetch build writes its part under the kind `fetch` and commits there, with its record; a
    /// `command` use of the same key does not find it, and a fetch that did not pass commits nothing.
    #[test]
    fn a_fetch_build_commits_under_kind_fetch_and_a_command_use_does_not_find_it() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let spec = fetch_spec('e');
            let key = spec.derived.build.as_ref().unwrap().key.clone();
            let at = Attempt {
                id: "t.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let ra = RunnerArgs::local("0000aaaa");
            let Plan::Run(r) = prepare(b, &root, &dir, &src, &spec, &at, &ra).unwrap() else {
                panic!("a container job")
            };
            let out = r.out.expect("the part is the job's out");
            eitri::fs::write(b, out.join("pkg"), "x").unwrap();
            // the job's proxy reached one host (twice), though its entry allows two: the record names the one
            eitri::fs::write(
                b,
                dir.join(crate::net::REACHED_FILE),
                "static.crates.io\nstatic.crates.io\n",
            )
            .unwrap();
            let end = done(b, &root, &dir, &spec, true).unwrap();
            assert!(
                matches!(end, super::super::ArtifactEnd::Committed),
                "{end:?}"
            );
            let store = Store::at(&root);
            let p = spec.project.as_str();
            let found = committed(b, &store, p, spec.role, "fetch", &key);
            assert!(found.is_some(), "not committed under `fetch`");
            let found = found.unwrap();
            assert!(eitri::fs::present(b, found.join("pkg")));
            assert!(eitri::fs::present(
                b,
                found.join(crate::artifact::fetch::RECORD)
            ));
            assert!(committed(b, &store, p, spec.role, "command", &key).is_none());
            // the record names the hosts the job's proxy connected to, not the ones its entry allows
            let rec =
                eitri::fs::read_to_string(b, found.join(crate::artifact::fetch::RECORD)).unwrap();
            let rec: crate::artifact::fetch::FetchRecord = serde_json::from_str(&rec).unwrap();
            assert_eq!(rec.hosts_opened, ["static.crates.io"]);
            // a failed fetch commits nothing
            let bad = fetch_spec('f');
            let bkey = bad.derived.build.as_ref().unwrap().key.clone();
            let at2 = Attempt {
                id: "t.2",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let dir2 = t.path().join("job2");
            eitri::fs::create_dir_all(b, &dir2).unwrap();
            prepare(b, &root, &dir2, &src, &bad, &at2, &ra).unwrap();
            done(b, &root, &dir2, &bad, false).unwrap();
            assert!(committed(b, &store, p, bad.role, "fetch", &bkey).is_none());
        })
        .unwrap();
    }

    /// [D] tmpfs root (incremental deps-cargo). A fetch whose steps name `{prev}` gets the newest earlier folder of the
    /// same entry as a copy of the job's own (so the disk guard's removal of the original takes nothing from it), mounted
    /// read-only, and `{prev}` names it; with no earlier folder it is an empty folder. A fetch that does not name it gets
    /// no such mount.
    #[test]
    fn a_fetch_that_names_prev_gets_a_copy_of_the_newest_earlier_folder() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, _, src) = folders(b, t.path());
            let ra = RunnerArgs::local("0000aaaa");
            let steps = vec![vec![
                "cp".to_string(),
                "-R".into(),
                "{prev}/x".into(),
                "{out}/x".into(),
            ]];
            let with_prev = |c: char| {
                let mut s = fetch_spec(c);
                s.derived.build.as_mut().unwrap().steps = steps.clone();
                s
            };
            // the job's mount of its earlier folder, and the argv
            let run = |spec: &JobSpec, job: &str| {
                let dir = t.path().join(job);
                eitri::fs::create_dir_all(b, &dir).unwrap();
                let at = Attempt {
                    id: job,
                    pooled: &[],
                    jobs: 1,
                    layers: true,
                };
                let Plan::Run(r) = prepare(b, &root, &dir, &src, spec, &at, &ra).unwrap() else {
                    panic!("a container job")
                };
                let prev = r.uses.iter().find_map(|u| match u {
                    UseMount::Dir { host, name } if name == PREV_NAME => Some(host.clone()),
                    _ => None,
                });
                (dir, r, prev)
            };
            let first = with_prev('a');
            let (dir1, r1, prev1) = run(&first, "j1");
            let prev1 = prev1.expect("a fetch that names {prev} gets the mount");
            assert!(prev1.starts_with(&dir1), "the job's own copy: {prev1:?}");
            assert!(
                eitri::fs::read_dir(b, &prev1).unwrap().next().is_none(),
                "no earlier folder: empty"
            );
            assert!(
                // the steps run as one script: the path is a word of it
                r1.argv
                    .iter()
                    .any(|a| a.contains(&format!("'{PREV_INSIDE}/x'"))),
                "{:?}",
                r1.argv
            );
            eitri::fs::write(b, r1.out.unwrap().join("x"), "one").unwrap();
            done(b, &root, &dir1, &first, true).unwrap();
            // the second fetch of the entry: a copy of the first's folder
            let (dir2, _, prev2) = run(&with_prev('b'), "j2");
            let prev2 = prev2.expect("the mount");
            assert!(prev2.starts_with(&dir2), "{prev2:?}");
            assert_eq!(
                eitri::fs::read_to_string(b, prev2.join("x")).unwrap(),
                "one"
            );
            // a fetch that does not name it
            let (_, _, none) = run(&fetch_spec('c'), "j3");
            assert_eq!(none, None);
        })
        .unwrap();
    }

    /// [D] tmpfs root. The caches of a stage with a network are private whatever its pack said: its `shared` cache
    /// is a folder of this attempt's own, and no pooled output folder is lent to it.
    #[test]
    fn a_networked_stage_with_a_shared_cache_gets_a_private_one() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let mut spec = crate::serve::tests_spec();
            spec.derived.hosts = vec!["crates.io:443".into()];
            spec.derived.caches = vec![forseti::CacheSpec {
                name: "cargo-home".into(),
                inside: "/cargo".into(),
                kind: None,
                sharing: forseti::Sharing::Shared,
                budget_gib: None,
                env: vec![],
                readonly_env: vec![],
                size_env: None,
                stats: None,
            }];
            spec.derived.outputs = vec![decl("target")];
            let pooled = [crate::sync::outputs::Pooled {
                name: "target".to_string(),
                path: PathBuf::from("/r/pool/p/o1/data"),
                layer: None,
            }];
            let at = Attempt {
                id: "t.1",
                pooled: &pooled,
                jobs: 1,
                layers: true,
            };
            let Plan::Run(r) = prepare(
                b,
                &root,
                &dir,
                &src,
                &spec,
                &at,
                &RunnerArgs::local("0000aaaa"),
            )
            .unwrap() else {
                panic!("a container job")
            };
            assert!(
                r.caches[0].host.ends_with("cargo-home@t.1"),
                "{:?}",
                r.caches[0]
            );
            assert!(
                r.outputs.iter().all(|o| !o.host.starts_with("/r/pool")),
                "a networked stage leased a pooled folder: {:?}",
                r.outputs
            );
        })
        .unwrap();
    }

    /// A spec whose one cache names its tool's size variable, with a 2 GiB budget.
    fn sized_cache_spec() -> JobSpec {
        let mut spec = crate::serve::tests_spec();
        spec.derived.caches = vec![forseti::CacheSpec {
            name: "objects".into(),
            inside: "/objects".into(),
            kind: Some("compiler".into()),
            sharing: forseti::Sharing::Shared,
            budget_gib: Some(2),
            env: vec![],
            readonly_env: vec![],
            size_env: Some("SCCACHE_CACHE_SIZE".into()),
            stats: None,
        }];
        spec
    }

    /// [D] pure (the user, 2026-12-12: the guard removed the image-build cache under "quota"): the image build's cache
    /// is registered with a budget, which is what makes the disk guard take it after every cheaper item. The guard names
    /// no cache.
    #[test]
    fn the_image_build_cache_is_registered_with_a_budget() {
        let c = image_build_cache();
        assert_eq!(c.name, cache::IMAGE_BUILD_CACHE);
        assert!(
            c.budget_bytes.is_some_and(|b| b > 0),
            "no budget: the guard would treat it as any cache: {c:?}"
        );
    }

    /// [D] pure (C6 and C9 of the concurrency audit) What a job mounts is in its live set, so the guard below the stop floor
    /// never removes a cache a running job uses: a networked job's caches are its own per attempt (`<name>@<attempt>`),
    /// an author's job also reads the gate's partition of each shared cache, and an image build mounts the runner's
    /// package cache.
    #[test]
    fn every_cache_a_job_mounts_is_in_its_live_set() {
        let has = |ids: &[String], part: &str| ids.iter().any(|i| i.contains(part));
        // a networked job: the one cache is private to the attempt
        let mut net = sized_cache_spec();
        net.derived.hosts = vec!["static.crates.io:443".into()];
        let ids = cache::mounted_item_ids(&net, "t.1");
        assert!(has(&ids, "objects@t.1"), "{ids:?}");
        assert!(!ids.iter().any(|i| i.ends_with("/objects")), "{ids:?}");
        // an author's job reads the gate's partition too
        let mut author = sized_cache_spec();
        author.role = Role::Author;
        let ids = cache::mounted_item_ids(&author, "t.1");
        assert!(has(&ids, "/author/objects"), "{ids:?}");
        assert!(has(&ids, "/gate/objects"), "{ids:?}");
        // a gate's job reads only its own
        let mut gate = sized_cache_spec();
        gate.role = Role::Gate;
        let ids = cache::mounted_item_ids(&gate, "t.1");
        assert!(!has(&ids, "/author/"), "{ids:?}");
        // an image build mounts the package cache of its project, trust and role
        let ids = cache::mounted_item_ids(&image_spec('a', Role::Gate), "t.1");
        assert!(has(&ids, "/gate/image-build"), "{ids:?}");
    }

    /// [D] tmpfs root (runner disk spec §5.3): a container job's env sets each cache's `size-env` to its budget in MiB.
    #[test]
    fn a_container_job_gets_its_caches_size_vars() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let spec = sized_cache_spec();
            let at = Attempt {
                id: "t.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let Plan::Run(r) = prepare(
                b,
                &root,
                &dir,
                &src,
                &spec,
                &at,
                &RunnerArgs::local("0000aaaa"),
            )
            .unwrap() else {
                panic!("a container job")
            };
            assert!(
                r.env
                    .iter()
                    .any(|(k, v)| k == "SCCACHE_CACHE_SIZE" && v == "2048M"),
                "{:?}",
                r.env
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner disk spec §5.3): a host stage's env sets each cache's `size-env` too.
    #[test]
    fn a_host_stage_gets_its_caches_size_vars() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let spec = sized_cache_spec();
            let at = Attempt {
                id: "t.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let Plan::Host { env, .. } = host_stage(b, &root, &dir, &src, &spec, &at, &[]).unwrap()
            else {
                panic!("a host stage")
            };
            assert!(
                env.iter()
                    .any(|(k, v)| k == "SCCACHE_CACHE_SIZE" && v == "2048M"),
                "{env:?}"
            );
        })
        .unwrap();
    }

    /// The cache items of the register at ROOT.
    fn cache_items(b: &saman::Blocking, root: &Path) -> Vec<String> {
        Register::open(b, root)
            .unwrap()
            .items()
            .into_iter()
            .filter(|i| i.kind == forseti::disk::ItemKind::Cache)
            .map(|i| i.id)
            .collect()
    }

    /// [D] tmpfs root (runner disk owners design, test 25; B11) A host stage makes its cache folders and registers them:
    /// no cache folder is left as an `unknown` item on a runner that runs host stages.
    #[test]
    fn a_host_stage_registers_its_caches() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let at = Attempt {
                id: "t.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            host_stage(b, &root, &dir, &src, &sized_cache_spec(), &at, &[]).unwrap();
            assert!(
                !cache_items(b, &root).is_empty(),
                "the cache folder of a host stage is not in the register"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (test 25; B10) A container job registers its caches before it makes their folders: a cache folder
    /// that cannot be made leaves its entry, never a folder with no entry.
    #[test]
    fn a_cache_is_registered_before_its_folder() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = folders(b, t.path());
            let spec = sized_cache_spec();
            let outputs_dir = dir.join(OUTPUTS_DIR);
            let job = CacheJob {
                root: &root,
                project: spec.project.as_str(),
                trust: spec.trust,
                role: spec.role,
                id: "t.1",
                outputs_dir: &outputs_dir,
            };
            let host = cache::mounts_for(&job, &[], &suite_caches(&spec))
                .into_iter()
                .find(|m| m.kind == MountKind::Cache)
                .unwrap()
                .host;
            // a file where the cache folder goes: the folder can not be made
            eitri::fs::create_dir_all(b, host.parent().unwrap()).unwrap();
            eitri::replace_file(b, &host, b"in the way".as_slice()).unwrap();
            let at = Attempt {
                id: "t.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let r = prepare(
                b,
                &root,
                &dir,
                &src,
                &spec,
                &at,
                &RunnerArgs::local("0000aaaa"),
            );
            assert!(r.is_err(), "the cache folder was made over a file");
            assert!(
                !cache_items(b, &root).is_empty(),
                "the cache was not registered before its folder"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (test 17; B7) An image build whose key is committed already (another job made it first) builds an
    /// image no artifact names: the job folder item names it (the iidfile's id), and the end drops it.
    #[test]
    fn an_image_build_of_a_present_key_drops_its_image() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().join("runner");
            let dir = root.join("jobs").join("t.1");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let spec = image_spec('a', Role::Gate);
            let key = ArtifactKey("a".repeat(64));
            let mut reg = Register::open(b, &root).unwrap();
            Store::at(&root)
                .begin(
                    b,
                    spec.project.as_str(),
                    variant(&spec, "image"),
                    "image",
                    &key,
                )
                .unwrap()
                .part()
                .unwrap()
                .commit(b, &mut reg, 3)
                .unwrap();
            let hex = "ab".repeat(32);
            eitri::replace_file(
                b,
                &dir.join(image::IIDFILE),
                format!("sha256:{hex}\n").as_bytes(),
            )
            .unwrap();
            let item = forseti::disk::DiskItem {
                id: "jobs/t.1".into(),
                kind: forseti::disk::ItemKind::JobFolder,
                owner: "p".into(),
                machine: String::new(),
                bytes: 0,
                last_used: 1,
                created: 1,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::PrivateKeys,
            };
            reg.add(b, item, Path::new("jobs/t.1")).unwrap();
            let asked = std::cell::RefCell::new(vec![]);
            let rm = |id: &str| {
                asked.borrow_mut().push(id.to_string());
                Ok(())
            };
            let end = done_with(b, &root, &dir, &spec, true, &rm).unwrap();
            assert!(matches!(end, super::super::ArtifactEnd::AlreadyPresent));
            assert_eq!(*asked.borrow(), vec![hex], "the built image stays");
        })
        .unwrap();
    }

    fn image_spec(c: char, role: Role) -> JobSpec {
        let mut spec = crate::serve::tests_spec();
        spec.role = role;
        spec.derived.build = Some(forseti::artifact::ArtifactBuild {
            kind: "image".into(),
            key: ArtifactKey(c.to_string().repeat(64)),
            name: "ci-rust-image".into(),
            steps: vec![],
            keep: None,
            image: Some(forseti::artifact::ImageBuild {
                containerfile: "Containerfile".into(),
                context: ".".into(),
                repo: "registry.example/p".into(),
                digest: None,
                index: None,
                allow: vec![],
            }),
        });
        spec
    }

    /// The host folder an image build's argv mounts at the recipe's cache path.
    fn build_cache_of(plan: Plan) -> PathBuf {
        let Plan::Host { argv, .. } = plan else {
            panic!("an image build is a host command")
        };
        let v = argv
            .iter()
            .find_map(|a| a.strip_suffix(":/var/cache/drgnx-build:z"))
            .unwrap_or_else(|| panic!("no package cache in {argv:?}"));
        PathBuf::from(v)
    }

    /// [D] tmpfs root. Every image build of one project, trust and role gets the same package cache, a folder of the
    /// runner's cache tree (so downloads stay between builds and the disk rules bound it, registered as a cache); a
    /// gate's build never gets an author's, and the cache is not the build's own job folder.
    #[test]
    fn image_builds_share_one_package_cache_per_role_under_the_runners_cache_tree() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir_a, src) = folders(b2, t.path());
            let dir_b = t.path().join("job2");
            eitri::fs::create_dir_all(b2, &dir_b).unwrap();
            // the build's context is made from the tree's keyed files: the recipe's Containerfile must be there
            eitri::replace_file(b2, &src.join("Containerfile"), b"FROM scratch\n").unwrap();
            let plan = |dir: &Path, c: char, role: Role, id: &str| {
                let at = Attempt {
                    id,
                    pooled: &[],
                    jobs: 1,
                    layers: true,
                };
                prepare(
                    b2,
                    &root,
                    dir,
                    &src,
                    &image_spec(c, role),
                    &at,
                    &RunnerArgs::local("0000aaaa"),
                )
                .unwrap()
            };
            let a = build_cache_of(plan(&dir_a, 'a', Role::Author, "a.1"));
            let b = build_cache_of(plan(&dir_b, 'b', Role::Author, "b.1"));
            let g = build_cache_of(plan(&dir_b, 'c', Role::Gate, "c.1"));
            assert_eq!(a, b, "two builds of one role share the cache");
            assert_ne!(a, g, "a gate never reads an author's cache");
            assert!(
                a.starts_with(root.join("cache")) && eitri::fs::is_dir(b2, &a),
                "{a:?}"
            );
            assert!(!a.starts_with(&dir_a) && !a.starts_with(&dir_b), "{a:?}");
            let rel = a.strip_prefix(&root).unwrap();
            let id = format!("cache:{}", rel.display());
            assert!(
                Register::open(b2, &root)
                    .unwrap()
                    .items()
                    .iter()
                    .any(|i| i.id == id),
                "the disk register does not hold {id}"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root. A `cow` use becomes an overlay mount whose folders are the attempt's own; an `at` use a mount
    /// under the tree; a plain `ro` use stays as it was.
    #[test]
    fn a_cow_and_an_at_use_become_their_mounts() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, _src) = folders(b, t.path());
            let store = Store::at(&root);
            let key = ArtifactKey("a".repeat(64));
            let mut spec = crate::serve::tests_spec();
            let mut reg = Register::open(b, &root).unwrap();
            let part = store
                .begin(
                    b,
                    spec.project.as_str(),
                    variant(&spec, "command"),
                    "command",
                    &key,
                )
                .unwrap()
                .part()
                .unwrap();
            part.commit(b, &mut reg, 1).unwrap();
            spec.derived.build = None;
            let use_ = |how: &str, at: Option<&str>| ArtifactUse {
                name: "deps".into(),
                kind: "command".into(),
                use_: how.into(),
                at: at.map(String::from),
                key: key.clone(),
                route: None,
                build: None,
            };
            let mounts = |u: ArtifactUse| {
                let (mut image, mut uses, mut arts) =
                    (ImageRef::Name("job".into()), vec![], BTreeMap::new());
                let using = Using {
                    b,
                    store: &store,
                    spec: &spec,
                    job_dir: &dir,
                    layers: true,
                };
                use_of(b, &using, &u, &mut image, &mut uses, &mut arts).map(|()| uses)
            };
            let m = mounts(use_("cow", None)).unwrap();
            assert!(
                matches!(&m[..], [UseMount::Cow { at: None, upper, work, .. }]
                if upper.starts_with(&dir) && work.starts_with(&dir)),
                "{m:?}"
            );
            let m = mounts(use_("cow", Some("vendor"))).unwrap();
            assert!(
                matches!(&m[..], [UseMount::Cow { at: Some(a), .. }] if a == "vendor"),
                "{m:?}"
            );
            let m = mounts(use_("ro", Some("vendor"))).unwrap();
            assert!(
                matches!(&m[..], [UseMount::At { at, .. }] if at == "vendor"),
                "{m:?}"
            );
            let m = mounts(use_("ro", None)).unwrap();
            assert!(matches!(&m[..], [UseMount::Dir { .. }]), "{m:?}");
            // a toolchain use takes no `at`
            assert!(mounts(use_("toolchain", Some("x"))).is_err());
        })
        .unwrap();
    }

    /// [D] tmpfs root. Where no overlay mounts, a `cow` use is a copy in the attempt's folder, at the same place inside: what
    /// the job writes there is not in the artifact, and a plan made again (the units listing, then the job) finds the same
    /// copy with what was written.
    #[test]
    fn a_cow_use_with_no_overlay_is_a_copy_that_leaves_the_artifact_unchanged() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, _src) = folders(b, t.path());
            let store = Store::at(&root);
            let key = ArtifactKey("a".repeat(64));
            let mut spec = crate::serve::tests_spec();
            spec.derived.build = None;
            let v = variant(&spec, "command");
            let part = store.begin(b, spec.project.as_str(), v, "command", &key);
            let part = part.unwrap().part().unwrap();
            eitri::fs::create_dir(b, part.path().join("d")).unwrap();
            eitri::replace_file(b, &part.path().join("d/lib"), b"1").unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            let artifact = part.commit(b, &mut reg, 1).unwrap();
            let text = |at: &Path| eitri::fs::read_to_string(b, at.join("d/lib")).ok();
            for (name, at) in [("deps", None), ("more", Some("vendor"))] {
                let u = ArtifactUse {
                    name: name.into(),
                    kind: "command".into(),
                    use_: "cow".into(),
                    at: at.map(String::from),
                    key: key.clone(),
                    route: None,
                    build: None,
                };
                let planned = || {
                    let using = Using {
                        b,
                        store: &store,
                        spec: &spec,
                        job_dir: &dir,
                        layers: false,
                    };
                    let (mut image, mut uses, mut arts) =
                        (ImageRef::Name("job".into()), vec![], BTreeMap::new());
                    use_of(b, &using, &u, &mut image, &mut uses, &mut arts).unwrap();
                    assert_eq!(arts.get(name), Some(&inside_of(&u)));
                    match &uses[..] {
                        [UseMount::Copy { host, at: to, .. }] if to.as_deref() == at => {
                            host.clone()
                        }
                        other => panic!("{other:?}"),
                    }
                };
                let copy = planned();
                assert!(copy.starts_with(dir.join("cow")), "{copy:?}");
                assert_eq!(text(&copy).as_deref(), Some("1"));
                // the store's files are read-only, and a job may change the mode of what is its own
                let lib = copy.join("d/lib");
                let own = std::os::unix::fs::PermissionsExt::from_mode(0o644);
                eitri::fs::set_permissions(b, &lib, own).unwrap();
                eitri::fs::write_in_place(b, &lib, b"2").unwrap();
                assert_eq!(planned(), copy);
                assert_eq!(text(&copy).as_deref(), Some("2"), "the same copy");
                assert_eq!(text(&artifact).as_deref(), Some("1"), "never written");
            }
        })
        .unwrap();
    }

    // [D] pure: the look for a job's tools names the image that runs: the artifact, the digest of the key (the runner starts
    // no other), and the setting for a job whose key names none
    #[test]
    fn the_toolcheck_names_the_image_that_runs() {
        let mut spec = crate::serve::tests_spec();
        assert!(image_name(&spec).contains("runners.image"));
        spec.derived.toolchain = Some("sha256:0a1b".into());
        assert_eq!(image_name(&spec), "sha256:0a1b");
    }

    /// [D] tmpfs root. A runner-placed stage whose image lacks a tool its project file names ends before its command,
    /// saying which, even when its command is the one a units plan put in place of the pack's (w5f step 9, and v8's
    /// item 3: the plan's template had no toolcheck, so the runner ran `gotestsum` and failed with no reason).
    #[test]
    fn a_runner_stage_whose_image_lacks_a_tool_ends_with_the_toolcheck() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, dir, src) = (
                t.path().join("runner"),
                t.path().join("job"),
                t.path().join("src"),
            );
            for d in [&root, &dir, &src] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let mut spec = crate::serve::tests_spec();
            spec.derived.tools = vec!["gotestsum".into()];
            spec.derived.toolchain = Some("sha256-0a1b".into());
            // the units plan's command, in place of the pack's
            spec.command = vec!["gotestsum".into(), "--".into(), "./one".into()];
            let plan = prepare(
                b,
                &root,
                &dir,
                &src,
                &spec,
                &Attempt {
                    id: "t.1",
                    pooled: &[],
                    jobs: 1,
                    layers: true,
                },
                &RunnerArgs::local("0000aaaa"),
            )
            .unwrap();
            let Plan::Run(r) = plan else {
                panic!("a container job")
            };
            // what the image runs, run here (no gotestsum on this path either)
            let ran = jord::tool::limited(
                b,
                Path::new("/bin/sh"),
                &[
                    vec!["-c".to_string(), "exec \"$@\"".into(), "image".into()],
                    r.argv.clone(),
                ]
                .concat(),
                &[],
                std::time::Duration::from_secs(30),
            );
            let said = match ran {
                Ok(o) => format!(
                    "{:?} {}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr)
                ),
                Err(e) => e.to_string(),
            };
            assert!(
                said.contains("Some(127)")
                    && said.contains("toolcheck: the image has no gotestsum")
                    // the image, and the line to write
                    && said.contains("the image: sha256-0a1b")
                    && said.contains("tools = [...]"),
                "{:?}: {said}",
                r.argv
            );
        })
        .unwrap();
    }

    fn decl(name: &str) -> OutputDecl {
        OutputDecl {
            name: name.into(),
            path: name.into(),
            point: Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: Reuse::Always,
            trim: TrimDecl::default(),
        }
    }

    /// [D] The runner reads and mounts a pooled output's folder from the lease, never from the attempt's own folder
    /// or the slot: the mount's host is the leased path, and an output the pool did not lend keeps the attempt's.
    #[test]
    fn the_results_path_is_read_from_the_lease() {
        let job = CacheJob {
            root: Path::new("/r"),
            project: "p",
            trust: forseti::JobTrust::Private,
            role: Role::Gate,
            id: "j.1",
            outputs_dir: Path::new("/r/jobs/j.1/outputs"),
        };
        let outs = [decl("target"), decl("deps")];
        let mounts = cache::mounts_for(&job, &outs, &[]);
        let pooled = [crate::sync::outputs::Pooled {
            name: "target".to_string(),
            path: PathBuf::from("/r/pool/p/o1/data"),
            layer: None,
        }];
        let got = output_mounts(&mounts, &outs, &pooled);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].host, Path::new("/r/pool/p/o1/data"));
        assert_eq!(got[0].inside, "/outputs/target");
        assert_eq!(got[1].host, Path::new("/r/jobs/j.1/outputs/deps"));
    }

    /// [D] (step 9: cmake's test stage needs the build stage's `build/`, written by `-B build` in the tree) a stage with
    /// its own layer mounts each pooled output at its path under the stage's folder, where the tool writes it; an
    /// artifact build's folder stays where it is
    #[test]
    fn a_layered_stage_mounts_its_outputs_where_the_tool_writes_them() {
        let outs = [decl("target"), decl("deps")];
        let mounts = vec![
            OutputMount {
                layer: None,
                host: "/r/pool/p/o1/data".into(),
                inside: "/outputs/target".into(),
            },
            OutputMount {
                layer: None,
                host: "/r/jobs/j.1/outputs/deps".into(),
                inside: "/outputs/deps".into(),
            },
            OutputMount {
                layer: None,
                host: "/r/jobs/j.1/build".into(),
                inside: BUILD_INSIDE.into(),
            },
        ];
        let got = in_layer(mounts, &outs, Path::new("c"));
        let inside: Vec<&str> = got.iter().map(|m| m.inside.as_str()).collect();
        assert_eq!(inside, ["/work/c/target", "/work/c/deps", BUILD_INSIDE]);
        assert_eq!(got[0].host, Path::new("/r/pool/p/o1/data"));
    }

    /// [D] (Task 32, `host` stages) A host stage's command is expanded with the host's own paths (the source, its
    /// output folders), runs in the source folder with no container, and refuses an artifact or a key.
    #[test]
    fn a_host_stage_expands_with_host_paths_and_takes_no_artifact() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, dir) = (d.path().join("r"), d.path().join("r/jobs/j.1"));
            let mut spec = crate::serve::tests_spec();
            spec.derived.host = true;
            spec.derived.expand = true;
            spec.derived.outputs = vec![decl("target")];
            spec.command = vec!["bench".into(), "{src}/x".into(), "{out:target}".into()];
            spec.derived.env = vec![("OUT".into(), "{out:target}".into())];
            let at = Attempt {
                id: "j.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let src = d.path().join("src");
            let Plan::Host { argv, env, cwd } =
                host_stage(b, &root, &dir, &src, &spec, &at, &[]).unwrap()
            else {
                panic!("not a host plan");
            };
            let out = dir.join("outputs/target").display().to_string();
            assert_eq!(
                argv,
                [
                    "bench".to_string(),
                    format!("{}/x", src.display()),
                    out.clone()
                ]
            );
            assert_eq!(env, [("OUT".to_string(), out)]);
            assert_eq!(cwd, Some(src.clone()));
            spec.keys = vec!["K".into()];
            assert!(host_stage(b, &root, &dir, &src, &spec, &at, &[]).is_err());
        })
        .unwrap();
    }

    /// [D] tmpfs root. A job on the machine's island gets the island's CPUs where its pack writes `{island}`, in a container
    /// and on the host; a host stage also gets the runner's variable (a container's is the container command's). A job
    /// that has no island is refused with the placeholder's name.
    #[test]
    fn a_job_on_the_island_gets_its_cpus_by_the_placeholder() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, dir) = (d.path().join("r"), d.path().join("r/jobs/j.1"));
            let src = d.path().join("src");
            let mut spec = crate::serve::tests_spec();
            spec.derived.expand = true;
            spec.command = vec!["measure".into(), "{island}".into()];
            let at = Attempt {
                id: "j.1",
                pooled: &[],
                jobs: 1,
                layers: true,
            };
            let on = RunnerArgs {
                own: vec![OwnVar::Island("0-5".into())],
                ..RunnerArgs::local("0000aaaa")
            };
            let plan = |spec: &JobSpec, ra: &RunnerArgs| {
                prepare(b, &root, &dir, &src, spec, &at, ra).map_err(|e| e.to_string())
            };
            for host in [false, true] {
                spec.derived.host = host;
                let (argv, env) = match plan(&spec, &on) {
                    Ok(Plan::Run(r)) => (r.argv.clone(), r.env.clone()),
                    Ok(Plan::Host { argv, env, .. }) => (argv, env),
                    Err(e) => panic!("host {host}: {e}"),
                };
                assert_eq!(argv.last().map(String::as_str), Some("0-5"), "host {host}");
                let named = env.contains(&("DRGNX_PERF_ISLAND".into(), "0-5".into()));
                assert_eq!(named, host, "{env:?}");
                let e = plan(&spec, &RunnerArgs::local("0000aaaa")).err();
                assert!(e.is_some_and(|e| e.contains("{island}")), "host {host}");
            }
        })
        .unwrap();
    }

    /// [D] (the install proof ipf10) A stage in the machine's jobserver runs its command without the `-j {jobs}` the pack
    /// names (cargo would make its own jobserver and ignore the machine's); a stage outside it gets the grant's number.
    #[test]
    fn a_jobserver_stage_runs_without_its_jobs_flag() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, dir) = (d.path().join("r"), d.path().join("r/jobs/j.1"));
            let src = d.path().join("src");
            let at = Attempt {
                id: "j.1",
                pooled: &[],
                jobs: 3,
                layers: true,
            };
            let mut spec = crate::serve::tests_spec();
            spec.derived.host = true;
            spec.derived.expand = true;
            spec.command = ["cargo", "build", "-j", "{jobs}"]
                .map(String::from)
                .to_vec();
            let argv =
                |spec: &forseti::JobSpec| match host_stage(b, &root, &dir, &src, spec, &at, &[])
                    .unwrap()
                {
                    Plan::Host { argv, .. } => argv,
                    _ => panic!("not a host plan"),
                };
            assert_eq!(argv(&spec), ["cargo", "build", "-j", "3"]);
            spec.derived.jobserver = true;
            assert_eq!(argv(&spec), ["cargo", "build"]);
        })
        .unwrap();
    }

    /// [D] (the install-bundle runs p34-ib1 and p34-ib2, 2026-12-19: the pooled `target` folder stayed empty, every run
    /// compiled cold) a pooled output folder is always where the tool writes: a stage that writes its tree (it declares
    /// `outputs`) gets the folder at `/outputs/NAME`, so the tool must be told (the point's variable), as a stage in its
    /// own layer finds it at its path under `/work`.
    #[test]
    fn a_pooled_folder_of_a_tree_writing_stage_is_one_the_tool_writes_into() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (root, dir) = (d.path().join("r"), d.path().join("r/jobs/t.1"));
            let src = d.path().join("src");
            let folder = d.path().join("r/pool/p/o1/data");
            let pooled = [crate::sync::outputs::Pooled {
                name: "target".to_string(),
                path: folder.clone(),
                layer: None,
            }];
            let at = Attempt {
                id: "t.1",
                pooled: &pooled,
                jobs: 1,
                layers: true,
            };
            for writes_tree in [false, true] {
                let mut spec = crate::serve::tests_spec();
                spec.writes_tree = writes_tree;
                let mut target = decl("target");
                target.point = Point::Env("CARGO_TARGET_DIR".into());
                spec.derived.outputs = vec![target];
                let Plan::Run(r) = prepare(
                    b,
                    &root,
                    &dir,
                    &src,
                    &spec,
                    &at,
                    &RunnerArgs::local("0000aaaa"),
                )
                .unwrap() else {
                    panic!("a container job")
                };
                let m = r.outputs.iter().find(|o| o.host == folder).unwrap();
                let at_default = m.inside == "/work/target";
                let named = r
                    .env
                    .iter()
                    .any(|(k, v)| k == "CARGO_TARGET_DIR" && *v == m.inside);
                assert!(
                    at_default || named,
                    "writes_tree {writes_tree}: the folder is at {} and the tool is not told: {:?}",
                    m.inside,
                    r.env
                );
            }
        })
        .unwrap();
    }
}
