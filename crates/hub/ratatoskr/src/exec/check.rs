//! `jobs/check` (docs/develop/hub.md, "Runners: checks"): the worktree frozen once, the project file read from the
//! frozen tree, the graph of the stages asked for, and each stage a job of the queue, joined to one in flight or answered
//! by the author's pass of the last day when its identity says so.

use super::*;
use crate::runners::check::{self as graph, TreeFacts, Word};
use crate::runners::checks::{CheckRec, JobEnd, StageRec};
use crate::runners::frozen::FrozenFiles;
use crate::runners::images::{Registry, TagDigests};
use crate::runners::jobpack::{self, Source};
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
    let projects: Vec<String> = match crate::graph::project_of(cwd).await {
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
    let words: Vec<Word> = p
        .stages
        .iter()
        .map(|s| graph::parse_word(s.as_str()))
        .collect();
    if words.is_empty() {
        return Err(invalid("stages: name at least one stage or pipeline"));
    }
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
    let visibility = setting(f, &cwd, "drgnx-runners-project-visibility")
        .await
        .and_then(|v| v.as_str().map(crate::runners::sync::Visibility::parse))
        .unwrap_or_default();
    let shared_overlay = setting(f, &cwd, "drgnx-runners-shared-overlay")
        .await
        .and_then(|v| v.as_bool())
        == Some(true);
    let overlay_dir = setting(f, &cwd, "drgnx-runners-jobs-overlay")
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
    let check = inner.new_id().replace('j', "c");
    let tree_key = frozen.input_key.clone();
    let env = format!("{}\n{}", env_stamp(), local_platform());
    let req = graph::Request {
        check: &check,
        role,
        fresh: p.fresh,
        words: &words,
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
        let kind = if pl.image.is_some() {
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
        let mut place = placement(f, c, &sp, Machine::Auto, runners).await?;
        place.suite = job.suite.clone();
        place.pack_overlay = jobpack::overlay_entry(&found, &pl.stage);
        place.needs = needs;
        place.pack = Some(job.clone());
        let container = pl.image.as_ref().map(|image| ContainerJob {
            image: image.clone(),
            caps: crate::settings::containers::caps(&f.settings.current().loaded.values),
            net: None,
        });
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
