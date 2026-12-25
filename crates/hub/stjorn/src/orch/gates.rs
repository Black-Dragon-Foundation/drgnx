//! The gates before a task's merge (`docs/develop/orchestration.md`).
//!
//! [`before_merge`] runs them in order once the merge gate allows a task: trailers, red first (`orch::red_first`),
//! the author check.  A run a gate needs and the hub can make (the task's own test command at its test commit or its
//! tip, an author check at the tip) is started through the queue as a sealed job (`exec::start_sealed`), and the
//! gate waits for it
//! ([`Runs`]); its end is the task's evidence like any other job's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value, json};
use vordr::evidence::Evidence;
use vordr::gates::{State, checks, selector_of, state, trailers, waived};
use vordr::redfirst::{self, Decision};

use crate::host::{Host, JobMeta as Meta};
use crate::runner::TaskTree;

/// A run a gate started: the task it is for, the tree key and selector it runs (so it starts once), and a detached
/// worktree (and the tree it came from) to remove when it ends.
#[derive(Clone, Debug)]
pub struct Run {
    pub task: String,
    pub key: (String, String),
    pub worktree: Option<(PathBuf, PathBuf)>,
}

/// The gates' runs in flight, by exec job id.
#[derive(Default)]
pub struct Runs {
    jobs: Mutex<HashMap<String, Run>>,
}

impl Runs {
    /// TASK's run of SELECTOR at the tree KEY, claimed in the same step as the check that none is in flight (one whose
    /// job ENDED, an end the watcher missed, isn't): the claim's id until [`Self::started`] or [`Self::release`];
    /// none when one is in flight.
    fn claim(
        &self,
        task: &str,
        key: &str,
        selector: &str,
        ended: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let mut jobs = saman::lock(&self.jobs);
        if jobs
            .iter()
            .any(|(id, r)| r.task == task && r.key.0 == key && r.key.1 == selector && !ended(id))
        {
            return None;
        }
        let claim = format!("claim:{task}\n{key}\n{selector}");
        let run = Run {
            task: task.to_owned(),
            key: (key.to_owned(), selector.to_owned()),
            worktree: None,
        };
        jobs.insert(claim.clone(), run);
        Some(claim)
    }

    /// The claim CLAIM started as job ID.
    fn started(&self, claim: &str, id: String, run: Run) {
        let mut jobs = saman::lock(&self.jobs);
        jobs.remove(claim);
        jobs.insert(id, run);
    }

    /// The claim CLAIM started nothing (or started already: then nothing changes).
    fn release(&self, claim: &str) {
        saman::lock(&self.jobs).remove(claim);
    }

    /// Whether TASK waits on a gate's run (`gate-wait`): one is in flight (one whose job ENDED isn't).
    pub fn waiting(&self, task: &str, ended: impl Fn(&str) -> bool) -> bool {
        saman::lock(&self.jobs)
            .iter()
            .any(|(id, r)| r.task == task && !ended(id))
    }

    /// Job ID's run, once it ended (taken out).
    pub fn take(&self, id: &str) -> Option<Run> {
        saman::lock(&self.jobs).remove(id)
    }

    /// Puts back a run that was taken and could not be settled.
    pub fn keep(&self, id: &str, run: Run) {
        saman::lock(&self.jobs).insert(id.to_owned(), run);
    }

    /// The ids of the runs in flight (claims too), for [`ended_ids`].
    pub fn ids(&self) -> Vec<String> {
        saman::lock(&self.jobs).keys().cloned().collect()
    }

    /// The runs whose jobs ENDED (never a claim), taken out: what a watcher that lagged behind the job events missed.
    pub fn take_ended(&self, ended: impl Fn(&str) -> bool) -> Vec<(String, Run)> {
        let mut jobs = saman::lock(&self.jobs);
        let ids: Vec<String> = jobs
            .keys()
            .filter(|id| !id.starts_with("claim:") && ended(id))
            .cloned()
            .collect();
        ids.into_iter()
            .filter_map(|id| jobs.remove(&id).map(|r| (id, r)))
            .collect()
    }
}

