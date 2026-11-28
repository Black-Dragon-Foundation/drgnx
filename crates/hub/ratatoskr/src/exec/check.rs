//! `jobs/check` (docs/develop/hub.md, "Runners: checks"): the worktree frozen once, the project file read from the
//! frozen tree, the graph of the stages asked for, and each stage a job of the queue, joined to one in flight or answered
//! by the author's pass of the last day when its identity says so.

use super::*;
use crate::runners::check::{self as graph, TreeFacts, Word};
use crate::runners::checks::{CheckRec, JobEnd, StageRec};
use crate::runners::frozen::FrozenFiles;
use crate::runners::images::{Registry, TagDigests};
use crate::runners::jobpack::{self, Source};
use crate::runners::sync;
use crate::runners::unitcache::UnitCache;
use forseti::passkey::UnitDef;
use runstav::methods::runners::{CheckParams, CheckRole, CheckStarted, StageStarted};
use serde_json::json;
use sleipnir::artifact::image::TreeFiles;
use std::collections::BTreeMap;

/// The registry route of an `image` artifact is not built: a tag is never found there.
struct NoRegistry;

impl Registry for NoRegistry {
    fn digest(&self, _repo: &str, _tag: &str) -> Option<String> {
        None
    }
}

/// The three texts a pack is read from.
struct Texts {
    tree: Option<String>,
    base: Option<String>,
    overlay: Option<String>,
    /// `(name, text)` of the tree's `.drgnx/presets/NAME.toml` and of the base's.
    presets_tree: Vec<(String, String)>,
    presets_base: Vec<(String, String)>,
}

impl Source for Texts {
    fn tree(&self) -> villa::Result<Option<String>> {
        Ok(self.tree.clone())
    }
    fn base(&self) -> villa::Result<Option<String>> {
        Ok(self.base.clone())
    }
    fn overlay(&self) -> villa::Result<Option<String>> {
        Ok(self.overlay.clone())
    }
    fn presets(&self, role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
        Ok(match role {
            forseti::Role::Author => self.presets_tree.clone(),
            forseti::Role::Gate => self.presets_base.clone(),
        })
    }
}

