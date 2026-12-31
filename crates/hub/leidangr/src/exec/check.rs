//! `jobs/check` (docs/develop/hub.md, "Runners: checks"): the worktree frozen once, the project file read from the
//! frozen tree, the graph of the stages asked for, and each stage a job of the queue, joined to one in flight or answered
//! by the author's pass of the last day when its identity says so.

use super::*;
use crate::host::{HandlerSetting, Host, unanswered};
use crate::runners::check::{self as graph, TreeFacts, Word};
use crate::runners::check_priority;
use crate::runners::checks::{CheckRec, JobEnd, StageRec};
use crate::runners::frozen::{BaseFiles, FrozenFiles};
use crate::runners::images::{Registry, TagDigests};
use crate::runners::job::Reused;
use crate::runners::jobpack::{self, Source};
use crate::runners::netid::Files;
use crate::runners::sync;
use runstav::methods::exec::ExecKind;
use runstav::methods::runners::{
    CheckParams, CheckPriority, CheckRefusedData, CheckRole, CheckStarted, StageStarted,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use stofn::caller::Caller;

/// The registry route of an `image` artifact is not built: a tag is never found there.
struct NoRegistry;

impl Registry for NoRegistry {
    fn digest(&self, _repo: &str, _tag: &str) -> Option<String> {
        None
    }
}

/// The three texts a pack is read from.
#[derive(Clone)]
struct Texts {
    tree: Option<String>,
    base: Option<String>,
    overlay: Option<String>,
    /// `(name, text)` of the tree's `.drgnx/presets/NAME.toml` and of the base's.
    presets_tree: Vec<(String, String)>,
    presets_base: Vec<(String, String)>,
    /// The files of the base commit.
    base_files: Arc<dyn Files + Send + Sync>,
}

impl Source for Texts {
    fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(self.tree.clone())
    }
    fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(self.base.clone())
    }
    fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
        Ok(self.overlay.clone())
    }
    fn presets(&self, role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
        Ok(match role {
            forseti::Role::Author => self.presets_tree.clone(),
            forseti::Role::Gate => self.presets_base.clone(),
        })
    }
    fn base_files(&self) -> &dyn Files {
        &*self.base_files
    }
}

/// The names of the project's own presets in LISTING: `NAME.toml` of [`vordr::jobs::PRESETS_DIR`], sorted.
fn preset_names(listing: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<String> = listing
        .iter()
        .filter_map(|(p, _)| {
            p.strip_prefix(vordr::jobs::PRESETS_DIR)
                .and_then(|r| r.strip_suffix(".toml"))
                .filter(|n| !n.is_empty() && !n.contains('/'))
                .map(String::from)
        })
        .collect();
    names.sort();
    names
}

fn invalid(message: impl ToString) -> Error {
    error(ErrorCode::InvalidParams, message)
}

fn villa_err(e: villa::Error) -> Error {
    invalid(e.message())
}

/// KEY of the project whose tree holds CWD, else the global one. A hub that cannot name the project refuses: the global
/// settings are never used in its project's place.
async fn setting<H: Host>(
    f: &H,
    cwd: &Path,
    key: HandlerSetting,
) -> Result<Option<serde_json::Value>, Error> {
    let projects = f.project_names(cwd).await.map_err(unanswered)?;
    f.setting(&projects, key).await.map_err(unanswered)
}

/// The runners' own image for the project of CWD (`runners.image`): a check, `jobs green` and the start key by the same.
/// What a check's Mac stages need of their machine, by the settings of CWD's project.
async fn mac_needs_at<H: Host>(f: &H, cwd: &Path) -> Result<Vec<String>, Error> {
    Ok(graph::mac_features(
        setting(f, cwd, HandlerSetting::MacTools).await?,
        setting(f, cwd, HandlerSetting::MacToolchains).await?,
    ))
}

/// Whether a check of NAMED stages (none: the gate's) reads a Mac stage. A pack that does not read says no: the plan
/// reads it again and says why.
async fn asks_mac(
    role: forseti::Role,
    texts: Texts,
    named: Option<Vec<Word>>,
) -> Result<bool, Error> {
    crate::clock::blocking(move |b| {
        let Ok(Some(found)) = jobpack::discover(b, role, &texts) else {
            return false;
        };
        let words = named.unwrap_or_else(|| {
            let gate = crate::runners::green::gate_stages(&found.pack).unwrap_or_default();
            gate.iter().map(|(s, _)| graph::parse_word(s)).collect()
        });
        graph::asks_mac(&found.pack, &words)
    })
    .await
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))
}

async fn runners_image<H: Host>(f: &H, cwd: &Path) -> Result<Option<String>, Error> {
    Ok(setting(f, cwd, HandlerSetting::Image)
        .await?
        .and_then(|v| v.as_str().map(String::from)))
}

/// The commit a gate's pack is read at: where the worktree's history meets the remote's default branch, else the
/// frozen commit itself.
fn base_commit(b: &saman::Blocking, top: &Path, commit: &str) -> String {
    let out = crate::proc::Command::new("git")
        .current_dir(top)
        .args(["merge-base", "HEAD", "origin/HEAD"])
        .output(b)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| s.len() >= 40);
    out.unwrap_or_else(|| commit.to_string())
}

/// What a check reads of its base commit: the commit's files, its project file and its presets of NAMES.
type OfBase = (Arc<BaseFiles>, Option<String>, Vec<(String, String)>);

/// The base commit of the worktree TOP, frozen at COMMIT ([`base_commit`]), and what a check reads of it.
fn read_base(
    b: &saman::Blocking,
    top: &Path,
    commit: &str,
    names: &[String],
) -> villa::Result<OfBase> {
    let at = base_commit(b, top, commit);
    let pack = sync::show_file(b, top, &at, vordr::jobs::FILE)?;
    let mut presets = Vec::new();
    for n in names {
        let path = format!("{}{n}.toml", vordr::jobs::PRESETS_DIR);
        if let Some(t) = sync::show_file(b, top, &at, &path)? {
            presets.push((n.clone(), t));
        }
    }
    Ok((Arc::new(BaseFiles::new(b, top, at)?), pack, presets))
}