/// Which of the gates' runs in flight have ended, as the runner says (read before the claim: the claim's check is
/// sync, under the runs' lock; a run added after the read counts as in flight).
/// The second answer is false when a job could not be asked about: the ids are not all of the ended ones.
pub async fn ended_ids(front: &dyn Host) -> (std::collections::HashSet<String>, bool) {
    let mut ended = std::collections::HashSet::new();
    let mut all = true;
    for id in front.orch().ids() {
        match front.jobs().done(&id).await {
            Ok(Some(_)) => {
                ended.insert(id);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("job {id}: whether it ended is not known: {}", e.message());
                all = false;
            }
        }
    }
    (ended, all)
}

/// A command to run again: from the task's job JOB, in REL (relative to the tree's top).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rerun {
    pub job: String,
    pub rel: String,
    pub argv: Vec<String>,
    pub kind: String,
    pub image: Option<String>,
    pub selector: String,
    /// The test selector variables the job ran with (`vordr::facts::selector_env`): the rerun's selector is its own.
    pub env: Vec<(String, String)>,
}

/// The task's test command to run again: the newest of its EVIDENCE at the tree PREFER, else the newest anywhere,
/// whose job (META) ran inside the task's tree TOP.
pub fn rerun_of(
    evidence: &[Evidence],
    prefer: &str,
    top: &Path,
    meta: impl Fn(&str) -> Option<Meta>,
) -> Option<Rerun> {
    let of = |e: &Evidence| {
        let m = meta(&e.job)?;
        let rel = Path::new(&m.cwd).strip_prefix(top).ok()?;
        let rel = rel.to_string_lossy().into_owned();
        Some(Rerun {
            job: e.job.clone(),
            env: vordr::facts::selector_env(&e.facts.selector, &rel, &m.argv),
            rel,
            argv: m.argv,
            kind: m.kind,
            image: m.image,
            selector: e.facts.selector.clone(),
        })
    };
    evidence
        .iter()
        .rev()
        .filter(|e| e.facts.tree_key == prefer)
        .find_map(of)
        .or_else(|| evidence.iter().rev().find_map(of))
}