/// The names of the project's own presets in LISTING: `.drgnx/presets/NAME.toml`, sorted.
fn preset_names(listing: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<String> = listing
        .iter()
        .filter_map(|(p, _)| {
            p.strip_prefix(".drgnx/presets/")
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

/// SETTING of the project whose tree holds CWD, else the global one.
async fn setting(f: &Front, cwd: &Path, name: &str) -> Option<serde_json::Value> {
    let projects: Vec<String> = match eykt::project::project_of(cwd).await {
        Ok(Some(r)) => vec![r.id, r.slug],
        _ => vec![],
    };
    projects
        .iter()
        .find_map(|pr| {
            f.settings
                .effective(name, Some(pr))
                .filter(|(_, seen)| *seen)
        })
        .or_else(|| f.settings.effective(name, None))
        .map(|(v, _)| v)
}

/// The commit a gate's pack is read at: where the worktree's history meets the remote's default branch, else the
/// frozen commit itself.
fn base_commit(top: &Path, commit: &str) -> String {
    let out = crate::proc::Command::new("git")
        .current_dir(top)
        .args(["merge-base", "HEAD", "origin/HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| s.len() >= 40);
    out.unwrap_or_else(|| commit.to_string())
}

/// The texts a gate's pack is read from: the tree's project file, the base commit's, the user's overlay (the one a
/// check reads: green keys what the checks keyed) and the base's presets.
fn gate_texts(
    tree: Option<String>,
    base: Option<String>,
    overlay: Option<String>,
    presets_base: Vec<(String, String)>,
) -> Texts {
    Texts {
        tree,
        base,
        overlay,
        presets_tree: vec![],
        presets_base,
    }
}

/// The keys `jobs green` asks the records for, for stage STAGE of UC on a machine of architecture ARCH (a record is of
/// one architecture: green asks for this machine's). A stage with `key-paths` is asked for its whole-tree record, which
/// needs no unit list; another lists its units through LIST (the list its last run kept at this tree's key).
fn gate_unit_keys(
    uc: &UnitCache,
    stage: &str,
    arch: &str,
    list: impl FnOnce(&str) -> Option<Vec<UnitDef>>,
) -> Result<BTreeMap<String, String>, String> {
    let uc = uc.with_arch(arch);
    let units = if uc.list.is_empty() || uc.whole_key(stage).is_some() {
        vec![]
    } else {
        list(&uc.tree_key).ok_or_else(|| {
            format!("the units of `{stage}` at this tree are not known: run the check")
        })?
    };
    uc.gate_keys(stage, &units)
        .ok_or_else(|| format!("the keys of `{stage}` cannot be built"))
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
pub(crate) async fn green(
    f: &Front,
    c: &Caller,
    p: runstav::methods::runners::GreenParams,
) -> Result<runstav::methods::runners::GreenAnswer, Error> {
    use runstav::methods::runners::{GreenAnswer, GreenMissing};
    let no_answer = |why: String| error(ErrorCode::Internal, format!("no answer: {why}"));
    let Some(worktree) = p.worktree.clone() else {
        return Err(no_answer(
            "a commit is not frozen here: give the worktree".into(),
        ));
    };
    let r = runner(f)?;
    let inner = r
        .inner()
        .map_err(|e| error(ErrorCode::Internal, e.message))?
        .clone();
    let q = inner.queue.clone();
    let cwd = PathBuf::from(worktree.as_str());
    let top = cwd
        .ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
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
    // the same overlay a check reads (`runners.jobs-overlay`): green keys what the checks keyed
    let overlay_dir = setting(f, &cwd, "runners.jobs-overlay")
        .await
        .and_then(|v| v.as_str().map(PathBuf::from))
        .filter(|d| !d.as_os_str().is_empty());
    let (frozen, overlay_text) = {
        let (top, store) = (top.clone(), store);
        crate::clock::blocking(move || -> villa::Result<(sync::Frozen, Option<String>)> {
            let mut fz = sync::freeze(&top, &[], Default::default(), false, &store)?;
            let mut overlay_text = None;
            if let Some(dir) = overlay_dir {
                fz.pack_overlay = sync::freeze_pack_overlay(&dir, &store)?;
                overlay_text = crate::fsio::read_to_string(dir.join("jobs.toml")).ok();
            }
            Ok((fz, overlay_text))
        })
        .await
    }
    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
    .map_err(villa_err)?;
    let files = FrozenFiles::new(&frozen).map_err(villa_err)?;
    let at = base_commit(&top, &frozen.commit);
    let base = sync::show_file(&top, &at, vordr::jobs::FILE).map_err(villa_err)?;
    let mut presets_base = Vec::new();
    for n in preset_names(files.listing()) {
        if let Some(t) =
            sync::show_file(&top, &at, &format!(".drgnx/presets/{n}.toml")).map_err(villa_err)?
        {
            presets_base.push((n, t));
        }
    }
    let texts = gate_texts(
        files.text(vordr::jobs::FILE),
        base,
        overlay_text,
        presets_base,
    );
    let found = jobpack::discover(forseti::Role::Gate, &texts)
        .map_err(villa_err)?
        .ok_or_else(|| no_answer("no project file at the base: there is no gate".into()))?;
    let gate =
        crate::runners::green::gate_stages(&found.pack).map_err(|e| no_answer(e.to_string()))?;
    let words: Vec<Word> = gate
        .iter()
        .map(|(s, _)| graph::parse_word(s.as_str()))
        .collect();
    let env = format!("{}\n{}", env_stamp(), local_platform());
    let check = "green".to_string();
    let req = graph::Request {
        check: &check,
        role: forseti::Role::Gate,
        fresh: false,
        words: &words,
        image: None,
    };
    let planned = graph::graph(
        &found,
        &req,
        &TreeFacts {
            tree_key: &format!("{}:{}", frozen.tree, frozen.input_key),
            listing: files.listing(),
            overlay: &frozen.pack_overlay,
            env_stamp: &env,
            tree: &files,
        },
        &NoRegistry,
        &mut TagDigests::default(),
        q.allow_list(&who.0, "image"),
    )
    .map_err(villa_err)?;
    let mut stages = vec![];
    for (stage, max_age) in &gate {
        let uc = planned
            .iter()
            .find(|pl| &pl.stage == stage)
            .and_then(|pl| pl.job.units.as_ref())
            .ok_or_else(|| no_answer(format!("the stage `{stage}` keeps no pass records")))?;
        let units = gate_unit_keys(uc, stage, std::env::consts::ARCH, |tree_key| {
            q.unit_list(&project, forseti::Role::Gate, stage, tree_key)
        })
        .map_err(no_answer)?;
        stages.push(crate::runners::green::GateStage {
            stage: stage.clone(),
            max_age: *max_age,
            units,
        });
    }
    let now = crate::clock::wall_secs() as u64;
    let have = |stage: &str, unit: &str, key: &str| {
        q.pass_record(
            &crate::runners::records::Want {
                stage,
                key,
                unit,
                project: &project,
                role: forseti::Role::Gate,
            },
            now,
            true,
        )
    };
    let g = crate::runners::green::check(&stages, now, &have);
    let mut ran = vec![];
    if p.run && !g.missing.is_empty() {
        let names = crate::runners::green::run_stages(&g);
        let started = start(
            f,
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
                role: Some(CheckRole::Gate),
            },
        )
        .await?;
        ran = started.stages.iter().map(|s| s.stage.clone()).collect();
    }
    Ok(GreenAnswer {
        missing: g
            .missing
            .into_iter()
            .map(|(stage, unit)| GreenMissing { stage, unit })
            .collect(),
        ran,
    })
}

pub(crate) async fn start(f: &Front, c: &Caller, p: CheckParams) -> Result<CheckStarted, Error> {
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
        let wt = f.core.agents.worktree(sid).ok_or_else(|| {
            error(
                ErrorCode::NotAllowed,
                format!("session {sid} is not held by this hub"),
            )
        })?;
        cwd = confined(&cwd, &wt)?;
    }
    let mut words: Vec<Word> = p
        .stages
        .iter()
        .map(|s| graph::parse_word(s.as_str()))
        .collect();
    let top = cwd
        .ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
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
    let visibility = setting(f, &cwd, "runners.project-visibility")
        .await
        .and_then(|v| v.as_str().map(crate::runners::sync::Visibility::parse))
        .unwrap_or_default();
    let shared_overlay = setting(f, &cwd, "runners.shared-overlay")
        .await
        .and_then(|v| v.as_bool())
        == Some(true);
    let overlay_dir = setting(f, &cwd, "runners.jobs-overlay")
        .await
        .and_then(|v| v.as_str().map(PathBuf::from))
        .filter(|d| !d.as_os_str().is_empty());
    // one freeze of the tree for the whole check, and the pack overlay's files beside it
    let store = inner.root.with_file_name("runner-store");
    let freeze = {
        let (top, store) = (top.clone(), store.clone());
        crate::clock::blocking(move || -> villa::Result<(sync::Frozen, Option<String>)> {
            let mut fz = sync::freeze(&top, &[], visibility, shared_overlay, &store)?;
            let mut overlay_text = None;
            if let Some(dir) = overlay_dir {
                fz.pack_overlay = sync::freeze_pack_overlay(&dir, &store)?;
                overlay_text = crate::fsio::read_to_string(dir.join("jobs.toml")).ok();
            }
            Ok((fz, overlay_text))
        })
        .await
    };
    let (frozen, overlay_text) = freeze
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
        .map_err(villa_err)?;
    let files = FrozenFiles::new(&frozen).map_err(villa_err)?;
    let base = match role {
        forseti::Role::Author => None,
        forseti::Role::Gate => {
            let base = base_commit(&top, &frozen.commit);
            sync::show_file(&top, &base, vordr::jobs::FILE).map_err(villa_err)?
        }
    };
    // the project's own presets: an author's from the tree, a gate's from the base (a branch cannot loosen its gate
    // through a preset; a preset the base lacks is not read)
    let names = preset_names(files.listing());
    let presets_tree: Vec<(String, String)> = names
        .iter()
        .filter_map(|n| {
            files
                .text(&format!(".drgnx/presets/{n}.toml"))
                .map(|t| (n.clone(), t))
        })
        .collect();
    let mut presets_base = Vec::new();
    if role == forseti::Role::Gate {
        let at = base_commit(&top, &frozen.commit);
        for n in &names {
            if let Some(t) = sync::show_file(&top, &at, &format!(".drgnx/presets/{n}.toml"))
                .map_err(villa_err)?
            {
                presets_base.push((n.clone(), t));
            }
        }
    }
    let texts = Texts {
        tree: files.text(vordr::jobs::FILE),
        base,
        overlay: overlay_text,
        presets_tree,
        presets_base,
    };
    let found = jobpack::discover(role, &texts)
        .map_err(villa_err)?
        .ok_or_else(|| {
            invalid(format!(
                "worktree: {} has no {} (`ratatoskr jobs pack show` reads it)",
                top.display(),
                vordr::jobs::FILE
            ))
        })?;
    // no word: the project file's default pipeline (the old `drgnx-check.sh` with no stage ran its quick one)
    default_words(&mut words, found.pack.default_pipeline.as_deref()).map_err(invalid)?;
    let check = inner.new_id().replace('j', "c");
    let tree_key = frozen.input_key.clone();
    let env = format!("{}\n{}", env_stamp(), local_platform());
    let req = graph::Request {
        check: &check,
        role,
        fresh: p.fresh,
        words: &words,
        image: p.image.as_ref().map(|i| i.as_str()),
    };
    let allow = q.allow_list(&who.0, "image");
    // the graph reads the frozen tree and nothing else; no await while it does
    let planned = {
        let facts = TreeFacts {
            tree_key: &format!("{}:{}", frozen.tree, tree_key),
            listing: files.listing(),
            overlay: &frozen.pack_overlay,
            env_stamp: &env,
            tree: &files,
        };
        graph::graph(
            &found,
            &req,
            &facts,
            &NoRegistry,
            &mut TagDigests::default(),
            allow,
        )
        .map_err(villa_err)?
    };
    saman::lock(&inner.frozen).insert(check.clone(), Arc::new(frozen.clone()));
    let now_s = crate::clock::wall_secs() as u64;
    let mut jobs: BTreeMap<String, String> = BTreeMap::new();
    let mut stages = vec![];
    let mut ends: BTreeMap<String, JobEnd> = BTreeMap::new();
    let mut recs = vec![];
    let mut artifacts: Vec<String> = vec![];
    let runners = q.runners() > 0;
    for pl in &planned {
        artifacts.extend(pl.job.artifacts.iter().map(|a| a.key.0.clone()));
        let ident = &pl.job.identity;
        // a pass of the last day answers an author's job; a job in flight is joined
        let want = forseti::cachekey::Want {
            gate: role == forseti::Role::Gate,
            fresh: p.fresh,
            timing: pl.job.timing,
            expect: pl.job.expect,
        };
        if let Some(hit) = q.reusable(ident, &want, now_s) {
            let id = hit.job.0.clone();
            ends.insert(
                id.clone(),
                JobEnd {
                    verdict: forseti::Verdict::Cached(hit.job.clone()),
                    tests: None,
                    machine: String::new(),
                    started: hit.at,
                    ended: hit.at,
                    log: None,
                },
            );
            stages.push(StageStarted {
                stage: pl.stage.clone(),
                job: id.clone(),
                note: Some(format!("reused pass from job {id} at {}", utc(hit.at))),
            });
            recs.push(StageRec {
                stage: pl.stage.clone(),
                job: id,
            });
            continue;
        }
        if let Some(live) = q.find_live(ident, role) {
            jobs.insert(pl.stage.clone(), live.id.clone());
            stages.push(StageStarted {
                stage: pl.stage.clone(),
                job: live.id.clone(),
                note: Some(live.joined_line()),
            });
            recs.push(StageRec {
                stage: pl.stage.clone(),
                job: live.id,
            });
            continue;
        }
        let mut job = pl.job.clone();
        job.check.clone_from(&check);
        let dir = job
            .dir
            .as_deref()
            .map_or_else(|| top.clone(), |d| top.join(d));
        let needs: Vec<String> = pl
            .needs
            .iter()
            .filter_map(|n| jobs.get(n).cloned())
            .collect();
        let mut sp = json!({
            "argv": pl.argv,
            "cwd": dir.display().to_string(),
            "heavy": job.heavy,
            "name": pl.stage,
        });
        if let Some(t) = job.timeout_s.filter(|t| (1..=86400).contains(t)) {
            sp["timebox_s"] = json!(t);
        }
        if pl.image.is_some() {
            sp["kind"] = json!("container");
            sp["image"] = json!(pl.image);
        }
        if job.timing {
            sp["lane"] = json!("timing");
        }
        if !needs.is_empty() {
            sp["needs"] = json!(needs);
        }
        if !job.features.is_empty() {
            sp["features"] = json!(job.features);
        }
        let sp: runstav::methods::exec::StartParams =
            serde_json::from_value(sp).map_err(|e| invalid(e.to_string()))?;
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
        let user = user_job(&c.sid, kind, &sp)?;
        if let Some(sid) = &c.sid {
            let action = if kind == CheckKind::Container {
                norn::matrix::Action::JobContainer
            } else {
                norn::matrix::Action::CodeEdit
            };
            gate_session_job(f, sid, &dir, &pl.argv, action).await?;
        }
        job_keys(f, c, &sp, &dir).await?;
        if kind == CheckKind::Container
            && let Some(why) = sleipnir::linux::confined::refusal()
        {
            return Err(error(ErrorCode::NotAllowed, why));
        }
        // the stage's `machine` pins it; the project file named it, not the user
        let mut place = placement(f, c, &sp, job.pinned(), runners).await?;
        place.by_user = false;
        place.suite = job.suite.clone();
        place.pack_overlay = jobpack::overlay_entry(&found, &pl.stage);
        place.needs = needs;
        place.pack = Some(job.clone());
        let caps = || crate::settings::containers::caps(&f.settings.current().loaded.values);
        let container = match (&pl.image, artifact) {
            (Some(image), _) => Some(ContainerJob {
                image: image.clone(),
                caps: caps(),
                net: None,
                artifact: None,
            }),
            (None, Some(b)) => Some(ContainerJob {
                image: b.name.clone(),
                caps: caps(),
                net: None,
                artifact: Some(b),
            }),
            (None, None) => None,
        };
        let spec = ExecSpec {
            starter: c.sid.clone().map_or(Starter::User, Starter::Session),
            cwd: dir,
            worktree: Some(top.clone()),
            argv: pl.argv.clone(),
            timebox: requested_timebox(&sp),
            kind,
            container,
            user,
            place,
        };
        let id = r
            .start(spec)
            .await
            .map_err(|e| invalid(format!("{}: {}", pl.stage, e.message)))?;
        jobs.insert(pl.stage.clone(), id.clone());
        stages.push(StageStarted {
            stage: pl.stage.clone(),
            job: id.clone(),
            note: None,
        });
        recs.push(StageRec {
            stage: pl.stage.clone(),
            job: id,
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
        },
        ends,
    );
    Ok(CheckStarted {
        check,
        project,
        stages,
    })
}

/// `HH:MM UTC` of T seconds since the epoch.
fn utc(t: u64) -> String {
    let day = t % 86400;
    format!("{:02}:{:02} UTC", day / 3600, day % 3600 / 60)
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
        );
        assert_eq!(t.overlay.as_deref(), Some("overlay"));
        assert_eq!(t.base.as_deref(), Some("base"));
        assert_eq!(t.tree.as_deref(), Some("tree"));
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

    /// A stage with `key-paths` over two groups.
    fn grouped() -> UnitCache {
        UnitCache {
            list: vec!["sh".into()],
            reader: "lines".into(),
            key_paths: vec![
                ("g1".into(), vec!["g1/".into()]),
                ("g2".into(), vec!["g2/".into()]),
            ],
            tree_key: "t".into(),
            files: Some(std::sync::Arc::new(vec![
                ("g1/f".into(), "aa".into()),
                ("g2/f".into(), "bb".into()),
            ])),
            ..UnitCache::default()
        }
    }

    /// [D] (Review 22, should-fix 7) green asks for the keys of this machine's architecture: another's keys differ,
    /// and a `key-paths` stage is asked for its one whole-tree record without any unit list
    #[test]
    fn green_keys_are_of_the_machines_architecture() {
        let uc = grouped();
        let none = |_: &str| -> Option<Vec<UnitDef>> { panic!("a key-paths stage lists no units") };
        let x86 = gate_unit_keys(&uc, "conformance", "x86_64", none).unwrap();
        let arm = gate_unit_keys(&uc, "conformance", "aarch64", none).unwrap();
        assert_eq!(x86.keys().collect::<Vec<_>>(), vec!["."]);
        assert_ne!(x86, arm, "a record of one architecture is not another's");
    }

    /// [D] a stage with units and no kept list cannot be keyed: the answer names the check to run
    #[test]
    fn green_without_a_kept_unit_list_says_to_run_the_check() {
        let uc = UnitCache {
            key_paths: vec![],
            ..grouped()
        };
        let e = gate_unit_keys(&uc, "test", "x86_64", |_| None).unwrap_err();
        assert!(e.contains("run the check"), "{e}");
    }
}