/// What a fetch's `config` is matched on for a gate: the base's `(path, blob id)`. None for an author.
fn gate_listing(role: forseti::Role, base: &BaseFiles) -> Option<Vec<(String, String)>> {
    let rows = || {
        base.files()
            .iter()
            .map(|f| (f.path.clone(), f.blob.clone()))
    };
    (role == forseti::Role::Gate).then(|| rows().collect())
}

/// The texts a gate's pack is read from: the tree's project file, the base commit's, the user's overlay (the one a
/// check reads: green keys what the checks keyed), the base's presets and its files.
fn gate_texts(
    tree: Option<String>,
    base: Option<String>,
    overlay: Option<String>,
    presets_base: Vec<(String, String)>,
    base_files: Arc<dyn Files + Send + Sync>,
) -> Texts {
    Texts {
        tree,
        base,
        overlay,
        presets_tree: vec![],
        presets_base,
        base_files,
    }
}

/// A check that names no stage runs the project file's default pipeline; a file without one asks for a stage.
fn default_words(words: &mut Vec<Word>, default: Option<&str>) -> Result<(), &'static str> {
    if words.is_empty() {
        let Some(d) = default else {
            return Err(
                "stages: name a stage or a pipeline (the project file has no `default-pipeline`)",
            );
        };
        words.push(graph::parse_word(d));
    }
    Ok(())
}

/// `jobs/green`: the gate's stages of the worktree's tree, each with the keys of its units, against the pass records.
/// The gate is read from the base commit's project file. A unit-listing stage's units are the list its last run kept
/// at this very tree; with none the tree's keys cannot be built, and the answer is an error (exit 2), never green.
pub async fn green<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: runstav::methods::runners::GreenParams,
) -> Result<runstav::methods::runners::GreenAnswer, Error> {
    let no_answer = |why: String| error(ErrorCode::Internal, format!("no answer: {why}"));
    let Some(worktree) = p.worktree.clone() else {
        return Err(no_answer(
            "a commit is not frozen here: give the worktree".into(),
        ));
    };
    let Asked {
        q,
        files,
        now,
        gate,
        planned,
    } = ask_tree(f, worktree.as_str(), p.role, None).await?;
    let mut answers = vec![];
    let mut no_facts = vec![];
    let mut by_tree_units: Vec<(String, String)> = vec![];
    for (stage, max_age) in &gate {
        let pl = planned
            .iter()
            .find(|pl| &pl.stage == stage)
            .ok_or_else(|| no_answer(format!("the stage `{stage}` is not planned")))?;
        // the job store's passes, by the stage's one identity: no unit list kept at this tree (no gate run listed it)
        // is the stage missing whole, so `--run` submits it
        let missing = q
            .green_missing(
                &pl.job.stage_id,
                &pl.job.tree_key,
                files.files(),
                now,
                *max_age,
            )
            .await
            .map_err(villa_err)?;
        answers.push((stage.clone(), missing));
        // the units that are green by the whole-tree pass, not by a manifest: the answer names that rule for them
        if pl.job.stage_id.recorded.is_some() {
            let by_tree = q
                .green_by_tree(&pl.job.stage_id, &pl.job.tree_key, files.files())
                .await
                .map_err(villa_err)?;
            by_tree_units.extend(by_tree.into_iter().map(|u| (stage.clone(), u)));
        }
        // a traced and an output-keyed stage are judged under the key facts of the user's runners: with none known (no
        // runner is connected), say so
        if (pl.job.stage_id.recorded.is_some() || pl.job.stage_id.output.is_some())
            && q.key_facts(&pl.job.stage_id.arch)
                .await
                .map_err(villa_err)?
                .is_empty()
        {
            no_facts.push(stage.clone());
        }
    }
    let mut g = crate::runners::green::missing_of(answers);
    g.no_facts = no_facts;
    g.by_tree = by_tree_units;
    let mut ran = vec![];
    if p.run && !g.missing.is_empty() {
        let names = crate::runners::green::run_stages(&g);
        // on the heap: `start`'s future (48 KB) inline would more than double green's (stofn::arm::ARM_MAX)
        let started = Box::pin(start(
            f,
            call,
            c,
            CheckParams {
                worktree,
                stages: names
                    .iter()
                    .filter_map(|s| serde_json::from_value(json!(s)).ok())
                    .collect(),
                tag: p.tag.clone(),
                fresh: false,
                image: None,
                role: p.role.or(Some(CheckRole::Gate)),
                priority: None,
            },
        ))
        .await?;
        ran = started.stages.iter().map(|s| s.stage.clone()).collect();
    }
    Ok(green_answer(g, ran))
}

/// The answer of `jobs/green` from what the tree lacks (G) and the stages that `run` submitted (RAN).
fn green_answer(
    g: crate::runners::green::Green,
    ran: Vec<String>,
) -> runstav::methods::runners::GreenAnswer {
    use runstav::methods::runners::{GreenAnswer, GreenMissing};
    let named = |v: Vec<(String, String)>| -> Vec<GreenMissing> {
        v.into_iter()
            .map(|(stage, unit)| GreenMissing { stage, unit })
            .collect()
    };
    GreenAnswer {
        missing: named(g.missing),
        ran,
        no_facts: g.no_facts,
        by_tree: named(g.by_tree),
    }
}

/// A tree frozen and its stages planned, as `jobs/green` and `jobs/output` ask the pass index about them.
struct Asked {
    q: std::sync::Arc<crate::runners::queue::Queue>,
    files: std::sync::Arc<FrozenFiles>,
    now: u64,
    /// The stages asked, each with its `max-age`: the project file's gate, or the one stage named.
    gate: Vec<(String, Option<u64>)>,
    planned: Vec<graph::Planned>,
}