pub fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> villa::Result<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output(b)
        .map_err(|e| villa::Error::invalid(format!("git {}: {e}", args.join(" "))))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(villa::Error::invalid(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// The attribution trailers of the commits BASE..TIP in DIR, as `SHORT: line`.
fn trailers_in(
    b: &saman::Blocking,
    dir: &Path,
    base: &str,
    tip: &str,
) -> villa::Result<Vec<String>> {
    let log = git(
        b,
        dir,
        &["log", "--format=%h%x00%B%x1e", &format!("{base}..{tip}")],
    )?;
    let mut out = Vec::new();
    for c in log.split('\x1e') {
        let Some((sha, msg)) = c.trim_start().split_once('\0') else {
            continue;
        };
        out.extend(trailers(msg).into_iter().map(|t| format!("{sha}: {t}")));
    }
    Ok(out)
}

/// A pack's CHECK (an author check, a rule test, a group) as a run.
pub fn run_of(c: &vordr::pack::Check) -> Rerun {
    let kind = if c.run.first().map(String::as_str) == Some("cargo") {
        "cargo"
    } else {
        "other"
    };
    Rerun {
        job: String::new(),
        rel: c.dir.clone(),
        argv: c.run.clone(),
        kind: kind.into(),
        image: None,
        selector: selector_of(c),
        env: Vec::new(),
    }
}

/// Start RERUN for TASK at COMMIT (whose tree key is KEY) of the task's tree TOP, through the queue in an agent's
/// sandbox, once: in a detached worktree beside TOP, removed when the job ends.  Some(why) when the gate holds instead:
/// the run already ended there without a test result (`vordr::evidence::no_rerun`).
pub async fn start(
    front: &dyn Host,
    task: &str,
    top: &Path,
    commit: &str,
    key: &str,
    rerun: &Rerun,
) -> villa::Result<Option<String>> {
    let (done, _) = ended_ids(front).await;
    let ended = |id: &str| done.contains(id);
    let Some(claim) = front.orch().claim(task, key, &rerun.selector, ended) else {
        return Ok(None);
    };
    let r = start_claimed(front, task, top, commit, key, rerun, &claim).await;
    front.orch().release(&claim);
    r
}

/// [`start`] once CLAIM holds the run's place.
async fn start_claimed(
    front: &dyn Host,
    task: &str,
    top: &Path,
    commit: &str,
    key: &str,
    rerun: &Rerun,
    claim: &str,
) -> villa::Result<Option<String>> {
    let t = task.to_owned();
    let evidence = front
        .writer()
        .db
        .read(move |c| norn::read::evidence::of_task(c, &t))
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    if let Some((class, job)) = vordr::evidence::no_rerun(&evidence, key, &rerun.selector) {
        // a gate's own words on the run (its tree moved) before what the job said
        let said = match evidence
            .iter()
            .find(|e| e.job == job)
            .and_then(|e| e.note.clone())
        {
            Some(note) => note,
            None => front.jobs().log_head(&job).await,
        };
        let cmd = rerun.argv.join(" ");
        return Ok(Some(match class {
            vordr::rows::Class::Error => {
                format!("{cmd} failed without a test result (error): {said}")
            }
            c => format!(
                "{cmd} ran twice without a test result ({}): {said}",
                vordr::redfirst::class_word(Some(c))
            ),
        }));
    }
    let (from, c, sel) = (top.to_owned(), commit.to_owned(), rerun.selector.clone());
    let dir = crate::clock::blocking(move |b| detached(b, &from, &c, &sel))
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))??;
    let worktree = Some((top.to_owned(), dir.clone()));
    let cwd = if rerun.rel.is_empty() {
        dir.clone()
    } else {
        dir.join(&rerun.rel)
    };
    let mut p = json!({"argv": rerun.argv, "cwd": cwd.to_string_lossy(), "kind": rerun.kind});
    if let Some(i) = &rerun.image {
        p["image"] = json!(i);
    }
    if !rerun.env.is_empty() {
        let env: Vec<_> = rerun
            .env
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        p["env"] = json!(env);
    }
    let params = serde_json::from_value(p).map_err(|e| villa::Error::invalid(e.to_string()))?;
    // the agent's command (or the pack's, over the agent's tree): in an agent's sandbox, the detached tree its only
    // writable folder
    let gate = crate::host::Sealed {
        label: gate_sid(task, &dir),
        tree: dir.clone(),
    };
    let started = match front.start_sealed(&gate, params).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                task,
                tree = %dir.display(),
                "the gate's run of {} did not start: {}",
                rerun.argv.join(" "),
                e.message
            );
            let run = Run {
                task: task.to_owned(),
                key: (key.to_owned(), rerun.selector.clone()),
                worktree,
            };
            annall::done(
                crate::clock::blocking(move |b| cleanup(b, &run)).await,
                "crate::clock::blocking",
            );
            return Err(villa::Error::unavailable(e.message));
        }
    };
    let id = started.id;
    tracing::info!(
        task,
        job = %id,
        tree = %dir.display(),
        "the gate runs {} at {commit}",
        rerun.argv.join(" ")
    );
    front.orch().started(
        claim,
        id.clone(),
        Run {
            task: task.to_owned(),
            key: (key.to_owned(), rerun.selector.clone()),
            worktree,
        },
    );
    // a job that ended before it was added here was missed by the watcher: settled here
    // no answer: the watcher hears its end, or the gap of a new link settles it
    if matches!(front.jobs().done(&id).await, Ok(Some(_)))
        && let Some(run) = front.orch().take(&id)
    {
        crate::orch::evidence::settle(front, &id, run).await;
    }
    Ok(None)
}

/// The sandbox id of TASK's gate run in the detached tree DIR: `gate-` and the tree's folder name, kept to the letters a
/// session id may hold (no session holds it: the run wakes no one).
pub fn gate_sid(task: &str, dir: &Path) -> String {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or(task);
    let mut sid = String::from("gate-");
    sid.extend(name.chars().map(|c| {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            c
        } else {
            '-'
        }
    }));
    sid
}

/// A detached worktree of the tree TOP at COMMIT, beside it, for the run with SELECTOR (one per run: each goes when
/// its job ends).
fn detached(
    b2: &saman::Blocking,
    top: &Path,
    commit: &str,
    selector: &str,
) -> villa::Result<PathBuf> {
    let name = top
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut h: u32 = 0x811c_9dc5;
    for b in selector.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    let at = top.with_file_name(format!(
        "{name}.gate-{}-{h:08x}",
        &commit[..commit.len().min(12)]
    ));
    if !eitri::fs::present(b2, &at) {
        git(
            b2,
            top,
            &["worktree", "add", "--detach", &at.to_string_lossy(), commit],
        )?;
    }
    Ok(at)
}