/// The tree of WORKTREE frozen and planned for the gate's stages, or for the one stage ONLY names (`jobs/output`).
async fn ask_tree<H: Host>(
    f: &H,
    worktree: &str,
    role: Option<CheckRole>,
    only: Option<&str>,
) -> Result<Asked, Error> {
    let no_answer = |why: String| error(ErrorCode::Internal, format!("no answer: {why}"));
    let r = runner(f)?;
    let inner = r
        .inner()
        .map_err(|e| error(ErrorCode::Internal, e.message))?
        .clone();
    let q = inner.queue.clone();
    let cwd = PathBuf::from(worktree);
    let at = cwd.clone();
    let top = saman::blocking::FS
        .run("exec-git-top", move |b| {
            at.ancestors()
                .find(|d| eitri::fs::present(b, d.join(".git")))
                .map(Path::to_path_buf)
        })
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
        .ok_or_else(|| {
            invalid(format!(
                "worktree: {} is not in a git worktree",
                cwd.display()
            ))
        })?;
    let probe = ExecSpec {
        starter: Starter::User,
        cwd: cwd.clone(),
        worktree: Some(top.clone()),
        argv: vec!["true".into()],
        timebox: Duration::from_secs(3600),
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        place: Placement::default(),
    };
    let who = inner.who(&probe).await;
    let project = who.0.0.clone();
    let store = inner.root.with_file_name("runner-store");
    let own_image = runners_image(f, &cwd).await?;
    // the same overlay a check reads (`runners.jobs-overlay`): green keys what the checks keyed
    let overlay_dir = setting(f, &cwd, HandlerSetting::JobsOverlay)
        .await?
        .and_then(|v| v.as_str().map(PathBuf::from))
        .filter(|d| !d.as_os_str().is_empty());
    let (frozen, overlay_text) = {
        let (top, store) = (top.clone(), store);
        crate::clock::blocking(move |b| -> villa::Result<(sync::Frozen, Option<String>)> {
            let mut fz = sync::freeze(b, &top, &[], Default::default(), false, &store)?;
            let mut overlay_text = None;
            if let Some(dir) = overlay_dir {
                fz.pack_overlay = sync::freeze_pack_overlay(b, &dir, &store)?;
                overlay_text = eitri::fs::read_to_string(b, dir.join("jobs.toml")).ok();
            }
            Ok((fz, overlay_text))
        })
        .await
    }
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
    .map_err(villa_err)?;
    let files = FrozenFiles::open(&frozen).await.map_err(villa_err)?;
    let project_file = files
        .texts(vec![vordr::jobs::FILE.to_string()])
        .await
        .map_err(villa_err)?
        .into_iter()
        .next()
        .flatten();
    // every read of the base commit is git: blocking work, on a blocking thread
    let role = match role {
        Some(CheckRole::Author) => forseti::Role::Author,
        _ => forseti::Role::Gate,
    };
    let (base_files, base, presets_base) = {
        let (top, commit, names) = (
            top.clone(),
            frozen.commit.clone(),
            preset_names(files.listing()),
        );
        crate::clock::blocking(move |b| read_base(b, &top, &commit, &names)).await
    }
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
    .map_err(villa_err)?;
    let base_listing = gate_listing(role, &base_files);
    let texts = gate_texts(project_file, base, overlay_text, presets_base, base_files);
    let env = format!(
        "{}\n{}",
        crate::exec::env_stamp_ready().await,
        local_platform()
    );
    let tree_key = format!("{}:{}", frozen.tree, frozen.input_key);
    let now = crate::clock::wall_secs() as u64;
    let fleet = q.fleet_arch().await.map_err(villa_err)?;
    // only a check with a Mac stage waits for the Macs' first answers
    let gate_words = only.map(|s| vec![graph::parse_word(s)]);
    if asks_mac(role, texts.clone(), gate_words).await? {
        q.macs_answered(crate::runners::queue::HELLO_SETTLE).await;
    }
    let mac = q.mac_id().await.map_err(villa_err)?;
    let mac_needs = mac_needs_at(f, &cwd).await?;
    let image_allow = q.allow_list(&who.0, "image").await.map_err(villa_err)?;
    // the pack and the graph read the frozen tree (git): one blocking hop, no await while they do
    let (gate, planned) = {
        let (files, frozen, project) = (files.clone(), frozen.clone(), project.clone());
        let only = only.map(str::to_string);
        crate::clock::blocking(move |b| -> Result<_, Error> {
            let found = jobpack::discover(b, role, &texts)
                .map_err(villa_err)?
                .ok_or_else(|| no_answer("no project file at the base: there is no gate".into()))?;
            let gate = match &only {
                Some(stage) => vec![(stage.clone(), None)],
                None => crate::runners::green::gate_stages(&found.pack)
                    .map_err(|e| no_answer(e.to_string()))?,
            };
            let words: Vec<Word> = gate
                .iter()
                .map(|(s, _)| graph::parse_word(s.as_str()))
                .collect();
            let check = "green".to_string();
            let req = graph::Request {
                check: &check,
                role,
                fresh: false,
                words: &words,
                image: None,
            };
            let planned = graph::graph(
                b,
                &found,
                &req,
                &TreeFacts {
                    tree_key: &tree_key,
                    listing: files.listing(),
                    files: files.files(),
                    base_listing: base_listing.as_deref(),
                    base_files: texts.base_files(),
                    now,
                    overlay: &frozen.pack_overlay,
                    env_stamp: &env,
                    mac: mac.as_deref(),
                    mac_needs: &mac_needs,
                    image: own_image.as_deref(),
                    project: project.as_str(),
                    arch: &|declared, host| {
                        crate::runners::queue::Queue::target_arch_with(declared, host, &fleet)
                    },
                    tree: &*files,
                },
                &NoRegistry,
                &mut TagDigests::default(),
                image_allow,
            )
            .map_err(villa_err)?;
            Ok((gate, planned))
        })
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))??
    };
    Ok(Asked {
        q,
        files,
        now,
        gate,
        planned,
    })
}

/// `jobs/output`: the folder of the files STAGE returned in the job whose pass answers it at the worktree's tree key (the
/// author's own pass unless the role says gate). The pass index decides ([`crate::runners::queue::Queue::reusable`]:
/// the same answer a check reuses); a tree with no pass, or a pass whose job folder is gone, answers with the command that
/// makes one.
pub async fn output<H: Host>(
    f: &H,
    p: runstav::methods::runners::OutputParams,
) -> Result<runstav::methods::runners::OutputAnswer, Error> {
    use runstav::methods::runners::OutputAnswer;
    let stage = p.stage.as_str();
    let wt = p.worktree.as_str();
    let none = |e: villa::Error| error(ErrorCode::Internal, e.message());
    let asked = ask_tree(f, wt, p.role.or(Some(CheckRole::Author)), Some(stage)).await?;
    let pl = asked
        .planned
        .iter()
        .find(|pl| pl.stage == stage)
        .ok_or_else(|| invalid(format!("the stage `{stage}` is not in the project file")))?;
    let Some(Reused { job, .. }) = asked
        .q
        .reusable(
            &pl.job.stage_id,
            &pl.job.tree_key,
            asked.files.files(),
            false,
            false,
        )
        .await
        .map_err(villa_err)?
    else {
        return Err(none(villa::Error::not_found(
            crate::runners::green::no_pass_text(stage, wt),
        )));
    };
    let inner = runner(f)?
        .inner()
        .map_err(|e| error(ErrorCode::Internal, e.message))?
        .clone();
    let dir = inner.root.join(&job);
    let (stage_s, wt_s) = (stage.to_string(), wt.to_string());
    let path = crate::clock::blocking(move |b| {
        crate::runners::green::output_dir(b, &dir, &stage_s, &wt_s)
    })
    .await
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
    .map_err(none)?;
    Ok(OutputAnswer {
        job,
        path: path.display().to_string(),
    })
}

/// What every stage of a check is submitted with.
struct Submits<'a, H: Host> {
    f: &'a H,
    call: &'a H::Call,
    c: &'a Caller,
    check: &'a str,
    found: &'a jobpack::Found,
    top: &'a Path,
    tag: Option<&'a str>,
    /// Whether the queue has a runner.
    runners: bool,
}

impl<H: Host> Submits<'_, H> {
    /// The job of stage PL at PRIORITY, after the jobs NEEDS, as it is submitted. START: the build whose result it starts
    /// from, and where that is.
    async fn spec(
        &self,
        pl: &graph::Planned,
        priority: CheckPriority,
        needs: Vec<String>,
        start: Option<(forseti::StartFrom, StartOn)>,
    ) -> Result<ExecSpec, Error> {
        let mut job = pl.job.clone();
        job.check = self.check.to_string();
        let start_on = start.map(|(from, on)| {
            job.derived.start_from = Some(from);
            on
        });
        let dir = job
            .dir
            .as_deref()
            .map_or_else(|| self.top.to_path_buf(), |d| self.top.join(d));
        let ask = Ask {
            question: super::ask::question_of(&(&dir, &pl.stage, &pl.argv, &pl.image, job.timing)),
            start: super::ask::new_start(),
            argv: pl.argv.clone(),
            cwd: Some(dir.clone()),
            heavy: job.heavy,
            name: Some(pl.stage.clone()),
            timebox_s: job.timeout_s.filter(|t| (1..=86400).contains(t)),
            kind: pl.image.is_some().then_some(ExecKind::Container),
            image: pl.image.clone(),
            lane: job
                .timing
                .then_some(runstav::methods::exec::JobLane::Timing),
            needs: needs.clone(),
            features: job.features.clone(),
            ..Ask::default()
        };
        // a stage whose toolchain (or image) is an image artifact runs in that image here too, never on the host
        let artifact = pl
            .image
            .is_none()
            .then(|| {
                let u = pl.job.artifacts.iter().find(|a| {
                    a.kind == "image" && matches!(a.use_.as_str(), "image" | "toolchain")
                })?;
                Some(
                    u.build
                        .as_ref()
                        .and_then(|b| b.derived.build.clone())
                        .unwrap_or_else(|| forseti::ArtifactBuild {
                            kind: "image".into(),
                            key: u.key.clone(),
                            name: u.name.clone(),
                            steps: vec![],
                            keep: None,
                            image: None,
                        }),
                )
            })
            .flatten();
        let kind = if pl.image.is_some() || artifact.is_some() {
            CheckKind::Container
        } else {
            CheckKind::Other
        };
        let user = user_job(&self.c.sid, kind, &ask)?;
        if self.c.sid.is_some() {
            let action = if kind == CheckKind::Container {
                norn::matrix::Action::JobContainer
            } else {
                norn::matrix::Action::CodeEdit
            };
            gate_session_job(self.f, self.call, &dir, action, &ask).await?;
        }
        job_keys(self.f, self.call, self.c, &ask, &dir).await?;
        // the stage's `machine` pins it; the project file named it, not the user
        let mut place =
            placement(self.f, self.call, self.c, &ask, job.pinned(), self.runners).await?;
        place.by_user = false;
        // the stage's priority (a check's job takes it, from whoever started it: the request was authorized), and the
        // worktree and the tag that `jobs --once` shows with it
        check_priority::stamp(&mut place, priority, self.top, self.tag);
        place.suite = job.suite.clone();
        place.pack_overlay = jobpack::overlay_entry(self.found, &pl.stage);
        place.needs = needs;
        place.start_on = start_on;
        place.pack = Some(job.clone());
        place.images = pl.images.clone();
        place.writes.extend(job.writes.iter().cloned());
        // the plan's architecture is a constraint: placement takes a machine of it and no other
        place.arch = Some(job.stage_id.arch.clone()).filter(|a| !a.is_empty());
        let caps = self.f.container_caps().await.map_err(unanswered)?;
        let container = match (&pl.image, artifact) {
            (Some(image), _) => Some(ContainerJob {
                image: image.clone(),
                caps: caps.clone(),
                net: None,
            }),
            (None, Some(b)) => Some(ContainerJob {
                image: b.name.clone(),
                caps: caps.clone(),
                net: None,
            }),
            (None, None) => None,
        };
        Ok(ExecSpec {
            starter: self.c.sid.clone().map_or(Starter::User, Starter::Session),
            cwd: dir,
            worktree: Some(self.top.to_path_buf()),
            argv: pl.argv.clone(),
            timebox: requested_timebox(&ask),
            kind,
            container,
            user,
            place,
        })
    }
}

pub async fn start<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: CheckParams,
) -> Result<CheckStarted, Error> {
    start_with(f, call, c, p, None).await
}