/// Remove a gate run's detached worktree once its job ended (blocking: git).
pub fn cleanup(b: &saman::Blocking, run: &Run) {
    if let Some((top, dir)) = &run.worktree
        && let Err(e) = git(
            b,
            top,
            &["worktree", "remove", "--force", &dir.to_string_lossy()],
        )
    {
        tracing::warn!("{}: {e}", dir.display());
    }
}

/// Whether a run of the task's has no result yet (BUSY), asked before its evidence is read (READ): a run that ends
/// between the two is busy in the answer, and one that ended before has its evidence in READ's (its end is taken before
/// it stops being busy), so red first never judges on evidence read before a run's end was recorded (PR 5, macOS: the
/// run ended and its evidence landed between the gate's read and its look).
async fn busy_then_read<B, T, E>(
    busy: impl std::future::Future<Output = B>,
    read: impl std::future::Future<Output = Result<T, E>>,
) -> Result<(B, T), E> {
    let busy = busy.await;
    Ok((busy, read.await?))
}

/// The gates before task TID (number N) of JOB at TREE merges: trailers, red first, the author check, judged at
/// JUDGED (the tip the merge gate checked; none: the branch as it is).  A job approved without a rule pack passes.
pub async fn before_merge(
    front: &dyn Host,
    job: &str,
    tid: &str,
    n: i64,
    tree: &TaskTree,
    judged: Option<&str>,
    data: &Map<String, Value>,
) -> villa::Result<Decision> {
    let (j, t) = (job.to_owned(), tid.to_owned());
    let (busy, (pack, evidence)) = busy_then_read(front.jobs().busy_in_tree(&tree.path), async {
        front
            .writer()
            .db
            .read(move |c| {
                Ok((
                    norn::read::evidence::pack_of_job(c, &j)?,
                    norn::read::evidence::of_task(c, &t)?,
                ))
            })
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))
    })
    .await?;
    let Some(pack) = pack else {
        return Ok(Decision::Pass("the job has no rule pack".into()));
    };
    // with no answer the tree may be busy: the merge waits, and says why
    let busy = match busy {
        Ok(busy) => busy,
        Err(e) => return Ok(Decision::Wait(e.message().to_string())),
    };
    let tip = judged.map_or_else(|| tree.branch.clone(), str::to_owned);
    let (top, base) = (tree.path.clone(), tree.base.clone());
    let body = crate::orch::red_first::body_of(data, n);
    let p = pack.clone();
    let (tip_commit, found, unnoted, inputs, commits) = crate::clock::blocking(move |b| {
        let tip_commit = git(b, &top, &["rev-parse", &tip])?.trim().to_owned();
        let found = if p.on("trailers") {
            trailers_in(b, &top, &base, &tip)?
        } else {
            Vec::new()
        };
        let unnoted = if p.on("merge-notes") {
            crate::orch::notes::check(b, &top, &base, &tip, &p.shared_paths)?
        } else {
            Vec::new()
        };
        let inputs = crate::orch::red_first::inputs(b, &top, &base, &tip, &p, &body)?;
        let commits = crate::orch::red_first::commits(b, &top, &base, &tip, &p)?;
        Ok::<_, villa::Error>((tip_commit, found, unnoted, inputs, commits))
    })
    .await
    .map_err(|e| villa::Error::internal(e.to_string()))??;
    // what the gate checked, for the Flow's detail (base .. tip and each commit)
    let key = tid.to_owned();
    crate::runner::update_data(front, &crate::runner::service(), job, move |d| {
        crate::runner::put_in(d, "commits", &key, Some(commits));
    })
    .await
    .map_err(|e| villa::Error::unavailable(e.message))?;
    if !found.is_empty() {
        return Ok(Decision::Hold(format!(
            "attribution trailers: {}",
            found.join("; ")
        )));
    }
    // like the trailers, a commit's own words: no waiver passes them
    if !unnoted.is_empty() {
        return Ok(Decision::Hold(format!(
            "merge notes: {}. Each needs a line in its merge commit's message: Merge-note: HUNK ours=COMMIT \
             theirs=COMMIT resolution=ours|theirs|both|new | why",
            unnoted.join("; ")
        )));
    }
    // the user's waiver at this tip passes red first and the author check (never the trailers: those are reworded)
    let (waivers, evidence): (Vec<Evidence>, Vec<Evidence>) =
        evidence.into_iter().partition(|e| e.kind == "waiver");
    if let Some(why) = waived(&waivers, &inputs.tip_key) {
        return Ok(Decision::Pass(format!("waived by the user: {why}")));
    }
    let top = tree.path.as_path();
    // a run of the task's that has no result yet (its exec/start on its way, or queued or running) is evidence to
    // come: red first waits for it and is judged again, never holds without it (a slow start, the macOS lane's)
    if busy {
        return Ok(Decision::Wait(
            "a run in the task's tree has no result yet".into(),
        ));
    }
    // what each job of the evidence ran, read before the (sync) search for the command to repeat
    let mut metas = HashMap::new();
    for e in &evidence {
        // no answer would choose another command than the job ran: the gate waits
        match front.jobs().meta(&e.job).await {
            Ok(Some(m)) => {
                metas.insert(e.job.clone(), m);
            }
            Ok(None) => {}
            Err(err) => return Ok(Decision::Wait(err.message().to_string())),
        }
    }
    let meta = |id: &str| metas.get(id).cloned();
    match redfirst::decide(&pack, &inputs, &evidence) {
        Decision::Pass(_) => {}
        Decision::Hold(why) => return Ok(Decision::Hold(why)),
        Decision::Wait(why) => {
            let at_test = evidence.iter().any(|e| e.facts.tree_key == inputs.test_key);
            // the tip's run repeats the red's command; the test commit's repeats the newest at the tip
            let (commit, key, prefer) = if at_test {
                (&tip_commit, &inputs.tip_key, &inputs.test_key)
            } else {
                (&inputs.test_commit, &inputs.test_key, &inputs.tip_key)
            };
            let Some(r) = rerun_of(&evidence, prefer, top, meta) else {
                return Ok(Decision::Hold(format!(
                    "{why}, and no run of the task's tests through the hub to repeat: run them with exec/start, \
                     or say **Red:** none (reason) in the plan"
                )));
            };
            if let Some(why) = start(front, tid, top, commit, key, &r)
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?
            {
                return Ok(Decision::Hold(why));
            }
            return Ok(Decision::Wait(format!(
                "{why}: the hub runs {}",
                r.argv.join(" ")
            )));
        }
    }
    // an author check counts a run made with this machine's toolchain, here (an old green after a bump is no run); the
    // stamp's first read runs the tools, off the worker
    let here = vordr::gates::current(
        &evidence,
        &front.jobs().env_stamp().await,
        &front.jobs().platform(),
    );
    for c in checks(&pack) {
        let sel = selector_of(&c);
        match state(&here, &inputs.tip_key, &sel) {
            State::Green => {}
            State::Red(rows) => {
                return Ok(Decision::Hold(format!(
                    "the author check {} fails at the tip: {}",
                    c.name,
                    rows.join(", ")
                )));
            }
            State::Missing => {
                let r = run_of(&c);
                if let Some(why) = start(front, tid, top, &tip_commit, &inputs.tip_key, &r)
                    .await
                    .map_err(|e| villa::Error::invalid(e.to_string()))?
                {
                    return Ok(Decision::Hold(format!(
                        "the author check {}: {why}",
                        c.name
                    )));
                }
                return Ok(Decision::Wait(format!(
                    "the author check {} runs at the tip",
                    c.name
                )));
            }
        }
    }
    Ok(Decision::Pass(
        "trailers, red first and the author check".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use vordr::evidence::Evidence;
    use vordr::facts::Facts;

    fn ev(job: &str, key: &str, at: f64) -> Evidence {
        Evidence {
            kind: "red".into(),
            task: "t1".into(),
            job: job.into(),
            facts: Facts {
                tree_key: key.into(),
                env_stamp: "e".into(),
                platform: "p".into(),
                selector: format!("sel-{job}"),
            },
            rows: vec![],
            truncated: false,
            at,
            note: None,
        }
    }

    fn meta(cwd: &str, argv: &[&str]) -> Meta {
        Meta {
            kind: "cargo".into(),
            argv: argv.iter().map(|a| a.to_string()).collect(),
            cwd: cwd.into(),
            image: None,
        }
    }

    /// Two gates asking for the same run at once (two pushes) start it once: the check and the claim are one step.
    #[test]
    fn a_run_is_claimed_once_until_it_ends() {
        let runs = Runs::default();
        let none = |_: &str| false;
        let c = runs
            .claim("t", "K", "s", none)
            .expect("the first claims it");
        assert_eq!(runs.claim("t", "K", "s", none), None, "in flight");
        assert!(runs.claim("t", "K", "other", none).is_some());
        let run = Run {
            task: "t".into(),
            key: ("K".into(), "s".into()),
            worktree: None,
        };
        runs.started(&c, "x1".into(), run);
        assert_eq!(runs.claim("t", "K", "s", none), None, "started");
        assert_eq!(
            runs.claim("t", "K", "s", |id| id == "x1").map(|_| ()),
            Some(())
        );
        // a claim that never started is let go
        let d = runs.claim("u", "K", "s", none).unwrap();
        runs.release(&d);
        let e = runs.claim("u", "K", "s", none).unwrap();
        // the watcher lagged: the runs whose jobs ended are taken out to settle; a claim and a running job stay
        let ended = runs.take_ended(|id| id == "x1" || id == e);
        assert_eq!(
            ended.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["x1"]
        );
        assert!(runs.take("x1").is_none());
        assert_eq!(runs.claim("u", "K", "s", none), None, "the claim stays");
    }

    #[test]
    fn the_command_to_rerun_is_the_tasks_own_preferring_the_named_tree() {
        let top = Path::new("/runs/J/1");
        let metas = |id: &str| match id {
            "a" => Some(meta("/runs/J/1/runtime", &["cargo", "test", "-p", "x"])),
            "b" => Some(meta("/runs/J/1", &["bin/drgnx", "test"])),
            "c" => Some(meta("/elsewhere", &["make"])),
            _ => None,
        };
        let e = [
            ev("a", "T", 1.0),
            ev("b", "P", 2.0),
            ev("c", "P", 3.0),
            ev("gone", "P", 4.0),
        ];
        // the newest at the preferred tree whose command ran inside the task's tree
        let r = rerun_of(&e, "P", top, metas).unwrap();
        assert_eq!((r.job.as_str(), r.rel.as_str()), ("b", ""));
        assert_eq!(r.argv, vec!["bin/drgnx", "test"]);
        // none there: the newest anywhere in the task's tree
        let r = rerun_of(&e, "Z", top, metas).unwrap();
        assert_eq!(
            (r.job.as_str(), r.rel.as_str(), r.kind.as_str()),
            ("b", "", "cargo")
        );
        let r = rerun_of(&e[..1], "Z", top, metas).unwrap();
        assert_eq!(r.rel, "runtime");
        assert!(
            rerun_of(&e[2..], "P", top, metas).is_none(),
            "outside the tree, or gone"
        );
        // the test selector the job ran with goes with the rerun, so its selector is the job's
        let env = vec![("DRGNX_TEST_SELECTOR".to_string(), "^a/".to_string())];
        let argv: Vec<String> = vec!["bin/drgnx".into(), "test".into()];
        let mut sel = ev("b", "P", 5.0);
        sel.facts.selector = vordr::facts::selector("", &argv, &env);
        let r = rerun_of(&[sel], "P", top, metas).unwrap();
        assert_eq!(r.env, env);
        assert_eq!(vordr::facts::selector(&r.rel, &r.argv, &r.env), r.selector);
    }

    /// A run that ends, and has its evidence recorded, right after the gate read the task's evidence is still busy in
    /// the gate's answer: it waits for it, never holds on "no run to repeat" over evidence read before the run's end
    /// (PR 5, macOS: the run's evidence landed between the gate's read and its busy check).
    #[test]
    fn a_run_that_ends_after_the_evidence_read_is_busy_in_the_answer() {
        saman::block_on_current(async move {
            // the run is busy and has no evidence yet; the read is the moment it ends and its evidence is recorded
            let state = std::sync::Mutex::new((true, Vec::<&str>::new()));
            let (busy, evidence) = busy_then_read(async { saman::lock(&state).0 }, async {
                let mut s = saman::lock(&state);
                let read = s.1.clone();
                *s = (false, vec!["the run's red"]);
                Ok::<_, ()>(read)
            })
            .await
            .unwrap();
            assert!(
                busy || !evidence.is_empty(),
                "the run is in neither: busy {busy}, evidence {evidence:?}"
            );
            // a run that ended before: its evidence is read, and nothing is busy
            let state = std::sync::Mutex::new((false, vec!["the run's red"]));
            let (busy, evidence) = busy_then_read(async { saman::lock(&state).0 }, async {
                Ok::<_, ()>(saman::lock(&state).1.clone())
            })
            .await
            .unwrap();
            assert_eq!((busy, evidence), (false, vec!["the run's red"]));
        })
    }
}