/// [`start`], and with DEBUG the check's one stage word is a debug job ([`super::debug`]): its job runs the debug adapter
/// after its command, joins and reuses nothing and records no pass.
pub(super) async fn start_with<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: CheckParams,
    debug: Option<forseti::DebugSpec>,
) -> Result<CheckStarted, Error> {
    let r = runner(f)?;
    let inner = r
        .inner()
        .map_err(|e| error(ErrorCode::Internal, e.message))?
        .clone();
    let q = inner.queue.clone();
    let role_wire = p.role.unwrap_or_default();
    let role = match role_wire {
        CheckRole::Author => forseti::Role::Author,
        CheckRole::Gate => forseti::Role::Gate,
    };
    // a session's check is in its own worktree
    let mut cwd = PathBuf::from(p.worktree.as_str());
    if let Some(sid) = &c.sid {
        let wt = f.worktree(call).await.map_err(unanswered)?.ok_or_else(|| {
            error(
                ErrorCode::NotAllowed,
                format!("session {sid} is not held by this hub"),
            )
        })?;
        let at = cwd.clone();
        cwd = saman::blocking::FS
            .run("exec-confined", move |b| confined(b, &at, &wt))
            .await
            .map_err(|e| error(ErrorCode::Internal, e.to_string()))??;
    }
    // a word may end in `@PRIORITY`: it is the stage's (or the pipeline's) own priority
    let split: Vec<(&str, Option<CheckPriority>)> = p
        .stages
        .iter()
        .map(|s| check_priority::split_word(s.as_str()))
        .collect();
    let mut words: Vec<Word> = split.iter().map(|(w, _)| graph::parse_word(w)).collect();
    let debugged = debug
        .is_some()
        .then(|| words.first().map(|w| w.stage.clone()))
        .flatten();
    let word_priorities: Vec<(String, CheckPriority)> = split
        .iter()
        .zip(&words)
        .filter_map(|((_, pr), w)| Some((w.stage.clone(), (*pr)?)))
        .collect();
    let at = cwd.clone();
    let top = saman::blocking::FS
        .run("exec-git-top", move |b| {
            at.ancestors()
                .find(|d| eitri::fs::present(b, d.join(".git")))
                .map(Path::to_path_buf)
        })
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
        .ok_or_else(|| {
            invalid(format!(
                "worktree: {} is not in a git worktree",
                cwd.display()
            ))
        })?;
    // the project (the registry's id for the tree) and what its settings say
    let probe = ExecSpec {
        starter: Starter::User,
        cwd: cwd.clone(),
        worktree: Some(top.clone()),
        argv: vec!["true".into()],
        timebox: Duration::from_secs(3600),
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        place: Placement::default(),
    };
    let who = inner.who(&probe).await;
    let project = who.0.0.clone();
    let own_image = runners_image(f, &cwd).await?;
    let visibility = setting(f, &cwd, HandlerSetting::ProjectVisibility)
        .await?
        .and_then(|v| v.as_str().map(crate::runners::sync::Visibility::parse))
        .unwrap_or_default();
    let shared_overlay = setting(f, &cwd, HandlerSetting::SharedOverlay)
        .await?
        .and_then(|v| v.as_bool())
        == Some(true);
    let overlay_dir = setting(f, &cwd, HandlerSetting::JobsOverlay)
        .await?
        .and_then(|v| v.as_str().map(PathBuf::from))
        .filter(|d| !d.as_os_str().is_empty());
    // one freeze of the tree for the whole check, and the pack overlay's files beside it
    let store = inner.root.with_file_name("runner-store");
    let freeze = {
        let (top, store) = (top.clone(), store.clone());
        crate::clock::blocking(move |b| -> villa::Result<(sync::Frozen, Option<String>)> {
            let mut fz = sync::freeze(b, &top, &[], visibility, shared_overlay, &store)?;
            let mut overlay_text = None;
            if let Some(dir) = overlay_dir {
                fz.pack_overlay = sync::freeze_pack_overlay(b, &dir, &store)?;
                overlay_text = eitri::fs::read_to_string(b, dir.join("jobs.toml")).ok();
            }
            Ok((fz, overlay_text))
        })
        .await
    };
    let (frozen, overlay_text) = freeze
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
        .map_err(villa_err)?;
    let files = FrozenFiles::open(&frozen).await.map_err(villa_err)?;
    // the base's pack is read for an author too: his networked entries are compared with the base's (`jobpack::discover`)
    // the project's own presets: an author's from the tree, a gate's from the base (a branch cannot loosen its gate
    // through a preset; a preset the base lacks is not read)
    let names = preset_names(files.listing());
    let project_file = files
        .texts(vec![vordr::jobs::FILE.to_string()])
        .await
        .map_err(villa_err)?
        .into_iter()
        .next()
        .flatten();
    let preset_files: Vec<String> = names
        .iter()
        .map(|n| format!("{}{n}.toml", vordr::jobs::PRESETS_DIR))
        .collect();
    let preset_texts = files.texts(preset_files).await.map_err(villa_err)?;
    let presets_tree: Vec<(String, String)> = names
        .iter()
        .zip(preset_texts)
        .filter_map(|(n, t)| t.map(|t| (n.clone(), t)))
        .collect();
    // every read of the base commit is git: blocking work, on a blocking thread
    let (base_files, base, presets_base) = {
        let (top, commit, names) = (top.clone(), frozen.commit.clone(), names);
        crate::clock::blocking(move |b| read_base(b, &top, &commit, &names)).await
    }
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
    .map_err(villa_err)?;
    let at = base_files.commit().to_string();
    let base_listing = gate_listing(role, &base_files);
    let texts = Texts {
        tree: project_file,
        base,
        overlay: overlay_text,
        presets_tree,
        presets_base,
        base_files,
    };
    let check = inner.new_id().replace('j', "c");
    let tree_key = frozen.input_key.clone();
    let env = format!(
        "{}\n{}",
        crate::exec::env_stamp_ready().await,
        local_platform()
    );
    let allow = q.allow_list(&who.0, "image").await.map_err(villa_err)?;
    let fleet = q.fleet_arch().await.map_err(villa_err)?;
    // only a check with a Mac stage waits for the Macs' first answers
    if asks_mac(role, texts.clone(), Some(words.clone())).await? {
        q.macs_answered(crate::runners::queue::HELLO_SETTLE).await;
    }
    let mac = q.mac_id().await.map_err(villa_err)?;
    let mac_needs = mac_needs_at(f, &cwd).await?;
    // the pack and the graph read the frozen tree (git) and nothing else: one blocking hop, no await while they do
    let planned = {
        let (files, frozen, project, top, base_listing, check) = (
            files.clone(),
            frozen.clone(),
            project.clone(),
            top.clone(),
            base_listing.clone(),
            check.clone(),
        );
        let (fresh, image) = (p.fresh, p.image.as_ref().map(|i| i.as_str().to_owned()));
        let tree_key = tree_key.clone();
        crate::clock::blocking(move |b| -> Result<_, Error> {
            let found = jobpack::discover(b, role, &texts)
                .map_err(villa_err)?
                .ok_or_else(|| {
                    invalid(format!(
                        "worktree: {} has no {} (`drgnx jobs pack show` reads it)",
                        top.display(),
                        vordr::jobs::FILE
                    ))
                })?;
            // no word: the project file's default pipeline (the old `drgnx-check.sh` with no stage ran its quick one)
            default_words(&mut words, found.pack.default_pipeline.as_deref()).map_err(invalid)?;
            let req = graph::Request {
                check: &check,
                role,
                fresh,
                words: &words,
                image: image.as_deref(),
            };
            let facts = TreeFacts {
                tree_key: &format!("{}:{}", frozen.tree, tree_key),
                listing: files.listing(),
                files: files.files(),
                base_listing: base_listing.as_deref(),
                base_files: texts.base_files(),
                now: crate::clock::wall_secs() as u64,
                overlay: &frozen.pack_overlay,
                env_stamp: &env,
                mac: mac.as_deref(),
                mac_needs: &mac_needs,
                image: own_image.as_deref(),
                project: project.as_str(),
                arch: &|declared, host| {
                    crate::runners::queue::Queue::target_arch_with(declared, host, &fleet)
                },
                tree: &*files,
            };
            let planned = graph::graph(
                b,
                &found,
                &req,
                &facts,
                &NoRegistry,
                &mut TagDigests::default(),
                allow,
            )
            .map_err(villa_err)?;
            Ok((found, planned))
        })
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))??
    };
    let (found, planned) = planned;
    let mut planned = planned;
    if let Some(d) = debug {
        let pl = planned
            .iter_mut()
            .find(|pl| Some(&pl.stage) == debugged.as_ref())
            .ok_or_else(|| invalid("debug runs one stage of the project file, not a pipeline"))?;
        // a debugger that needs `ptrace` is refused at once where the user has not turned it on: its job would only wait
        if pl.job.features.iter().any(|f| f == "ptrace")
            && !q
                .opted_in(
                    jord::linux::podman::Feature::Ptrace,
                    &forseti::ProjectId::from(project.as_str()),
                )
                .await
                .map_err(villa_err)?
        {
            return Err(invalid(format!(
                "the stage {} asks for `ptrace`, which is not turned on for this project on any runner. Turn it on: \
                 `drgnx runner feature RUNNER ptrace on --project {}`",
                pl.stage,
                project.as_str()
            )));
        }
        super::debug::make_debug(&mut pl.job, d);
    }
    // a stage that reads what another stage of this check writes would read the frozen, old file: the check is refused
    // before any job, its record ends with the typed reason, and the answer carries it
    if let Some(refused) = graph::conflicts(&planned, files.listing()) {
        q.open_check(
            CheckRec {
                check: check.clone(),
                project: project.clone(),
                tree: format!("{}:{}", frozen.tree, tree_key),
                commit: Some(frozen.commit.clone()),
                worktree: Some(top.display().to_string()),
                tag: p.tag.as_ref().map(|t| t.as_str().to_string()),
                role: role_wire,
                stages: vec![],
                artifacts: vec![],
                submitter: c.sid.clone().unwrap_or_else(|| "user".into()),
                pipeline: found.pack.stages.iter().map(|e| e.name.clone()).collect(),
                refused: Some(refused.clone()),
            },
            BTreeMap::new(),
        )
        .await
        .map_err(villa_err)?;
        let data = CheckRefusedData {
            check: check.clone(),
            refused: refused.clone(),
        };
        let data = serde_json::to_value(&data).map_err(|e| error(ErrorCode::Internal, e))?;
        return Err(invalid(refused).with_data(data));
    }
    // a fetch's build is given the files it names, never the whole tree (`Frozen::for_fetch`)
    // (it reads the base commit's `config` files from git: on a git thread)
    let frozen = keep_fetches_of(
        frozen,
        planned.iter().map(|pl| pl.job.artifacts.clone()).collect(),
        (top.clone(), at.clone()),
        files.listing().into(),
        base_listing.clone(),
    )
    .await
    .map_err(villa_err)?;
    saman::lock(&inner.frozen).insert(check.clone(), Arc::new(frozen.clone()));
    let mut jobs: BTreeMap<String, String> = BTreeMap::new();
    let mut stages = vec![];
    let mut ends: BTreeMap<String, JobEnd> = BTreeMap::new();
    let mut recs = vec![];
    let mut artifacts: Vec<String> = vec![];
    let runners = q.runners().await.map_err(villa_err)? > 0;
    // what each stage goes with: its own word or its pipeline's, else the request's, the pack's and the role's
    let named = check_priority::named_stages(
        &word_priorities,
        &found
            .pack
            .pipelines
            .iter()
            .map(|pi| (pi.name.clone(), pi.stages.clone()))
            .collect::<Vec<_>>(),
    );
    let submits = Submits {
        f,
        call,
        c,
        check: &check,
        found: &found,
        top: &top,
        tag: p.tag.as_ref().map(|t| t.as_str()),
        runners,
    };
    // the job store's passes answer a job (every unit of it passed at its key; the stage's identity holds the role, so a
    // gate's passes answer a gate's check only)
    let mut passes: BTreeMap<&str, Reused> = BTreeMap::new();
    for pl in &planned {
        // a debug job runs whatever its stage's passes say
        if pl.job.derived.debug.is_some() {
            continue;
        }
        let hit = q
            .reusable(
                &pl.job.stage_id,
                &pl.job.tree_key,
                files.files(),
                p.fresh,
                pl.job.timing,
            )
            .await
            .map_err(villa_err)?;
        if let Some(hit) = hit {
            passes.insert(&pl.stage, hit);
        }
    }
    // the stages whose result a stage that will run starts from: a pass of such a stage is no answer, since the stage after
    // it needs the files
    let named_builds: std::collections::BTreeSet<&str> = planned
        .iter()
        .filter(|pl| !passes.contains_key(pl.stage.as_str()))
        .filter_map(|pl| pl.job.outputs_from.as_deref())
        .collect();
    // the build of each of them: its job, the runner that has its result (none: it did not end) and how to run it again
    let mut builds: BTreeMap<&str, (String, Option<String>, Arc<BuildJob>)> = BTreeMap::new();
    for pl in &planned {
        let priority = check_priority::resolve(
            named.get(&pl.stage).copied(),
            p.priority,
            pl.job.priority.as_deref(),
            role,
        );
        artifacts.extend(pl.job.artifacts.iter().map(|a| a.key.0.clone()));
        let ident = &pl.job.identity;
        let named = named_builds.contains(pl.stage.as_str());
        let needs: Vec<String> = pl
            .needs
            .iter()
            .filter_map(|n| jobs.get(n).cloned())
            .collect();
        let build = match named {
            true => {
                let spec = submits.spec(pl, priority, needs.clone(), None).await?;
                let build = r.build_job(spec).await;
                Some(build.map_err(|e| invalid(format!("{}: {}", pl.stage, e.message)))?)
            }
            false => None,
        };
        // a build whose files are needed is answered by one of its whole tree only, which a runner says that it has. A
        // stage with no identity (a fresh one, a timing run) is answered by none
        let hit = match &build {
            Some(_) if ident.is_empty() => None,
            Some(b) => {
                let built = q.built(&pl.job.derived.result_key).await;
                built.map_err(villa_err)?.map(|had| {
                    let known = (had.job.clone(), Some(had.on), b.clone());
                    builds.insert(&pl.stage, known);
                    Reused {
                        job: had.job,
                        at: had.at,
                        others: 0,
                    }
                })
            }
            None => passes.get(pl.stage.as_str()).cloned(),
        };
        if let Some(hit) = hit {
            let (note, id, at) = (reused_note(&hit), hit.job, hit.at);
            ends.insert(
                id.clone(),
                JobEnd {
                    verdict: forseti::Verdict::Cached(forseti::JobId(id.clone())),
                    tests: None,
                    machine: String::new(),
                    started: at,
                    ended: at,
                    log: None,
                    rows: vec![],
                },
            );
            stages.push(StageStarted {
                stage: pl.stage.clone(),
                job: id.clone(),
                note: Some(note),
            });
            recs.push(StageRec {
                stage: pl.stage.clone(),
                job: id,
                command: Some(pl.argv.join(" ")),
                filter: pl.select.clone(),
                needs: pl.needs.clone(),
            });
            continue;
        }
        // a job in flight that this one joins goes with the higher of the two priorities (never lower)
        if let Some(live) = q
            .find_live(
                ident,
                role,
                forseti::Priority::from_number(priority.number()),
            )
            .await
            .map_err(villa_err)?
        {
            jobs.insert(pl.stage.clone(), live.id.clone());
            if let Some(b) = build {
                builds.insert(&pl.stage, (live.id.clone(), None, b));
            }
            stages.push(StageStarted {
                stage: pl.stage.clone(),
                job: live.id.clone(),
                note: Some(live.joined_line()),
            });
            recs.push(StageRec {
                stage: pl.stage.clone(),
                job: live.id,
                command: Some(pl.argv.join(" ")),
                filter: pl.select.clone(),
                needs: pl.needs.clone(),
            });
            continue;
        }
        let from = pl.job.outputs_from.as_deref();
        let start = from.and_then(|from| {
            let (job, on, build) = builds.get(from)?;
            let of = planned.iter().find(|x| x.stage == from)?;
            Some((
                forseti::StartFrom {
                    job: job.clone(),
                    key: of.job.derived.result_key.clone(),
                    may_build: pl.job.may_build,
                    fresh_only: pl.job.fresh_only.clone(),
                },
                StartOn {
                    on: on.clone(),
                    lost: vec![],
                    build: build.clone(),
                },
            ))
        });
        let spec = submits.spec(pl, priority, needs, start).await?;
        let id = r
            .submit_pack(spec)
            .await
            .map_err(|e| invalid(format!("{}: {}", pl.stage, e.message)))?;
        jobs.insert(pl.stage.clone(), id.clone());
        if let Some(b) = build {
            builds.insert(&pl.stage, (id.clone(), None, b));
        }
        stages.push(StageStarted {
            stage: pl.stage.clone(),
            job: id.clone(),
            note: pl.note.clone(),
        });
        recs.push(StageRec {
            stage: pl.stage.clone(),
            job: id,
            command: Some(pl.argv.join(" ")),
            filter: pl.select.clone(),
            needs: pl.needs.clone(),
        });
    }
    artifacts.sort();
    artifacts.dedup();
    q.open_check(
        CheckRec {
            check: check.clone(),
            project: project.clone(),
            tree: format!("{}:{}", frozen.tree, tree_key),
            commit: Some(frozen.commit.clone()),
            worktree: Some(top.display().to_string()),
            tag: p.tag.as_ref().map(|t| t.as_str().to_string()),
            role: role_wire,
            stages: recs,
            artifacts,
            submitter: c.sid.clone().unwrap_or_else(|| "user".into()),
            pipeline: found.pack.stages.iter().map(|e| e.name.clone()).collect(),
            refused: None,
        },
        ends,
    )
    .await
    .map_err(villa_err)?;
    Ok(CheckStarted {
        check,
        project,
        stages,
    })
}

/// FROZEN with the inputs of every fetch artifact among USES (one list per planned job) kept, so a fetch's build is given
/// the files it names, never the whole tree ([`sync::Frozen::for_fetch`]). WHERE is the worktree and the commit a gate's
/// `config` files are read at: that is git, so it runs on a git thread. LISTING is the tree's files; BASE_LISTING the
/// base commit's (a gate).
async fn keep_fetches_of(
    frozen: sync::Frozen,
    uses: Vec<std::sync::Arc<Vec<forseti::ArtifactUse>>>,
    (top, at): (std::path::PathBuf, String),
    listing: std::sync::Arc<[(String, String)]>,
    base_listing: Option<Vec<(String, String)>>,
) -> villa::Result<sync::Frozen> {
    let blobs = frozen.blobs.clone();
    let mut kept = frozen;
    saman::blocking::GIT
        .run(
            "check-keep-fetches",
            move |b| -> villa::Result<sync::Frozen> {
                let config = |p: &str| sync::base_file_entry(b, &top, &at, &blobs, p);
                let base = base_listing.as_deref().map(|listing| sync::Base {
                    listing,
                    config: &config,
                });
                for artifacts in &uses {
                    kept.keep_fetches(b, artifacts, &listing, base)?;
                }
                Ok(kept)
            },
        )
        .await
        .and_then(|kept| kept)
}

/// What a check says of a stage that the passes of HIT answer: the job of the newest pass, and how many other jobs the
/// passes of the stage's other units are of.
fn reused_note(hit: &Reused) -> String {
    let newest = format!("reused pass from job {} at {}", hit.job, utc(hit.at));
    match hit.others {
        0 => newest,
        1 => format!("{newest}, and from 1 other job (each unit has its own pass)"),
        n => format!("{newest}, and from {n} other jobs (each unit has its own pass)"),
    }
}

/// `HH:MM UTC` of T seconds since the epoch.
fn utc(t: u64) -> String {
    let day = t % 86400;
    format!("{:02}:{:02} UTC", day / 3600, day % 3600 / 60)
}

#[cfg(test)]
mod keep_tests {
    use super::*;

    // [D] pure: the note names the newest job, and says when other jobs' passes are part of the answer
    #[test]
    fn the_note_of_a_reuse_counts_the_other_jobs() {
        let note = |others| {
            reused_note(&Reused {
                job: "j1".into(),
                at: 3_660,
                others,
            })
        };
        assert_eq!(note(0), "reused pass from job j1 at 01:01 UTC");
        let more = "reused pass from job j1 at 01:01 UTC, and from 2 other jobs";
        assert!(note(2).starts_with(more), "{}", note(2));
    }

    /// A use of the artifact built by a job that keeps KEEP.
    fn fetch_use(key: &str, keep: forseti::FetchKeep) -> forseti::ArtifactUse {
        let mut spec = crate::runners::queue::blank_spec("deps");
        spec.derived.fetch = Some(keep);
        forseti::ArtifactUse {
            name: "deps".into(),
            kind: "command".into(),
            use_: "ro".into(),
            at: None,
            key: forseti::ArtifactKey(key.into()),
            route: None,
            build: Some(Box::new(spec)),
        }
    }

    /// [D] pure (a temp blob store): the check path keeps the inputs of a fetch artifact among a planned job's uses
    /// (`check.rs::start` calls [`keep_fetches_of`]): the fetch's build is then given the files it names, never the whole
    /// tree. Without the `keep_fetches` call, `fetched` stays empty.
    #[test]
    fn the_check_path_keeps_the_inputs_of_a_fetch_artifact() {
        saman::block_on_current(async move {
            let t = tempfile::tempdir().unwrap();
            let l = |p: &str, b: &str| (p.to_string(), b.to_string());
            let listing: Vec<(String, String)> = vec![
                l("Cargo.lock", "lock"),
                l("Cargo.toml", "toml"),
                l("scripts/x.sh", "x"),
                l("src/lib.rs", "lib"),
            ];
            let frozen = sync::Frozen {
                worktree: "/w".into(),
                repo: "p".into(),
                commit: "a".repeat(40),
                tree: "b".repeat(40),
                manifest: vec![],
                extras: vec![],
                input_key: "k".into(),
                blobs: t.path().join("blobs"),
                pack_overlay: vec![],
                origin_url: None,
                not_on_origin: 0,
                visibility: sync::Visibility::Private,
                shared_overlay: false,
                tree_bytes: 0,
                optimized: false,
                fetched: vec![],
            };
            let key = "b".repeat(64);
            let keep = forseti::FetchKeep {
                pins: vec!["Cargo.lock".into(), "Cargo.toml".into()],
                tree: vec!["src/lib.rs".into()],
                config: vec![],
                list: None,
            };
            let kept = keep_fetches_of(
                frozen,
                vec![vec![fetch_use(&key, keep)].into()],
                ("/w".into(), "a".repeat(40)),
                listing.into(),
                None,
            )
            .await
            .unwrap();
            let keys: Vec<&str> = kept.fetched.iter().map(|f| f.key.as_str()).collect();
            assert_eq!(keys, [key.as_str()], "the fetch's inputs are kept");
        })
    }
}

#[cfg(test)]
mod green_tests {
    use super::*;

    /// [D] (Review 22, should-fix 6) `jobs green` reads the user's overlay, the one a check reads
    #[test]
    fn green_reads_the_overlay_a_check_reads() {
        let t = gate_texts(
            Some("tree".into()),
            Some("base".into()),
            Some("overlay".into()),
            vec![],
            Arc::new(crate::runners::netid::NoFiles),
        );
        assert_eq!(t.overlay.as_deref(), Some("overlay"));
        assert_eq!(t.base.as_deref(), Some("base"));
        assert_eq!(t.tree.as_deref(), Some("tree"));
    }

    /// [D] pure: the answer of `jobs/green` carries the units that are green by the whole-tree pass beside the missing
    /// ones, and the stages `run` submitted. A real `jobs/green` needs a frozen git tree and a project file with a traced
    /// gate stage, which no conformance scenario can hold, so the answer's assembly is the part this test proves.
    #[test]
    fn the_green_answer_carries_the_units_green_by_the_tree_pass() {
        let g = crate::runners::green::Green {
            missing: vec![("nextest".into(), "a".into())],
            no_facts: vec!["deny".into()],
            by_tree: vec![("nextest".into(), "sandbox".into())],
        };
        let a = green_answer(g, vec!["nextest".into()]);
        assert_eq!(a.by_tree.len(), 1);
        assert_eq!(
            (a.by_tree[0].stage.as_str(), a.by_tree[0].unit.as_str()),
            ("nextest", "sandbox")
        );
        assert_eq!(a.missing.len(), 1);
        assert_eq!(a.ran, ["nextest"]);
        assert_eq!(a.no_facts, ["deny"]);
    }

    /// [D] (Task 31) a check with no stage word runs the default pipeline; a project file without one asks for a stage;
    /// named stages are never replaced
    #[test]
    fn a_check_with_no_word_runs_the_default_pipeline() {
        let mut none: Vec<Word> = vec![];
        default_words(&mut none, Some("quick")).unwrap();
        assert_eq!(none.len(), 1);
        let mut empty: Vec<Word> = vec![];
        let e = default_words(&mut empty, None).unwrap_err();
        assert!(e.contains("default-pipeline"), "{e}");
        let mut named = vec![graph::parse_word("build")];
        default_words(&mut named, Some("quick")).unwrap();
        assert_eq!(named.len(), 1);
    }
}
