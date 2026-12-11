//! `ratatoskr jobs …`: the runners' jobs from a terminal (docs/guide/jobs.md; `ratatoskr job` is the plan jobs'). A
//! client of the running hub, `ensure`d first: every subcommand is one or a few hub calls, so the rules are the hub's.
//!
//! - `jobs [--once]`: the live jobs and each machine (free memory, pressure, reservations, the island's holder, the disk).
//! - `jobs why J`, `jobs log J [-f]`, `jobs stop J`, `jobs history JOB` (also `jobs --history JOB`).
//! - `jobs peaks [JOB] [--top N] [--over 3G]`: the biggest processes by memory peak, by command and unit.
//! - `jobs check WORKTREE [tag=NAME] STAGE… [--wait|--detach] [--out DIR] [--fresh] [--role gate]`: a check; with
//!   `--wait` (the default) it writes `summary.txt` (`STAGE rc=N`) and one log per stage into DIR and exits 0, 1 or 75.
//! - `jobs run [--light] [--machine M] [--mem MIB] [--feature F]… --image NAME -- CMD…`: one container job.
//! - `jobs pin add|rm ID`, `jobs pin list`; `jobs artifacts [--kind K]`.
//! - `jobs pack show [--json] [--overlay DIR] [WORKTREE]`, `jobs pack lint FILE`: the project file, read here.
//! - `jobs green WORKTREE|COMMIT [--run] [--tag T]`: whether every unit of the project's `[gate]` has a pass record at
//!   that tree (`MISSING stage unit` lines); exit 0 green, 1 something missing, 2 no answer.
//! - `jobs records prune`: the pass records unused for 14 days go now.
//! - `jobs project add PATH [--name N]`, `jobs project list`, `jobs project remove ID`: register a repository (prints
//!   its id), list them, forget one.
//! - `jobs allow PROJECT CLASS [VALUE] [--rm]`: add (or remove) an image, tool, host, net or build-net entry of a project's
//!   allow-list; without VALUE, list it.
//! - `jobs retire NAME…`: `git worktree remove` (never `--force`), then the hub lets go of what it held for each.
//!
//! Exit 0 when the hub did what was asked, 1 when it answered with an error or a check failed, 2 for arguments that do
//! not parse, 75 when a check had no result (infra).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::runners::{
    Artifacts, CheckRole, CheckStarted, CheckState, GreenAnswer, History, JobsStatus, Peaks, Pins,
    RecordsPruned, Verdict, Why,
};
use runstav::paths::Env;
use serde_json::{Value, json};

use crate::cli::ENSURE_TIMEOUT;
use crate::client::{Client, Patient, Wait, watchdog_holds};
use leidangr::runners::check;
use leidangr::runners::green::{self, Green};

/// How long a call waits before it asks the hub's watchdog whether the hub is held alive: a slice, never a budget. A
/// busy hub (an artifact made, a check frozen) answers late, and a late answer is still the answer; a hub that is gone
/// ends the call as unavailable.
const SLICE: Duration = Duration::from_secs(5);
/// How often a waiting check asks where its stages stand.
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub struct JobsCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    Status {
        once: bool,
    },
    Why {
        id: String,
    },
    /// `checks [--limit N]`: the open checks and the last ended ones, each with how its stages stand.
    Checks {
        limit: Option<u32>,
    },
    Log {
        id: String,
        follow: bool,
    },
    Stop {
        id: String,
    },
    History {
        job: String,
    },
    Peaks {
        job: Option<String>,
        top: Option<u32>,
        over_mib: Option<u64>,
    },
    Check {
        worktree: PathBuf,
        tag: Option<String>,
        stages: Vec<String>,
        wait: bool,
        out: Option<PathBuf>,
        fresh: bool,
        role: CheckRole,
        /// `--image NAME` or `image=NAME`: the toolchain image of every stage, instead of the project file's.
        image: Option<String>,
    },
    Run {
        light: bool,
        machine: Option<String>,
        mem_mib: Option<u64>,
        /// `--wall MIN`: the job's time box, minutes.
        wall_min: Option<u64>,
        features: Vec<String>,
        image: Option<String>,
        argv: Vec<String>,
    },
    PinAdd {
        id: String,
    },
    PinRm {
        id: String,
    },
    PinList,
    Artifacts {
        kind: Option<String>,
    },
    PackShow {
        worktree: Option<PathBuf>,
        overlay: Option<PathBuf>,
    },
    PackLint {
        file: PathBuf,
    },
    Retire {
        names: Vec<String>,
    },
    /// `green WORKTREE|COMMIT [--run] [--tag T]`: whether every unit of the project's gate has a pass record at that
    /// tree (drgnx-green's equal).
    Green {
        /// A worktree folder, or a commit (hex) frozen from the repository directly.
        target: String,
        run: bool,
        tag: Option<String>,
        /// Whose passes answer: the gate's (the default) or the author's own.
        role: CheckRole,
    },
    /// `records prune`: the pass records unused for 14 days go now.
    RecordsPrune,
    /// `project add PATH [--name N]`: the repository PATH is in, registered (only the user may).
    ProjectAdd {
        path: PathBuf,
        name: Option<String>,
    },
    /// `project list`: the registered projects, each with its id.
    ProjectList,
    /// `project remove ID`: project ID forgotten, with its clones' mappings (only the user may).
    ProjectRemove {
        id: String,
    },
    /// `allow PROJECT CLASS [VALUE] [--rm]`: VALUE added to (or, with `--rm`, removed from) PROJECT's CLASS allow-list;
    /// without a VALUE the list is shown.
    Allow {
        project: String,
        class: String,
        value: Option<String>,
        on: bool,
    },
}

/// A size as MiB: a number with an optional `K`, `M` or `G` (`3G` is 3072); a bare number is MiB.
fn mib_of(text: &str) -> villa::Result<u64> {
    let (n, mult) = match text.chars().last() {
        Some('G' | 'g') => (&text[..text.len() - 1], 1024),
        Some('M' | 'm') => (&text[..text.len() - 1], 1),
        Some('K' | 'k') => (&text[..text.len() - 1], 0),
        _ => (text, 1),
    };
    let n: u64 = n
        .parse()
        .map_err(|_| bad(format!("a size is a number with K, M or G, not {text:?}")))?;
    Ok(if mult == 0 { n / 1024 } else { n * mult })
}

fn bad(msg: impl Into<String>) -> villa::Error {
    villa::Error::invalid(msg.into())
}

/// The arguments after `jobs`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<JobsCommand> {
    let mut all: Vec<String> = vec![];
    for a in args {
        all.push(
            a.into_string()
                .map_err(|a| bad(format!("{a:?} is not text")))?,
        );
    }
    // a command after `--` is not ours to read
    let split = all.iter().position(|a| a == "--");
    let tail: Vec<String> = split.map(|i| all[i + 1..].to_vec()).unwrap_or_default();
    if let Some(i) = split {
        all.truncate(i);
    }
    let mut json = false;
    let mut words: Vec<String> = vec![];
    let mut flags: Vec<(String, Option<String>)> = vec![];
    let mut it = all.into_iter().peekable();
    // options that take a value
    const VALUED: &[&str] = &[
        "out", "role", "machine", "mem", "feature", "image", "kind", "overlay", "history", "top",
        "over", "tag", "wall", "name", "limit",
    ];
    while let Some(a) = it.next() {
        if let Some(name) = a.strip_prefix("--") {
            match name {
                "json" => json = true,
                n if VALUED.contains(&n) => {
                    let v = it
                        .next()
                        .ok_or_else(|| bad(format!("--{n} needs a value")))?;
                    flags.push((n.to_string(), Some(v)));
                }
                n => flags.push((n.to_string(), None)),
            }
        } else if a == "-f" {
            flags.push(("follow".into(), None));
        } else {
            words.push(a);
        }
    }
    let has = |n: &str| flags.iter().any(|(k, _)| k == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(k, _)| k == n)
            .and_then(|(_, v)| v.clone())
    };
    let vals = |n: &str| -> Vec<String> {
        flags
            .iter()
            .filter(|(k, _)| k == n)
            .filter_map(|(_, v)| v.clone())
            .collect()
    };
    let allowed = |names: &[&str]| -> villa::Result<()> {
        match flags.iter().find(|(k, _)| !names.contains(&k.as_str())) {
            Some((k, _)) => Err(bad(format!("unknown option --{k}"))),
            None => Ok(()),
        }
    };
    let one = |what: &str, w: &[String]| -> villa::Result<String> {
        match w {
            [x] => Ok(x.clone()),
            [] => Err(bad(format!("{what} is needed"))),
            [_, extra, ..] => Err(bad(format!("unexpected argument {extra:?}"))),
        }
    };
    let name = words.first().cloned();
    let rest: Vec<String> = words.iter().skip(1).cloned().collect();
    let sub = match name.as_deref() {
        None => {
            if let Some(job) = val("history") {
                allowed(&["history"])?;
                Sub::History { job }
            } else {
                allowed(&["once"])?;
                Sub::Status { once: has("once") }
            }
        }
        Some("why") => {
            allowed(&[])?;
            Sub::Why {
                id: one("a job id", &rest)?,
            }
        }
        Some("checks") => {
            allowed(&["limit"])?;
            if let [extra, ..] = rest.as_slice() {
                return Err(bad(format!("unexpected argument {extra:?}")));
            }
            let limit = match val("limit") {
                Some(l) => Some(
                    l.parse::<u32>()
                        .map_err(|_| bad(format!("--limit is a number, not {l:?}")))?,
                ),
                None => None,
            };
            Sub::Checks { limit }
        }
        Some("log") => {
            allowed(&["follow"])?;
            Sub::Log {
                id: one("a job id", &rest)?,
                follow: has("follow"),
            }
        }
        Some("stop") => {
            allowed(&[])?;
            Sub::Stop {
                id: one("a job id", &rest)?,
            }
        }
        Some("history") => {
            allowed(&[])?;
            Sub::History {
                job: one("a job name", &rest)?,
            }
        }
        Some("peaks") => {
            allowed(&["top", "over"])?;
            let job = match rest.as_slice() {
                [] => None,
                [j] => Some(j.clone()),
                [_, extra, ..] => return Err(bad(format!("unexpected argument {extra:?}"))),
            };
            let top = match val("top") {
                Some(t) => Some(
                    t.parse::<u32>()
                        .map_err(|_| bad(format!("--top is a number, not {t:?}")))?,
                ),
                None => None,
            };
            let over_mib = val("over").map(|o| mib_of(&o)).transpose()?;
            Sub::Peaks { job, top, over_mib }
        }
        Some("check") => {
            allowed(&["wait", "detach", "out", "fresh", "role", "image"])?;
            if has("wait") && has("detach") {
                return Err(bad("--wait and --detach are opposites"));
            }
            let Some((worktree, stages)) = rest.split_first() else {
                return Err(bad("check needs a worktree"));
            };
            let mut tag = None;
            let mut fresh = has("fresh");
            let mut image = val("image");
            let mut names = vec![];
            for s in stages {
                // the shim's words: `tag=T`, `full=1` (every job runs again), `image=NAME`
                if let Some(t) = s.strip_prefix("tag=") {
                    tag = Some(t.to_string());
                } else if let Some(f) = s.strip_prefix("full=") {
                    match f {
                        "1" => fresh = true,
                        "0" => {}
                        other => return Err(bad(format!("full= is 0 or 1, not {other:?}"))),
                    }
                } else if let Some(i) = s.strip_prefix("image=") {
                    if i.is_empty() {
                        return Err(bad("image= needs an image reference"));
                    }
                    image = Some(i.to_string());
                } else {
                    names.push(s.clone());
                }
            }
            if image.as_deref() == Some("") {
                return Err(bad("--image needs an image reference"));
            }
            // `prune` alone prunes the pass records; `wincheck` is run on its own
            if names.iter().any(|n| n == "prune") {
                if names.len() > 1 || tag.is_some() || fresh || image.is_some() {
                    return Err(bad(
                        "prune is a command of its own: name no other stage or word",
                    ));
                }
                return Ok(JobsCommand {
                    sub: Sub::RecordsPrune,
                    json,
                });
            }
            if names.iter().any(|n| n == "wincheck") && names.len() > 1 {
                return Err(bad("wincheck runs alone: name no other stage"));
            }
            let role = match val("role").as_deref() {
                None | Some("author") => CheckRole::Author,
                Some("gate") => CheckRole::Gate,
                Some(other) => return Err(bad(format!("--role is author or gate, not {other:?}"))),
            };
            Sub::Check {
                worktree: worktree.into(),
                tag,
                stages: names,
                wait: !has("detach"),
                out: val("out").map(PathBuf::from),
                fresh,
                role,
                image,
            }
        }
        Some("run") => {
            allowed(&["light", "machine", "mem", "feature", "image", "wall"])?;
            if !rest.is_empty() {
                return Err(bad("run takes its command after `--`"));
            }
            if tail.is_empty() {
                return Err(bad("run needs a command after `--`"));
            }
            let mem_mib = match val("mem") {
                Some(m) => Some(
                    m.parse::<u64>()
                        .map_err(|_| bad(format!("--mem is a number of MiB, not {m:?}")))?,
                ),
                None => None,
            };
            let wall_min = match val("wall") {
                Some(w) => match w.parse::<u64>() {
                    Ok(n) if n > 0 => Some(n),
                    _ => {
                        return Err(bad(format!(
                            "--wall is a number of minutes above 0, not {w:?}"
                        )));
                    }
                },
                None => None,
            };
            let image = val("image");
            if image.is_none() {
                return Err(bad("run needs --image NAME: it is a container job"));
            }
            Sub::Run {
                light: has("light"),
                machine: val("machine"),
                mem_mib,
                wall_min,
                features: vals("feature"),
                image,
                argv: tail.clone(),
            }
        }
        Some("pin") => {
            allowed(&[])?;
            match rest.split_first() {
                Some((v, id)) if v == "add" => Sub::PinAdd {
                    id: one("an id", id)?,
                },
                Some((v, id)) if v == "rm" => Sub::PinRm {
                    id: one("an id", id)?,
                },
                Some((v, r)) if v == "list" && r.is_empty() => Sub::PinList,
                _ => return Err(bad("pin is `add ID`, `rm ID` or `list`")),
            }
        }
        Some("artifacts") => {
            allowed(&["kind"])?;
            if let Some(extra) = rest.first() {
                return Err(bad(format!("unexpected argument {extra:?}")));
            }
            Sub::Artifacts { kind: val("kind") }
        }
        Some("pack") => match rest.split_first() {
            Some((v, r)) if v == "show" => {
                allowed(&["overlay"])?;
                if r.len() > 1 {
                    return Err(bad(format!("unexpected argument {:?}", r[1])));
                }
                Sub::PackShow {
                    worktree: r.first().map(PathBuf::from),
                    overlay: val("overlay").map(PathBuf::from),
                }
            }
            Some((v, r)) if v == "lint" => {
                allowed(&[])?;
                Sub::PackLint {
                    file: one("a file", r)?.into(),
                }
            }
            _ => return Err(bad("pack is `show [WORKTREE]` or `lint FILE`")),
        },
        Some("retire") => {
            allowed(&[])?;
            if rest.is_empty() {
                return Err(bad("retire needs worktree names"));
            }
            Sub::Retire { names: rest }
        }
        Some("records") => match rest.as_slice() {
            [v] if v == "prune" => {
                allowed(&[])?;
                Sub::RecordsPrune
            }
            _ => return Err(bad("records is `prune`")),
        },
        Some("green") => {
            allowed(&["run", "tag", "role"])?;
            let role = match val("role").as_deref() {
                None | Some("gate") => CheckRole::Gate,
                Some("author") => CheckRole::Author,
                Some(other) => return Err(bad(format!("--role is author or gate, not {other:?}"))),
            };
            Sub::Green {
                target: one("a worktree or a commit", &rest)?,
                run: has("run"),
                tag: val("tag"),
                role,
            }
        }
        Some("project") => match rest.split_first() {
            Some((v, r)) if v == "add" => {
                allowed(&["name"])?;
                Sub::ProjectAdd {
                    path: one("a repository path", r)?.into(),
                    name: val("name"),
                }
            }
            Some((v, r)) if v == "list" && r.is_empty() => {
                allowed(&[])?;
                Sub::ProjectList
            }
            Some((v, r)) if v == "remove" => {
                allowed(&[])?;
                Sub::ProjectRemove {
                    id: one("a project id", r)?,
                }
            }
            _ => {
                return Err(bad(
                    "project is `add PATH [--name N]`, `list` or `remove ID`",
                ));
            }
        },
        Some("allow") => {
            allowed(&["rm"])?;
            let (project, class, value) = match rest.as_slice() {
                [p, c] if !has("rm") => (p.clone(), c.clone(), None),
                [p, c, v] => (p.clone(), c.clone(), Some(v.clone())),
                _ => return Err(bad("allow is `PROJECT CLASS [VALUE] [--rm]`")),
            };
            Sub::Allow {
                project,
                class,
                value,
                on: !has("rm"),
            }
        }
        Some(other) => return Err(bad(format!("unknown jobs subcommand {other:?}"))),
    };
    Ok(JobsCommand { sub, json })
}

fn absolute(cwd: &Path, p: &Path) -> String {
    cwd.join(p).to_string_lossy().into_owned()
}

impl JobsCommand {
    /// The first hub call, when there is one (`pack`, `retire` and `check`'s polling work here first or after).
    /// Relative paths are relative to `cwd`.
    pub fn request(&self, b2: &saman::Blocking, cwd: &Path) -> Option<(&'static str, Value)> {
        Some(match &self.sub {
            Sub::Status { .. } => ("jobs/status", json!({})),
            Sub::Why { id } => ("jobs/why", json!({"id": id})),
            Sub::Checks { limit } => (
                "jobs/checks",
                limit.map_or_else(|| json!({}), |l| json!({"limit": l})),
            ),
            Sub::Log { id, .. } => ("exec/log", json!({"id": id, "tail_bytes": 65536})),
            Sub::Stop { id } => ("exec/stop", json!({"id": id})),
            Sub::History { job } => ("jobs/history", json!({"job": job})),
            Sub::Peaks { job, top, over_mib } => {
                let mut p = json!({});
                if let Some(j) = job {
                    p["job"] = json!(j);
                }
                if let Some(t) = top {
                    p["top"] = json!(t);
                }
                if let Some(o) = over_mib {
                    p["over_mib"] = json!(o);
                }
                ("jobs/peaks", p)
            }
            Sub::Check {
                worktree,
                tag,
                stages,
                fresh,
                role,
                image,
                ..
            } => {
                let mut p = json!({"worktree": absolute(cwd, worktree), "stages": stages});
                if let Some(i) = image {
                    p["image"] = json!(i);
                }
                if let Some(t) = tag {
                    p["tag"] = json!(t);
                }
                if *fresh {
                    p["fresh"] = json!(true);
                }
                if *role == CheckRole::Gate {
                    p["role"] = json!("gate");
                }
                ("jobs/check", p)
            }
            Sub::Run {
                light,
                machine,
                mem_mib,
                wall_min,
                features,
                image,
                argv,
            } => {
                let mut p = json!({
                    "argv": argv,
                    "cwd": cwd.to_string_lossy(),
                    "kind": "container",
                    "heavy": !light,
                });
                if let Some(i) = image {
                    p["image"] = json!(i);
                }
                if let Some(m) = machine {
                    p["machine"] = json!(m);
                }
                // the scheduler's reservation (a container job's cgroup is the runner's own: `memory_max` is not for it)
                if let Some(m) = mem_mib {
                    p["mem_mib"] = json!(m);
                }
                if let Some(w) = wall_min {
                    p["timebox_s"] = json!(w * 60);
                }
                if !features.is_empty() {
                    p["features"] = json!(features);
                }
                ("exec/start", p)
            }
            Sub::PinAdd { id } => ("jobs/pin", json!({"id": id, "on": true})),
            Sub::PinRm { id } => ("jobs/pin", json!({"id": id, "on": false})),
            Sub::PinList => ("jobs/pin", json!({})),
            Sub::Artifacts { kind } => (
                "jobs/artifacts",
                kind.as_ref()
                    .map_or_else(|| json!({}), |k| json!({"kind": k})),
            ),
            Sub::Green {
                target,
                run,
                tag,
                role,
            } => {
                let is_commit = (7..=40).contains(&target.len())
                    && target.bytes().all(|b| b.is_ascii_hexdigit())
                    && !eitri::fs::present(b2, cwd.join(target));
                let mut p = if is_commit {
                    json!({"commit": target})
                } else {
                    json!({"worktree": absolute(cwd, Path::new(target))})
                };
                if *run {
                    p["run"] = json!(true);
                }
                if let Some(t) = tag {
                    p["tag"] = json!(t);
                }
                if *role == CheckRole::Author {
                    p["role"] = json!("author");
                }
                ("jobs/green", p)
            }
            Sub::RecordsPrune => ("jobs/records-prune", json!({})),
            Sub::ProjectAdd { path, name } => {
                let mut p = json!({"path": absolute(cwd, path)});
                if let Some(n) = name {
                    p["name"] = json!(n);
                }
                ("jobs/project-add", p)
            }
            Sub::ProjectList => ("jobs/project-list", json!({})),
            Sub::ProjectRemove { id } => ("jobs/project-remove", json!({"id": id})),
            Sub::Allow {
                project,
                class,
                value,
                on,
            } => {
                let mut p = json!({"project": project, "class": class, "on": on});
                if let Some(v) = value {
                    p["value"] = json!(v);
                }
                ("jobs/allow", p)
            }
            Sub::PackShow { .. } | Sub::PackLint { .. } | Sub::Retire { .. } => return None,
        })
    }
}

fn eta(s: u64) -> String {
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min", (s + 30) / 60)
    }
}

/// `jobs`' frame: the live jobs, then the machines.
pub fn render_status(s: &JobsStatus) -> String {
    use runstav::methods::exec::ExecStatus;
    let mut out = String::new();
    if s.jobs.is_empty() {
        out.push_str("no jobs\n");
    } else {
        out.push_str("jobs\n");
        for j in &s.jobs {
            let name = j
                .name
                .clone()
                .or_else(|| j.argv.first().cloned())
                .unwrap_or_default();
            let (state, detail) = match j.status {
                ExecStatus::Running => (
                    "running",
                    format!("on {}", j.machine.as_deref().unwrap_or("local")),
                ),
                _ => (
                    "waiting",
                    j.waiting
                        .clone()
                        .unwrap_or_else(|| "waits for room".to_string()),
                ),
            };
            let tests = j.tests.map_or(String::new(), |t| {
                format!("  {}", tests_text(t.ran, t.total, t.failed))
            });
            out.push_str(&format!("  {}  {state}  {name}  {detail}{tests}\n", j.id));
            if let Some(q) = j.quiet_since {
                out.push_str(&format!(
                    "      quiet since {} (no CPU, output or test progress)\n",
                    clock(q)
                ));
            }
            if let Some(u) = &j.unreachable {
                let day = u.since % 86_400;
                out.push_str(&format!(
                    "      runner unreachable since {:02}:{:02}Z ({}); the attempt runs on until its grace ends\n",
                    day / 3600,
                    day % 3600 / 60,
                    u.runner
                ));
            }
            if let Some(w) = s.waiters.iter().find(|w| w.job == j.id) {
                out.push_str(&format!(
                    "      {}\n",
                    leidangr::runners::waits::place_line(
                        w.place as usize,
                        w.total as usize,
                        w.head_need_mib
                    )
                ));
            }
        }
    }
    out.push_str("machines\n");
    for m in &s.machines {
        let mut line = format!(
            "  {}: free {} MiB, reserved {} MiB, {} running",
            m.name, m.free_mib, m.reserved_mib, m.running
        );
        if let Some((mem, cpu, io)) = m.psi {
            line.push_str(&format!(
                ", pressure mem {mem:.0} cpu {cpu:.0} io {io:.0} %"
            ));
        }
        match &m.island {
            Some(j) => line.push_str(&format!(", island held by {j}")),
            None => line.push_str(", island free"),
        }
        if !m.disk.is_empty() {
            let disk: Vec<String> = m
                .disk
                .iter()
                .map(|(k, b)| format!("{k} {:.1} GiB", *b as f64 / (1u64 << 30) as f64))
                .collect();
            line.push_str(&format!(", disk {}", disk.join(", ")));
        }
        if m.jobs_off {
            line.push_str(", jobs off");
        }
        line.push('\n');
        out.push_str(&line);
        if let Some(d) = &m.degraded {
            out.push_str(&format!("    DEGRADED ({}): {}\n", d.kind, d.why));
        }
        for n in &m.notes {
            out.push_str(&format!("    {n}\n"));
        }
    }
    out
}

/// How an end reads: the word that names its kind (`red`: the job's own failure; `infra`: not the job's fault) and the
/// reason in words.
fn end_text(r: &runstav::methods::runners::EndReason) -> (&'static str, String) {
    use runstav::methods::runners::EndReason as R;
    let exit = |e: &Option<i32>, s: &Option<i32>| match (e, s) {
        (Some(c), _) => format!(", exit {c}"),
        (None, Some(sig)) => format!(", signal {sig}"),
        _ => String::new(),
    };
    match r {
        R::Passed => ("passed", "it passed".into()),
        R::StepFailed {
            step,
            steps,
            exit: e,
            signal,
        } => (
            "red",
            format!("step {step} of {steps} failed{}", exit(e, signal)),
        ),
        R::FetchFailed {
            hosts,
            step,
            steps,
            exit: e,
        } => (
            "red",
            format!(
                "fetch failed (step {step} of {steps}{}; hosts {})",
                exit(e, &None),
                hosts.join(", ")
            ),
        ),
        R::TestsFailed { ran, failed, first } => (
            "red",
            format!("{failed} of {ran} tests failed: {}", first.join(", ")),
        ),
        R::Infra { class, detail } => ("infra", format!("{class}: {detail}")),
        R::TimedOut { limit_s } => ("timed out", format!("it ran past its {limit_s} s time box")),
        R::Stopped { by } => ("stopped", format!("{by} stopped it")),
        R::NeedFailed { job, verdict } => {
            ("infra", format!("the job it needs, {job}, ended {verdict}"))
        }
        R::NoMachine => ("infra", "no machine can take it".into()),
        R::WaitedPast { limit_s } => ("infra", format!("it waited past its limit of {limit_s} s")),
        R::Denied => ("infra", "you denied its card".into()),
        R::RunnerLost { runner } => ("infra", format!("runner {runner} was lost")),
        R::HubRestarted => ("infra", "the hub restarted while it ran".into()),
        R::Oom => (
            "infra",
            "it ran out of memory and no larger attempt was left".into(),
        ),
    }
}

/// `jobs why J`'s lines for a running job's tests: the counts, then each running test with its time, and `slow` or
/// `retry N` when it is so.
pub fn render_tests(p: &runstav::methods::runners::TestProgress) -> String {
    let mut out = format!("{}\n", tests_text(p.ran, p.total, p.failed));
    for t in &p.running {
        let mark = match (t.slow, t.retry) {
            (true, Some(n)) => format!("  slow, retry {n}"),
            (true, None) => "  slow".to_string(),
            (false, Some(n)) => format!("  retry {n}"),
            (false, None) => String::new(),
        };
        out.push_str(&format!(
            "  {}  since {} (the runner's clock){mark}\n",
            t.name,
            clock(t.since_ms / 1000)
        ));
    }
    out
}

/// `120/400 tests, 2 failed`: the counts of a run; without a total, `120 tests`.
fn tests_text(ran: u32, total: Option<u32>, failed: u32) -> String {
    let mut s = match total {
        Some(t) => format!("{ran}/{t} tests"),
        None => format!("{ran} tests"),
    };
    if failed > 0 {
        s.push_str(&format!(", {failed} failed"));
    }
    s
}

/// The time of day, UTC, of T seconds since the epoch: `01:00Z`.
fn clock(t: u64) -> String {
    let day = t % 86_400;
    format!("{:02}:{:02}Z", day / 3600, day % 3600 / 60)
}

/// `jobs checks`' lines: one row per check, its stages in order each as `name word`, with the percent of a running stage
/// and the seconds, and a `*` after each stage of the critical path.
pub fn render_checks(c: &runstav::methods::runners::Checks) -> String {
    use runstav::methods::runners::StageWord as W;
    if c.checks.is_empty() {
        return "no checks\n".into();
    }
    let mut out = String::new();
    for l in &c.checks {
        let stages: Vec<String> = l
            .stages
            .iter()
            .map(|s| {
                let word = match s.word {
                    W::Pass => "pass",
                    W::Red => "red",
                    W::RedInfra => "red-infra",
                    W::Running => "running",
                    W::Waiting => "waiting",
                    W::Cached => "cached",
                    W::NotAsked => "not-asked",
                };
                let mut cell = format!("{} {word}", s.stage);
                if let Some(p) = s.percent {
                    cell.push_str(&format!(" {p}%"));
                }
                if let Some(t) = s.secs {
                    cell.push_str(&format!(" {t}s"));
                }
                if s.critical {
                    cell.push_str(" *");
                }
                cell
            })
            .collect();
        let state = if l.ended.is_some() { "ended" } else { "open" };
        out.push_str(&format!(
            "{}  {}  {}  {state}  {}\n",
            l.check,
            l.submitter,
            l.project,
            stages.join("  ")
        ));
    }
    out
}

/// `jobs why J`'s lines.
pub fn render_why(w: &Why) -> String {
    let mut out = String::new();
    // a job that ended says how: its reason, then the last lines of its log
    if let Some(e) = &w.end {
        let (word, text) = end_text(&e.reason);
        out.push_str(&format!("ended {word}: {text}\n"));
        for l in &e.log_tail {
            out.push_str(&format!("  | {l}\n"));
        }
        if let Some(c) = &e.cache {
            out.push_str(&format!(
                "compiler cache: {} hits, {} misses ({}%)\n",
                c.hits, c.misses, c.rate_pct
            ));
        }
    }
    if let Some(q) = w.quiet_since {
        out.push_str(&format!(
            "quiet since {} (no CPU, output or test progress)\n",
            clock(q)
        ));
    }
    if w.steps.is_empty() {
        if w.end.is_none() && w.quiet_since.is_none() {
            return "no such job, or it has ended\n".into();
        }
        return out;
    }
    for (i, s) in w.steps.iter().enumerate() {
        out.push_str(&" ".repeat(i * 2));
        out.push_str(&format!("{}: {}", s.job, s.text));
        if let Some(e) = s.eta_s {
            out.push_str(&format!(" (about {})", eta(e)));
        }
        out.push('\n');
    }
    out
}

/// Each stage of STATE that has ended (no longer queued or running) and not yet in WRITTEN: its log copied to
/// `OUT/<stage>.log` now, so a red stage's log is there while the check goes on (and if it is stopped).
fn write_ended_logs(
    b: &saman::Blocking,
    state: &CheckState,
    out: &Path,
    written: &mut Vec<String>,
) -> villa::Result<()> {
    for st in &state.stages {
        if st.state.starts_with("queued")
            || st.state.starts_with("running")
            || written.contains(&st.stage)
        {
            continue;
        }
        let Some(bytes) = st.log.as_ref().and_then(|l| eitri::fs::read(b, l).ok()) else {
            continue;
        };
        eitri::fs::create_dir_all(b, out)?;
        eitri::fs::write(b, out.join(format!("{}.log", st.stage)), bytes)?;
        written.push(st.stage.clone());
    }
    Ok(())
}

fn state_verdict(state: &str) -> Verdict {
    if state.starts_with("pass") {
        Verdict::Pass
    } else if state.starts_with("fail") {
        Verdict::Fail
    } else if state.starts_with("stopped") {
        Verdict::Stopped
    } else {
        Verdict::Infra
    }
}

/// A check's `summary.txt` and exit code from its state: one `STAGE rc=N` line per stage; 0 when every stage passed, 1
/// when one failed, 75 when one had no result.
pub fn summary_of(state: &CheckState) -> (String, i32) {
    let mut rows = vec![];
    let mut verdicts = vec![];
    // a stage that ended because what it needs (an artifact, a stage) failed: the shell's `setup rc=1`, then the stages
    // after it with no result
    if state.stages.iter().any(|s| {
        s.state.starts_with("infra: artifact ") || s.state.starts_with("infra: needed job ")
    }) {
        rows.push(("setup".to_string(), "1".to_string()));
    }
    for s in &state.stages {
        let v = state_verdict(&s.state);
        verdicts.push(v);
        rows.push((
            s.stage.clone(),
            check::rc_text(v, s.rc.as_deref().and_then(|r| r.parse().ok())),
        ));
    }
    // a check with a stage that never reported has no result, whatever the others say
    let code = if verdicts.contains(&Verdict::Infra) || verdicts.contains(&Verdict::Stopped) {
        check::exit_code(Verdict::Infra)
    } else {
        check::exit_code(check::worst(&verdicts))
    };
    (check::summary_lines(&rows), code)
}

/// The project file as `jobs pack show` prints it: every stage and artifact with the preset it resolved and whether the
/// user's overlay adds or replaces it.
pub fn pack_show(found: &leidangr::runners::jobpack::Found) -> String {
    use vordr::jobs::ImageSrc;
    let p = &found.pack;
    let mark = |name: &str| -> String {
        if found.from_overlay.contains(name) {
            if p.replaced.iter().any(|r| r == name) {
                "  [replaced by the overlay]".into()
            } else {
                "  [added by the overlay]".into()
            }
        } else if leidangr::runners::jobpack::overlay_entry(found, name) {
            "  [reads overlay files]".into()
        } else {
            String::new()
        }
    };
    let mut out = format!("project {}\n", p.project);
    if !p.toolchains.is_empty() {
        out.push_str("toolchains\n");
        for t in &p.toolchains {
            let src = match &t.image {
                ImageSrc::Ref(r) => r.clone(),
                ImageSrc::Artifact(a) => format!("image artifact {a}"),
            };
            out.push_str(&format!("  {}  {src}\n", t.name));
        }
    }
    if !p.artifacts.is_empty() {
        out.push_str("artifacts\n");
        for a in &p.artifacts {
            out.push_str(&format!(
                "  artifact {} ({}){}\n",
                a.name,
                a.kind.as_deref().unwrap_or("command"),
                mark(&a.name)
            ));
        }
    }
    out.push_str("stages\n");
    for s in &p.stages {
        out.push_str(&format!(
            "  stage {}  preset {}{}\n",
            s.name,
            s.preset.as_deref().unwrap_or("none"),
            mark(&s.name)
        ));
    }
    if !p.pipelines.is_empty() {
        out.push_str("pipelines\n");
        for pl in &p.pipelines {
            out.push_str(&format!("  {}: {}\n", pl.name, pl.stages.join(" ")));
        }
    }
    out
}

/// `jobs pack lint FILE`: one `file:line: reason` line per refusal, none when the file is clean.
pub fn pack_lint(text: &str, file: &str) -> Vec<String> {
    vordr::jobs::lint(text, file)
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// `git worktree remove` of PATH without `--force`: a worktree with changes (or untracked files) is refused with git's
/// words.
pub fn remove_worktree(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    let git = |dir: &Path, args: &[&OsString]| {
        stofn::proc::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output(b)
    };
    let abs = eitri::fs::canonicalize(b, path)
        .map_err(|e| villa::Error::not_found(format!("{}: {e}", path.display())))?;
    let common = git(
        &abs,
        &[
            &"rev-parse".into(),
            &"--path-format=absolute".into(),
            &"--git-common-dir".into(),
        ],
    )
    .map_err(|e| villa::Error::io(format!("git: {e}")))?;
    if !common.status.success() {
        return Err(villa::Error::invalid(format!(
            "{} is not a git worktree: {}",
            abs.display(),
            String::from_utf8_lossy(&common.stderr).trim()
        )));
    }
    let gitdir = String::from_utf8_lossy(&common.stdout).trim().to_string();
    let out = stofn::proc::Command::new("git")
        .arg(format!("--git-dir={gitdir}"))
        .args(["worktree", "remove"])
        .arg(&abs)
        .output(b)
        .map_err(|e| villa::Error::io(format!("git: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(villa::Error::refused(format!(
            "{}: {}",
            abs.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// A registered project as one line: its id (what features and allow-lists name), its name and its origin.
fn project_line(p: &Value) -> String {
    let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
    let origin = text("origin");
    format!(
        "{}  {}  {}",
        text("id"),
        text("name"),
        if origin.is_empty() {
            "(no origin)"
        } else {
            &origin
        }
    )
}

/// A followed check that ended without its result: the hub went away (or answered an error). The check is in the hub's
/// store, so what to run next is said: the same command, without `--fresh`, joins the stages that still run. The exit is
/// 75 (no result), never a verdict on the check.
fn fail_following(check: &str, e: villa::Error) -> i32 {
    if e.kind() == villa::Kind::Unavailable {
        annall::err_line(&format!(
            "ratatoskr jobs: the check {check} has no result here: {e}. Its jobs are in the hub's store: run `ratatoskr \
             jobs checks` to see where it stands, and the same `ratatoskr jobs check` command again, without --fresh, to \
             wait for it"
        ));
        return 75;
    }
    fail("the check", e)
}

fn say(line: &str) {
    annall::out_line(line);
}

/// The warning `jobs allow` prints when it adds a `net` entry that is a suffix of fewer than three labels.
fn allow_warning(class: &str, value: Option<&str>, on: bool) -> Option<String> {
    if class != "net" || !on {
        return None;
    }
    leidangr::runners::allow::Allow::net_warning(value?)
}

fn fail(what: &str, e: impl std::fmt::Display) -> i32 {
    annall::err_line(&format!("ratatoskr jobs: {what}: {e}"));
    1
}

/// The hub as a followed check needs it: the patient connection, or a test's fake.
trait CheckHub {
    /// METHOD with PARAMS, waited for as long as the hub is held alive.
    fn call(&mut self, method: &str, params: Value) -> villa::Result<Value>;
    /// The next change of the job store (or its resync), or POLL passing without one.
    fn changed(&mut self) -> villa::Result<()>;
}

impl CheckHub for Patient<'_> {
    fn call(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        Patient::call(self, method, params)
    }

    /// The wait is the hub's event, and POLL only bounds it for what time alone changes (a wait that has gone on for ten
    /// minutes).
    fn changed(&mut self) -> villa::Result<()> {
        self.event(POLL).map(drop)
    }
}

/// This connection follows the job store on the hub's change bus: from now on every commit to a job is an event on it
/// ([`CheckHub::changed`]). The first delivery is a resync to where the store is.
fn follow_jobs(hub: &mut dyn CheckHub) -> villa::Result<()> {
    hub.call(
        "bus/subscribe",
        json!({"cursors": [{"store": "jobs", "instance_id": "", "version": 0}]}),
    )
    .map(drop)
}

fn decode<T: serde::de::DeserializeOwned>(v: Value) -> villa::Result<T> {
    serde_json::from_value(v).map_err(|e| villa::Error::invalid(format!("the hub's answer: {e}")))
}

/// A check followed to its end: its stages' state printed as it changes, then `summary.txt` and the logs in OUT.
fn follow_check(
    b: &saman::Blocking,
    hub: &mut dyn CheckHub,
    started: &CheckStarted,
    tag: &str,
    out: &Path,
) -> villa::Result<i32> {
    let mut said: Vec<String> = vec![];
    // when each stage was first seen waiting, and the ones already told they waited ten minutes (once each)
    let mut waiting: Vec<(String, u64)> = vec![];
    let mut told: Vec<String> = vec![];
    // when each waiting job was last said, for the five-minute repeat
    let mut heard: Vec<(String, u64)> = vec![];
    // the stages whose logs are in OUT already
    let mut logs_written: Vec<String> = vec![];
    follow_jobs(hub)?;
    let state: CheckState = loop {
        let s: CheckState = decode(hub.call("jobs/check-state", json!({"check": started.check}))?)?;
        let now = eykt::clock::wall_secs() as u64;
        for st in &s.stages {
            if st.state.starts_with("queued") {
                if !waiting.iter().any(|(j, _)| j == &st.job) {
                    waiting.push((st.job.clone(), now));
                }
            } else {
                waiting.retain(|(j, _)| j != &st.job);
            }
        }
        let long: Vec<(String, u64)> = waiting
            .iter()
            .filter(|(j, _)| !told.contains(j))
            .map(|(j, since)| (j.clone(), *since))
            .collect();
        let rows: Vec<(String, u64, String)> = long
            .iter()
            .filter_map(|(j, since)| {
                s.stages
                    .iter()
                    .find(|st| &st.job == j)
                    .map(|st| (j.clone(), *since, st.state.clone()))
            })
            .collect();
        let mut ten_now: Vec<String> = vec![];
        for (j, since, why) in rows {
            if now.saturating_sub(since) >= leidangr::runners::checks::WAIT_NOTICE_S {
                say(&format!("job {j} has waited 10 min: {why}"));
                ten_now.push(j.clone());
                told.push(j);
            }
        }
        // a wait that goes on is said again every five minutes (the 10-minute notice above stands for its own poll)
        for st in &s.stages {
            let Some((_, since)) = waiting.iter().find(|(j, _)| j == &st.job) else {
                heard.retain(|(j, _)| j != &st.job);
                continue;
            };
            let last = heard
                .iter()
                .find(|(j, _)| j == &st.job)
                .map_or(*since, |(_, t)| *t);
            if now.saturating_sub(last) >= leidangr::runners::waits::REPEAT_S {
                if !ten_now.contains(&st.job) {
                    say(&format!(
                        "job {} still waits ({} min): {}",
                        st.job,
                        now.saturating_sub(*since) / 60,
                        st.state
                    ));
                }
                heard.retain(|(j, _)| j != &st.job);
                heard.push((st.job.clone(), now));
            }
        }
        for st in &s.stages {
            let line = format!("{}: {}", st.stage, st.state);
            if !said.contains(&line) {
                say(&line);
                said.push(line);
            }
        }
        write_ended_logs(b, &s, out, &mut logs_written)?;
        if s.done {
            break s;
        }
        hub.changed()?;
    };
    eitri::fs::create_dir_all(b, out)?;
    for st in &state.stages {
        if let Some(log) = &st.log
            && let Ok(bytes) = eitri::fs::read(b, log)
        {
            eitri::fs::write(b, out.join(format!("{}.log", st.stage)), bytes)?;
        }
    }
    let (summary, code) = summary_of(&state);
    eitri::fs::write(b, out.join("summary.txt"), &summary)?;
    annall::out_text(&summary);
    say(&format!("check {tag}: {}", out.display()));
    Ok(code)
}

fn retire(b: &saman::Blocking, names: &[String], cwd: &Path, hub: &mut Patient<'_>) -> i32 {
    let mut gone = vec![];
    let mut code = 0;
    for n in names {
        let path = cwd.join(n);
        match remove_worktree(b, &path) {
            Ok(()) => {
                say(&format!("removed {n}"));
                gone.push(absolute(cwd, Path::new(n)));
            }
            Err(e) => code = fail(n, e),
        }
    }
    if !gone.is_empty() {
        match hub.call("jobs/retire", json!({"paths": gone})) {
            Ok(v) => say(&format!(
                "released {} item(s) the hub held for them",
                v.get("released").and_then(Value::as_u64).unwrap_or(0)
            )),
            Err(e) => code = fail("the hub", e),
        }
    }
    code
}

/// `jobs`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: JobsCommand) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(e) => return fail("no working directory", e),
    };
    // these two read files here and need no hub
    match &cmd.sub {
        Sub::PackLint { file } => {
            let path = cwd.join(file);
            let text = match eitri::fs::read_to_string(b, &path) {
                Ok(t) => t,
                Err(e) => return fail(&path.display().to_string(), e),
            };
            let lines = pack_lint(&text, &file.to_string_lossy());
            for l in &lines {
                say(l);
            }
            return i32::from(!lines.is_empty());
        }
        Sub::PackShow { worktree, overlay } => {
            return pack_show_cmd(b, &cwd, worktree.as_deref(), overlay.as_deref(), cmd.json);
        }
        _ => {}
    }
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    // every wait on the hub is for as long as its watchdog holds it alive (the control socket's `health`), never a deadline
    let socket = runstav::paths::socket_path(b, env);
    let ctl = crate::control::client::ctl_of(&socket);
    let mut alive = || watchdog_holds(b, &ctl, SLICE);
    let connected = {
        let mut wait = Wait::While {
            slice: SLICE,
            alive: &mut alive,
        };
        Client::user_waiting(b, &socket, Duration::from_secs(5), &mut wait)
    };
    let mut hub = match connected {
        Ok(c) => Patient::new(c, SLICE, &mut alive),
        Err(e) => return fail("the hub", e),
    };
    if let Sub::Retire { names } = &cmd.sub {
        return retire(b, names, &cwd, &mut hub);
    }
    let Some((method, params)) = cmd.request(b, &cwd) else {
        return 2;
    };
    // a frame that refreshes until interrupted
    if let Sub::Status { once: false } = &cmd.sub
        && !cmd.json
    {
        if let Err(e) = follow_jobs(&mut hub) {
            return fail("the hub", e);
        }
        // a change of a job's test progress wakes the frame too (every running job)
        if let Err(e) = hub.call("jobs/tests/subscribe", json!({"ids": []})) {
            return fail("the hub", e);
        }
        loop {
            match hub
                .call(method, params.clone())
                .and_then(decode::<JobsStatus>)
            {
                Ok(s) => annall::out_text(&format!("\x1b[2J\x1b[H{}", render_status(&s))),
                Err(e) => return fail("the hub", e),
            }
            if let Err(e) = hub.changed() {
                return fail("the hub", e);
            }
        }
    }
    let answer = match hub.call(method, params) {
        Ok(a) => a,
        // `green` exits 2 when it could not ask (no hub, no answer): never read as green or as missing
        Err(e) => {
            let code = fail("the hub", e);
            return if matches!(cmd.sub, Sub::Green { .. }) {
                2
            } else {
                code
            };
        }
    };
    match &cmd.sub {
        Sub::Check { tag, wait, out, .. } if !cmd.json => {
            let started: CheckStarted = match decode(answer) {
                Ok(s) => s,
                Err(e) => return fail("the hub", e),
            };
            for s in &started.stages {
                match &s.note {
                    Some(n) => say(&format!("{}: job {} ({n})", s.stage, s.job)),
                    None => say(&format!("{}: job {}", s.stage, s.job)),
                }
            }
            say(&format!("check {} started", started.check));
            if !*wait {
                return 0;
            }
            let tag = tag.clone().unwrap_or_else(|| started.check.clone());
            let out = out
                .clone()
                .map(|o| cwd.join(o))
                .unwrap_or_else(|| cwd.join(".claude/tmp/check").join(&tag));
            match follow_check(b, &mut hub, &started, &tag, &out) {
                Ok(code) => code,
                Err(e) => fail_following(&started.check, e),
            }
        }
        _ if cmd.json => {
            say(&answer.to_string());
            0
        }
        Sub::Status { .. } => match decode::<JobsStatus>(answer) {
            Ok(s) => {
                annall::out_text(&render_status(&s));
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Checks { .. } => match decode::<runstav::methods::runners::Checks>(answer) {
            Ok(c) => {
                annall::out_text(&render_checks(&c));
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Why { id } => match decode::<Why>(answer) {
            Ok(w) => {
                annall::out_text(&render_why(&w));
                // a running job's tests, when its stage names a reader of them
                if let Ok(a) = hub
                    .call("jobs/tests", json!({"id": id}))
                    .and_then(decode::<runstav::methods::runners::TestsAnswer>)
                    && let Some(p) = a.progress
                {
                    annall::out_text(&render_tests(&p));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::History { .. } => match decode::<History>(answer) {
            Ok(h) if h.lines.is_empty() => {
                say("no runs of that name yet");
                0
            }
            Ok(h) => {
                for l in h.lines {
                    let mem = l
                        .mem_p95_mib
                        .map_or(String::new(), |m| format!(", p95 memory {m} MiB"));
                    let usual = l
                        .p50_minutes
                        .map_or(String::new(), |m| format!(", p50 {m:.1} min"));
                    say(&format!(
                        "{}: {} run(s), about {:.1} min{usual}{mem}",
                        l.machine, l.runs, l.minutes
                    ));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Peaks { .. } => match decode::<Peaks>(answer) {
            Ok(p) if p.lines.is_empty() => {
                say("no peaks recorded");
                0
            }
            Ok(p) => {
                for l in p.lines {
                    say(&format!(
                        "{:>7} MiB  {}  {}  ({})",
                        l.peak_mib, l.comm, l.unit, l.job
                    ));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::PinAdd { .. } | Sub::PinRm { .. } | Sub::PinList => match decode::<Pins>(answer) {
            Ok(p) if p.pins.is_empty() => {
                say("no pins");
                0
            }
            Ok(p) => {
                for x in p.pins {
                    say(&x);
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Artifacts { .. } => match decode::<Artifacts>(answer) {
            Ok(a) if a.artifacts.is_empty() => {
                say("no artifacts");
                0
            }
            Ok(a) => {
                for x in a.artifacts {
                    say(&format!(
                        "{}  {}  {}  {:.1} MiB  {}  last used {}{}",
                        &x.key[..x.key.len().min(12)],
                        x.kind,
                        x.name,
                        x.bytes as f64 / (1 << 20) as f64,
                        if x.holder.is_empty() {
                            "building"
                        } else {
                            &x.holder
                        },
                        x.last_use,
                        if x.pinned { "  pinned" } else { "" }
                    ));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Green { .. } => match decode::<GreenAnswer>(answer) {
            Ok(g) => {
                let green = Green {
                    missing: g.missing.into_iter().map(|m| (m.stage, m.unit)).collect(),
                };
                annall::out_text(&green::lines(&green));
                green::exit_code(&Ok(green))
            }
            Err(e) => {
                fail("the hub", e);
                2
            }
        },
        Sub::ProjectAdd { .. } => {
            say(&project_line(&answer));
            0
        }
        Sub::ProjectList => {
            let list = answer["projects"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                say("no projects registered");
            }
            for p in &list {
                say(&project_line(p));
            }
            0
        }
        Sub::ProjectRemove { id } => {
            say(&format!("project {id} removed"));
            0
        }
        Sub::Allow {
            class, value, on, ..
        } => {
            if let Some(w) = allow_warning(class, value.as_deref(), *on) {
                annall::err_line(&w);
            }
            for old in answer["replaced"].as_array().into_iter().flatten() {
                if let Some(old) = old.as_str() {
                    annall::err_line(&format!("replaces {old}"));
                }
            }
            let values = answer["values"].as_array().cloned().unwrap_or_default();
            if values.is_empty() {
                say(&format!("nothing is allowed in {class}"));
            }
            for v in values.iter().filter_map(Value::as_str) {
                say(v);
            }
            0
        }
        Sub::RecordsPrune => match decode::<RecordsPruned>(answer) {
            Ok(r) => {
                say(&format!("{} pass record(s) pruned", r.pruned));
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Log { id, follow } => log_flow(&mut hub, id, *follow, &answer),
        Sub::Stop { id } => {
            say(&format!("stopped {id}"));
            0
        }
        Sub::Run { .. } => {
            say(answer
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("started"));
            0
        }
        _ => 0,
    }
}

/// `jobs log J`: the end of the log; with `-f` its lines as they come, until the job ends.
fn log_flow(hub: &mut Patient<'_>, id: &str, follow: bool, tail: &Value) -> i32 {
    let print = |v: &Value| {
        for l in v
            .get("lines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(s) = l.as_str() {
                say(s);
            }
        }
    };
    if !follow {
        print(tail);
        return 0;
    }
    // the hub pushes the log (`exec/log/subscribe`): no polling, each byte printed once
    match crate::jobs_log::follow(&mut crate::jobs_log::Wire::new(hub), id, &mut |s| {
        annall::out_text(s)
    }) {
        Ok(code) => code,
        Err(e) => fail("the hub", e),
    }
}

fn pack_show_cmd(
    b2: &saman::Blocking,
    cwd: &Path,
    worktree: Option<&Path>,
    overlay: Option<&Path>,
    json: bool,
) -> i32 {
    use leidangr::runners::jobpack::{self, Source};
    struct Files {
        tree: PathBuf,
        overlay: Option<PathBuf>,
    }
    impl Source for Files {
        fn tree(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            read_opt(b, &self.tree.join(vordr::jobs::FILE))
        }
        fn base(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            self.tree(b)
        }
        fn overlay(&self, b: &saman::Blocking) -> villa::Result<Option<String>> {
            match &self.overlay {
                Some(d) => read_opt(b, &d.join("jobs.toml")),
                None => Ok(None),
            }
        }
        fn presets(&self, _role: forseti::Role) -> villa::Result<Vec<(String, String)>> {
            Ok(Vec::new())
        }
    }
    fn read_opt(b: &saman::Blocking, p: &Path) -> villa::Result<Option<String>> {
        match eitri::fs::read_to_string(b, p) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    let src = Files {
        tree: cwd.join(worktree.unwrap_or(Path::new("."))),
        overlay: overlay.map(|o| cwd.join(o)),
    };
    match jobpack::discover(b2, forseti::Role::Author, &src) {
        Ok(Some(found)) if json => {
            let names =
                |l: &[vordr::jobs::Entry]| l.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
            say(&json!({
                "project": found.pack.project,
                "stages": names(&found.pack.stages),
                "artifacts": names(&found.pack.artifacts),
                "overlay": found.from_overlay,
                "replaced": found.pack.replaced,
            })
            .to_string());
            0
        }
        Ok(Some(found)) => {
            annall::out_text(&pack_show(&found));
            0
        }
        Ok(None) => fail("pack show", "the folder has no .drgnx/jobs.toml"),
        Err(e) => fail("pack show", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::exec::{ExecKind, ExecRow, ExecStatus};
    use runstav::methods::runners::{MachineLine, StageState, WhyStep};

    fn p(args: &[&str]) -> villa::Result<JobsCommand> {
        parse(args.iter().map(OsString::from))
    }

    fn row(id: &str, status: ExecStatus, machine: Option<&str>, waiting: Option<&str>) -> ExecRow {
        ExecRow {
            id: id.into(),
            session: None,
            task: None,
            kind: ExecKind::Container,
            argv: vec!["true".into()],
            cwd: "/w".into(),
            image: None,
            name: Some(format!("stage-{id}")),
            status,
            started: 0.0,
            ended: None,
            timebox_s: None,
            unit: None,
            summary: None,
            machine: machine.map(String::from),
            attempt: None,
            waiting: waiting.map(String::from),
            priority: Some(3),
            placed_why: None,
            end_reason: None,
            artifact: None,
            unreachable: None,
            tests: None,
            quiet_since: None,
            cache: None,
        }
    }

    fn machine(name: &str, island: Option<&str>) -> MachineLine {
        MachineLine {
            name: name.into(),
            free_mib: 12288,
            reserved_mib: 2048,
            running: 1,
            psi: Some((1.0, 12.0, 3.0)),
            island: island.map(String::from),
            disk: vec![("job-folder".into(), 3 << 30), ("cache".into(), 5 << 29)],
            notes: vec![],
            degraded: None,
            jobs_off: false,
        }
    }

    /// The jobs store's place, as `jobs/status` gives it.
    fn at() -> straumr::Cursor {
        straumr::Cursor::start(straumr::StoreId::from("jobs"))
    }

    /// [D] pure
    #[test]
    fn the_empty_frame_says_no_jobs_and_shows_the_machines() {
        let s = JobsStatus {
            jobs: vec![],
            machines: vec![machine("local", None)],
            waiters: vec![],
            at: at(),
        };
        assert_eq!(
            render_status(&s),
            "no jobs\n\
             machines\n  \
             local: free 12288 MiB, reserved 2048 MiB, 1 running, pressure mem 1 cpu 12 io 3 %, island free, \
             disk job-folder 3.0 GiB, cache 2.5 GiB\n"
        );
    }

    /// [D] pure
    #[test]
    fn a_machine_whose_jobs_are_switched_off_says_so() {
        let mut m = machine("local", None);
        m.jobs_off = true;
        let s = JobsStatus {
            jobs: vec![],
            machines: vec![m],
            waiters: vec![],
            at: at(),
        };
        let text = render_status(&s);
        assert!(
            text.contains("1 running, pressure mem 1 cpu 12 io 3 %, island free, disk job-folder 3.0 GiB, cache 2.5 GiB, jobs off\n"),
            "{text}"
        );
    }

    /// [D] pure
    #[test]
    fn a_frame_shows_what_each_waiting_job_waits_for() {
        let s = JobsStatus {
            jobs: vec![
                row("j1", ExecStatus::Running, Some("r1"), None),
                row("j2", ExecStatus::Queued, None, Some("waits for job j1")),
                row(
                    "j3",
                    ExecStatus::Queued,
                    None,
                    Some("r1: needs 4096 MiB of memory; 512 MiB is free for jobs"),
                ),
                row(
                    "j4",
                    ExecStatus::Queued,
                    None,
                    Some("the timing island is busy"),
                ),
            ],
            machines: vec![machine("r1", Some("j9"))],
            waiters: vec![],
            at: at(),
        };
        assert_eq!(
            render_status(&s),
            "jobs\n  \
             j1  running  stage-j1  on r1\n  \
             j2  waiting  stage-j2  waits for job j1\n  \
             j3  waiting  stage-j3  r1: needs 4096 MiB of memory; 512 MiB is free for jobs\n  \
             j4  waiting  stage-j4  the timing island is busy\n\
             machines\n  \
             r1: free 12288 MiB, reserved 2048 MiB, 1 running, pressure mem 1 cpu 12 io 3 %, island held by j9, \
             disk job-folder 3.0 GiB, cache 2.5 GiB\n"
        );
    }

    /// [D] pure (Task 33, golden): a waiter's place line, and a machine's btrfs line with its alarm.
    #[test]
    fn a_frame_shows_each_waiters_place_and_the_btrfs_alarm() {
        use runstav::methods::runners::WaiterLine;
        let mut m = machine("desk", None);
        m.notes = vec![
            "btrfs: 2.5 GiB unallocated".into(),
            "ALARM: btrfs has under 4 GiB unallocated; io-heavy jobs wait for a balance".into(),
        ];
        let s = JobsStatus {
            jobs: vec![
                row("j2", ExecStatus::Queued, None, Some("needs 8000 MiB")),
                row("j3", ExecStatus::Queued, None, Some("needs 4000 MiB")),
            ],
            machines: vec![m],
            waiters: vec![
                WaiterLine {
                    job: "j2".into(),
                    place: 1,
                    total: 2,
                    head_need_mib: Some(8000),
                },
                WaiterLine {
                    job: "j3".into(),
                    place: 2,
                    total: 2,
                    head_need_mib: Some(8000),
                },
            ],
            at: at(),
        };
        assert_eq!(
            render_status(&s),
            "jobs\n  \
             j2  waiting  stage-j2  needs 8000 MiB\n      \
             1st of 2, oldest first\n  \
             j3  waiting  stage-j3  needs 4000 MiB\n      \
             2nd of 2, oldest first; the head needs 8000 MiB\n\
             machines\n  \
             desk: free 12288 MiB, reserved 2048 MiB, 1 running, pressure mem 1 cpu 12 io 3 %, island free, \
             disk job-folder 3.0 GiB, cache 2.5 GiB\n    \
             btrfs: 2.5 GiB unallocated\n    \
             ALARM: btrfs has under 4 GiB unallocated; io-heavy jobs wait for a balance\n"
        );
    }

    /// [D] pure
    #[test]
    fn why_lines_indent_each_step_and_say_the_time() {
        let w = Why {
            steps: vec![
                WhyStep {
                    job: "c".into(),
                    text: "waits for job b".into(),
                    eta_s: Some(90),
                },
                WhyStep {
                    job: "b".into(),
                    text: "joined job a (started by you at 13:46 UTC)".into(),
                    eta_s: None,
                },
            ],
            end: None,
            quiet_since: None,
        };
        assert_eq!(
            render_why(&w),
            "c: waits for job b (about 2 min)\n  b: joined job a (started by you at 13:46 UTC)\n"
        );
        assert_eq!(
            render_why(&Why {
                steps: vec![],
                end: None,
                quiet_since: None,
            }),
            "no such job, or it has ended\n"
        );
    }

    /// [D] pure (D1): an ended job's reason and the last lines of its log, never "no such job".
    #[test]
    fn render_why_prints_an_ended_jobs_reason_and_tail() {
        use runstav::methods::runners::{EndReason, JobEnd};
        let w = Why {
            steps: vec![],
            end: Some(JobEnd {
                reason: EndReason::FetchFailed {
                    hosts: vec!["github.com:443".into()],
                    step: 1,
                    steps: 1,
                    exit: Some(6),
                },
                at: 100,
                log_tail: vec!["curl: (6) could not resolve host".into()],
                cache: None,
            }),
            quiet_since: None,
        };
        let text = render_why(&w);
        assert!(
            text.contains("ended red: fetch failed (step 1 of 1, exit 6; hosts github.com:443)"),
            "{text}"
        );
        assert!(text.contains("curl: (6) could not resolve host"), "{text}");
        assert!(!text.contains("no such job"), "{text}");
        assert!(!text.contains("compiler cache"), "{text}");
    }

    /// [D] pure (D7): `jobs why` of a stage that ended names what its compiler cache did, with the rate in percent.
    #[test]
    fn why_prints_the_cache_hits_of_an_ended_stage() {
        use runstav::methods::runners::{CacheHits, EndReason, JobEnd};
        let w = Why {
            steps: vec![],
            end: Some(JobEnd {
                reason: EndReason::Passed,
                at: 100,
                log_tail: vec![],
                cache: Some(CacheHits {
                    hits: 812,
                    misses: 40,
                    rate_pct: 95,
                }),
            }),
            quiet_since: None,
        };
        let text = render_why(&w);
        assert!(
            text.contains("compiler cache: 812 hits, 40 misses (95%)"),
            "{text}"
        );
    }

    /// [D] pure (D8): `jobs checks` asks for the list (`--limit N` bounds the ended ones) and prints one row per check:
    /// who asked, its stages with their words, the percent of a running stage, and `*` on the critical path.
    #[test]
    fn jobs_checks_prints_one_row_per_check() {
        saman::entry(|b| {
            use runstav::methods::runners::{CheckLine, Checks, StageCell, StageWord};
            let cwd = Path::new("/w");
            assert_eq!(
                p(&["checks"]).unwrap().request(b, cwd),
                Some(("jobs/checks", json!({})))
            );
            assert_eq!(
                p(&["checks", "--limit", "5"]).unwrap().request(b, cwd),
                Some(("jobs/checks", json!({"limit": 5})))
            );
            assert!(p(&["checks", "--limit", "many"]).is_err());
            assert!(p(&["checks", "extra"]).is_err());
            let cell = |stage: &str, word, percent, secs, critical| StageCell {
                stage: stage.into(),
                job: Some(format!("j-{stage}")),
                word,
                percent,
                secs,
                critical,
            };
            let line = |check: &str, ended, stages| CheckLine {
                check: check.into(),
                submitter: "s7".into(),
                project: "p".into(),
                started: 100,
                ended,
                stages,
            };
            let c = Checks {
                at: at(),
                checks: vec![
                    line(
                        "c2",
                        None,
                        vec![
                            cell("build", StageWord::Pass, None, Some(60), true),
                            cell("nextest", StageWord::Running, Some(25), Some(30), true),
                            cell("fmt", StageWord::Cached, None, None, false),
                        ],
                    ),
                    line(
                        "c1",
                        Some(160),
                        vec![cell("fmt", StageWord::RedInfra, None, Some(3), false)],
                    ),
                ],
            };
            let text = render_checks(&c);
            assert_eq!(text.lines().count(), 2, "one row per check: {text}");
            let first = text.lines().next().unwrap();
            assert!(first.contains("c2") && first.contains("s7"), "{first}");
            assert!(first.contains("nextest running 25% 30s *"), "{first}");
            assert!(first.contains("build pass 60s *"), "{first}");
            assert!(first.contains("fmt cached"), "{first}");
            assert!(!first.contains("fmt cached *"), "{first}");
            let second = text.lines().nth(1).unwrap();
            assert!(second.contains("fmt red-infra 3s"), "{second}");
            assert_eq!(
                render_checks(&Checks {
                    at: at(),
                    checks: vec![]
                }),
                "no checks\n"
            );
        })
        .unwrap();
    }

    /// [D] pure (D2): a job whose runner is not heard is marked, with since when.
    #[test]
    fn the_frame_marks_an_unreachable_runners_job() {
        use runstav::methods::exec::Unreachable;
        let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
        r.unreachable = Some(Unreachable {
            runner: "r1".into(),
            since: 3600,
        });
        let s = JobsStatus {
            jobs: vec![r],
            machines: vec![],
            waiters: vec![],
            at: at(),
        };
        let text = render_status(&s);
        assert!(text.contains("runner unreachable since"), "{text}");
    }

    /// [D] pure (D4): a running job with test counts shows them in its frame line.
    #[test]
    fn the_frame_shows_test_progress() {
        use runstav::methods::runners::TestCounts;
        let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
        r.tests = Some(TestCounts {
            ran: 120,
            total: Some(400),
            failed: 2,
            skipped: 1,
        });
        let s = JobsStatus {
            jobs: vec![r],
            machines: vec![],
            waiters: vec![],
            at: at(),
        };
        let text = render_status(&s);
        assert!(text.contains("120/400 tests, 2 failed"), "{text}");
    }

    /// [D] pure (D4): `jobs why` lists the running tests, with `slow` and `retry N`.
    #[test]
    fn why_lists_the_running_tests_with_slow_and_retry() {
        use runstav::methods::runners::{RunningTest, TestProgress};
        let p = TestProgress {
            ran: 5,
            total: Some(9),
            failed: 0,
            skipped: 0,
            running: vec![
                RunningTest {
                    name: "b t::slow_one".into(),
                    since_ms: 75_000,
                    slow: true,
                    retry: None,
                },
                RunningTest {
                    name: "b t::flaky".into(),
                    since_ms: 2_000,
                    slow: false,
                    retry: Some(2),
                },
            ],
        };
        let text = render_tests(&p);
        assert!(text.contains("5/9 tests"), "{text}");
        assert!(text.contains("b t::slow_one"), "{text}");
        let slow = text.lines().find(|l| l.contains("slow_one")).unwrap();
        assert!(slow.contains("slow"), "{slow}");
        let flaky = text.lines().find(|l| l.contains("flaky")).unwrap();
        assert!(flaky.contains("retry 2"), "{flaky}");
        assert!(!flaky.contains("slow"), "{flaky}");
    }

    /// [D] pure (D5): a quiet job's line says since when it was quiet, and `jobs why` says the same.
    #[test]
    fn the_frame_shows_quiet_minutes() {
        let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
        r.quiet_since = Some(3600);
        let s = JobsStatus {
            jobs: vec![r],
            machines: vec![],
            waiters: vec![],
            at: at(),
        };
        let text = render_status(&s);
        assert!(text.contains("quiet since 01:00Z"), "{text}");
        let w = Why {
            steps: vec![WhyStep {
                job: "j1".into(),
                text: "runs on r1".into(),
                eta_s: None,
            }],
            end: None,
            quiet_since: Some(3600),
        };
        let text = render_why(&w);
        assert!(text.contains("quiet since 01:00Z"), "{text}");
    }

    fn state(stages: &[(&str, &str, Option<&str>)]) -> CheckState {
        CheckState {
            check: "c1".into(),
            done: true,
            stages: stages
                .iter()
                .map(|(s, st, rc)| StageState {
                    stage: (*s).into(),
                    job: format!("j-{s}"),
                    state: (*st).into(),
                    rc: rc.map(String::from),
                    log: None,
                })
                .collect(),
            ended: None,
        }
    }

    /// [D] (the org hub's step 9: the rust build was red in 27 s while the lint waited, and `--out` stayed empty) a stage's
    /// log reaches OUT once the stage ends, before the check does; a stage still queued or running has none yet
    #[test]
    fn a_red_stages_log_is_in_out_while_the_check_goes_on() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("build-log");
            eitri::fs::write(b, &log, "error: failed to write /work/Cargo.lock\n").unwrap();
            let mut s = state(&[("build", "fail", Some("101")), ("lint", "queued", None)]);
            s.done = false;
            s.stages[0].log = Some(log.display().to_string());
            s.stages[1].log = Some(log.display().to_string());
            let out = d.path().join("out");
            let mut written = vec![];
            write_ended_logs(b, &s, &out, &mut written).unwrap();
            let got = eitri::fs::read_to_string(b, out.join("build.log")).unwrap_or_default();
            assert!(got.contains("Cargo.lock"), "the red stage's log: {got:?}");
            assert!(
                !eitri::fs::present(b, out.join("lint.log")),
                "a queued stage has no log yet"
            );
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn the_summary_is_stage_rc_lines_and_the_exit_follows_the_worst() {
        let (text, code) = summary_of(&state(&[
            ("fmt", "pass", Some("0")),
            ("clippy", "pass", Some("0")),
        ]));
        assert_eq!((text.as_str(), code), ("fmt rc=0\nclippy rc=0\n", 0));
        let (text, code) = summary_of(&state(&[
            ("fmt", "pass", Some("0")),
            ("nextest", "fail", Some("100")),
        ]));
        assert_eq!((text.as_str(), code), ("fmt rc=0\nnextest rc=100\n", 1));
        // a stage that never reported is no-result, and the check's exit is 75, not 1
        let (text, code) = summary_of(&state(&[
            ("build", "infra: disk", None),
            ("nextest", "fail", Some("100")),
        ]));
        assert_eq!(
            (text.as_str(), code),
            ("build rc=no-result\nnextest rc=100\n", 75)
        );
    }

    /// A hub that answers `jobs/check-state` with each of STATES in turn (the last one for good) and says a change
    /// after each; after GONE_AFTER calls every call ends as unavailable (the hub went away).
    struct FakeHub {
        states: std::collections::VecDeque<CheckState>,
        gone_after: usize,
        calls: usize,
    }

    impl CheckHub for FakeHub {
        fn call(&mut self, method: &str, _: Value) -> villa::Result<Value> {
            self.calls += 1;
            if self.calls > self.gone_after {
                return Err(villa::Error::unavailable("the hub closed the connection"));
            }
            if method != "jobs/check-state" {
                return Ok(json!({}));
            }
            let s = if self.states.len() > 1 {
                self.states.pop_front().unwrap()
            } else {
                self.states[0].clone()
            };
            Ok(serde_json::to_value(s).unwrap())
        }

        fn changed(&mut self) -> villa::Result<()> {
            Ok(())
        }
    }

    fn started() -> CheckStarted {
        CheckStarted {
            check: "c1".into(),
            project: "p".into(),
            stages: vec![],
        }
    }

    /// [D] a check that takes many polls to end (longer than any deadline the old client had) ends with its own result:
    /// the exit is 0 when every stage passed and not 0 when one failed, however long it ran
    #[test]
    fn a_followed_check_ends_with_its_own_result_after_many_polls() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for (last, code) in [
                (state(&[("fmt", "pass", Some("0"))]), 0),
                (
                    state(&[("fmt", "pass", Some("0")), ("nextest", "fail", Some("100"))]),
                    1,
                ),
            ] {
                let mut running = state(&[("fmt", "queued: waits for artifact", None)]);
                running.done = false;
                let mut states: std::collections::VecDeque<CheckState> =
                    std::iter::repeat_n(running, 50).collect();
                states.push_back(last);
                let mut hub = FakeHub {
                    states,
                    gone_after: usize::MAX,
                    calls: 0,
                };
                let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
                assert_eq!(got.unwrap(), code);
            }
        })
        .unwrap();
    }

    /// [D] a hub that goes away while the check runs ends the follow as unavailable (never as a result), and the exit is
    /// 75 with the command that follows
    #[test]
    fn a_followed_check_ends_as_unavailable_when_the_hub_goes_away() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut running = state(&[("fmt", "running on desktop", None)]);
            running.done = false;
            let mut hub = FakeHub {
                states: [running].into(),
                gone_after: 4,
                calls: 0,
            };
            let e = follow_check(b, &mut hub, &started(), "t", &d.path().join("out")).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
            assert_eq!(fail_following("c1", e), 75);
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn an_infra_stage_is_never_printed_as_a_red_code() {
        // even when the hub sent a code with it
        let (text, _) = summary_of(&state(&[("build", "infra: stuck", Some("1"))]));
        assert_eq!(text, "build rc=no-result\n");
    }

    /// [D] pure
    #[test]
    fn bad_args_exit_2() {
        for bad in [
            &["frobnicate"][..],
            &["why"],
            &["why", "a", "b"],
            &["check"],
            &["check", "/w", "--role", "root"],
            &["check", "/w", "--wait", "--detach"],
            &["run"],
            &["run", "--mem", "x", "--", "true"],
            &["run", "--image", "i"],
            &["pin"],
            &["pin", "add"],
            &["pin", "frob", "x"],
            &["pack"],
            &["pack", "show", "a", "b"],
            &["pack", "lint"],
            &["retire"],
            &["artifacts", "--kind"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }

    /// [D] pure: a worktree folder and a commit are both asked of the hub; a commit is frozen from the repository
    /// directly, with no worktree made
    #[test]
    fn a_commit_is_asked_without_a_worktree() {
        saman::entry(|b| {
            let cwd = Path::new("/w");
            let sha = "0123456789abcdef0123456789abcdef01234567";
            let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
            // a commit (hex, and no such folder under the working directory)
            assert_eq!(
                m(&["green", sha]),
                Some(("jobs/green", json!({"commit": sha})))
            );
            // a folder, relative to the working directory
            assert_eq!(
                m(&["green", "wt"]),
                Some(("jobs/green", json!({"worktree": "/w/wt"})))
            );
            // --run and --tag ride along
            assert_eq!(
                m(&["green", "wt", "--run", "--tag", "g1"]),
                Some((
                    "jobs/green",
                    json!({"worktree": "/w/wt", "run": true, "tag": "g1"})
                ))
            );
            // --role author asks the author's passes; the gate's is the default and is not sent
            assert_eq!(
                m(&["green", "wt", "--role", "author"]),
                Some(("jobs/green", json!({"worktree": "/w/wt", "role": "author"})))
            );
            assert_eq!(
                m(&["green", "wt", "--role", "gate"]),
                Some(("jobs/green", json!({"worktree": "/w/wt"})))
            );
            assert!(p(&["green", "wt", "--role", "x"]).is_err());
            assert!(p(&["green"]).is_err());
            assert!(p(&["green", "a", "b"]).is_err());
            assert!(p(&["green", "wt", "--wat"]).is_err());
        })
        .unwrap();
    }

    /// [D] pure
    #[test]
    fn check_takes_stage_words_tag_and_flags() {
        saman::entry(|b| {
        let c = p(&[
            "check",
            "wt",
            "tag=ra2",
            "fmt",
            "nextest=a,b",
            "--fresh",
            "--out",
            "o",
            "--detach",
        ])
        .unwrap();
        assert_eq!(
            c.sub,
            Sub::Check {
                worktree: "wt".into(),
                tag: Some("ra2".into()),
                stages: vec!["fmt".into(), "nextest=a,b".into()],
                wait: false,
                out: Some("o".into()),
                fresh: true,
                role: CheckRole::Author,
                image: None,
            }
        );
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "jobs/check");
        assert_eq!(
            params,
            json!({"worktree": "/w/wt", "stages": ["fmt", "nextest=a,b"], "tag": "ra2", "fresh": true})
        );
        // waiting is the default; a gate is asked for by name
        let g = p(&["check", "/abs", "quick", "--role", "gate"]).unwrap();
        assert!(matches!(
            &g.sub,
            Sub::Check {
                wait: true,
                role: CheckRole::Gate,
                ..
            }
        ));
        assert_eq!(
            g.request(b, Path::new("/w")).unwrap().1,
            json!({"worktree": "/abs", "stages": ["quick"], "role": "gate"})
        );
    }).unwrap();
    }

    /// [D] pure
    #[test]
    fn run_is_a_container_job_capped_by_mem() {
        saman::entry(|b| {
        let c = p(&[
            "run",
            "--machine",
            "r1",
            "--mem",
            "2048",
            "--feature",
            "ptrace",
            "--feature",
            "x",
            "--image",
            "ci",
            "--",
            "make",
            "-j4",
        ])
        .unwrap();
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "exec/start");
        assert_eq!(
            params,
            json!({
                "argv": ["make", "-j4"], "cwd": "/w", "kind": "container", "image": "ci", "machine": "r1",
                "mem_mib": 2048, "features": ["ptrace", "x"], "heavy": true
            })
        );
        let light = p(&["run", "--light", "--image", "ci", "--", "true"]).unwrap();
        let (_, params) = light.request(b, Path::new("/w")).unwrap();
        assert_eq!(params["heavy"], json!(false));
        assert!(
            params.get("memory_max").is_none()
                && params.get("mem_mib").is_none()
                && params.get("machine").is_none()
        );
    }).unwrap();
    }

    /// [D] pure (Task 31): `--wall MIN` is the job's time box in seconds
    #[test]
    fn run_wall_is_the_time_box() {
        saman::entry(|b| {
            let c = p(&["run", "--image", "ci", "--wall", "90", "--", "true"]).unwrap();
            let (_, params) = c.request(b, Path::new("/w")).unwrap();
            assert_eq!(params["timebox_s"], json!(5400));
            assert!(p(&["run", "--image", "ci", "--wall", "x", "--", "true"]).is_err());
            assert!(p(&["run", "--image", "ci", "--wall", "0", "--", "true"]).is_err());
            let none = p(&["run", "--image", "ci", "--", "true"]).unwrap();
            assert!(
                none.request(b, Path::new("/w"))
                    .unwrap()
                    .1
                    .get("timebox_s")
                    .is_none()
            );
        })
        .unwrap();
    }

    /// [D] pure (Task 31): the shim's words are the CLI's: `full=1` is `--fresh`, `image=X` is `--image X`, `tag=T`
    /// stays, and the stage words ride along
    #[test]
    fn the_shims_words_map_to_flags() {
        saman::entry(|b| {
        let c = p(&[
            "check",
            "wt",
            "tag=t1",
            "full=1",
            "image=ci-x",
            "fmt",
            "clippy",
        ])
        .unwrap();
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "jobs/check");
        assert_eq!(
            params,
            json!({
                "worktree": "/w/wt", "stages": ["fmt", "clippy"], "tag": "t1", "fresh": true, "image": "ci-x"
            })
        );
        // the option form is the same
        let o = p(&["check", "wt", "--image", "ci-x", "--fresh", "fmt"]).unwrap();
        assert_eq!(
            o.request(b, Path::new("/w")).unwrap().1,
            json!({"worktree": "/w/wt", "stages": ["fmt"], "fresh": true, "image": "ci-x"})
        );
        // `full=0` is not a fresh run, and a word that is not 0 or 1 is refused
        let z = p(&["check", "wt", "full=0", "fmt"]).unwrap();
        assert!(z.request(b, Path::new("/w")).unwrap().1.get("fresh").is_none());
        assert!(p(&["check", "wt", "full=2", "fmt"]).is_err());
        assert!(p(&["check", "wt", "image=", "fmt"]).is_err());
    }).unwrap();
    }

    /// [D] pure (Task 31): no stage word is the project's default pipeline, which the hub expands
    #[test]
    fn check_with_no_words_is_the_default_pipeline() {
        saman::entry(|b| {
            let c = p(&["check", "wt", "tag=t"]).unwrap();
            let (_, params) = c.request(b, Path::new("/w")).unwrap();
            assert_eq!(params["stages"], json!([]));
            assert_eq!(params["tag"], json!("t"));
            assert!(p(&["check"]).is_err(), "a worktree is still needed");
        })
        .unwrap();
    }

    /// [D] pure (Task 31): `prune` alone prunes the records, and `wincheck` runs alone
    #[test]
    fn prune_and_wincheck_run_alone() {
        let prune = p(&["check", "wt", "prune"]).unwrap();
        assert_eq!(prune.sub, Sub::RecordsPrune);
        assert!(p(&["check", "wt", "prune", "fmt"]).is_err());
        assert!(p(&["check", "wt", "wincheck", "fmt"]).is_err());
        // wincheck alone is a stage like any other
        let w = p(&["check", "wt", "wincheck"]).unwrap();
        assert!(matches!(&w.sub, Sub::Check { stages, .. } if stages == &["wincheck".to_string()]));
    }

    /// [D] pure
    #[test]
    fn every_other_subcommand_maps_to_its_method() {
        saman::entry(|b| {
            let cwd = Path::new("/w");
            let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
            assert_eq!(m(&[]), Some(("jobs/status", json!({}))));
            assert_eq!(m(&["--once"]), Some(("jobs/status", json!({}))));
            assert_eq!(m(&["why", "j1"]), Some(("jobs/why", json!({"id": "j1"}))));
            assert_eq!(m(&["stop", "j1"]), Some(("exec/stop", json!({"id": "j1"}))));
            assert_eq!(
                m(&["log", "j1"]),
                Some(("exec/log", json!({"id": "j1", "tail_bytes": 65536})))
            );
            assert_eq!(
                m(&["history", "unit"]),
                Some(("jobs/history", json!({"job": "unit"})))
            );
            assert_eq!(
                m(&["--history", "unit"]),
                Some(("jobs/history", json!({"job": "unit"})))
            );
            assert_eq!(
                m(&["peaks", "j1", "--top", "5", "--over", "3G"]),
                Some((
                    "jobs/peaks",
                    json!({"job": "j1", "top": 5, "over_mib": 3072})
                ))
            );
            assert_eq!(m(&["peaks"]), Some(("jobs/peaks", json!({}))));
            assert!(p(&["peaks", "--over", "lots"]).is_err());
            assert_eq!(
                m(&["pin", "add", "k1"]),
                Some(("jobs/pin", json!({"id": "k1", "on": true})))
            );
            assert_eq!(
                m(&["pin", "rm", "k1"]),
                Some(("jobs/pin", json!({"id": "k1", "on": false})))
            );
            assert_eq!(m(&["pin", "list"]), Some(("jobs/pin", json!({}))));
            assert_eq!(m(&["artifacts"]), Some(("jobs/artifacts", json!({}))));
            assert_eq!(
                m(&["artifacts", "--kind", "image"]),
                Some(("jobs/artifacts", json!({"kind": "image"})))
            );
            // these work here, not by one hub call
            assert_eq!(m(&["pack", "show"]), None);
            assert_eq!(m(&["pack", "lint", "f.toml"]), None);
        })
        .unwrap();
    }

    /// [D] pure: `jobs allow` warns when it adds a `net` suffix of fewer than three labels, and for nothing else
    #[test]
    fn allow_warns_for_a_short_net_suffix_only() {
        assert!(allow_warning("net", Some("*.hf.co:443"), true).is_some());
        assert_eq!(allow_warning("net", Some("*.cdn.hf.co:443"), true), None);
        assert_eq!(allow_warning("net", Some("hf.co:443"), true), None);
        assert_eq!(allow_warning("net", Some("*.hf.co:443"), false), None);
        assert_eq!(allow_warning("host", Some("*.hf.co:443"), true), None);
        assert_eq!(allow_warning("net", None, true), None);
    }

    /// [D] pure (Task 23): the commands that register a project and allow what its jobs may pull or run, which the
    /// user must run by hand (the hub's methods `jobs/project-add`, `jobs/project-list` and `jobs/allow`)
    #[test]
    fn a_project_is_added_listed_and_its_allow_list_changed() {
        saman::entry(|b| {
        let cwd = Path::new("/w");
        let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
        assert_eq!(
            m(&["project", "add", "drgnx"]),
            Some(("jobs/project-add", json!({"path": "/w/drgnx"})))
        );
        assert_eq!(
            m(&["project", "add", "/r/x", "--name", "drgnx"]),
            Some(("jobs/project-add", json!({"path": "/r/x", "name": "drgnx"})))
        );
        assert_eq!(
            m(&["project", "list"]),
            Some(("jobs/project-list", json!({})))
        );
        assert_eq!(
            m(&["project", "remove", "p1"]),
            Some(("jobs/project-remove", json!({"id": "p1"})))
        );
        assert_eq!(
            m(&["allow", "p1", "image", "r/i@sha256:ab"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "image", "value": "r/i@sha256:ab", "on": true})
            ))
        );
        assert_eq!(
            m(&["allow", "p1", "image", "r/i@sha256:ab", "--rm"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "image", "value": "r/i@sha256:ab", "on": false})
            ))
        );
        // no value: the list is read
        assert_eq!(
            m(&["allow", "p1", "host"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "host", "on": true})
            ))
        );
        for bad in [
            &["project"][..],
            &["project", "add"],
            &["project", "add", "a", "b"],
            &["project", "list", "x"],
            &["project", "drop"],
            &["project", "remove"],
            &["allow", "p1"],
            &["allow", "p1", "image", "a", "b"],
            &["allow", "p1", "image", "--rm"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }).unwrap();
    }

    /// [D] pure
    #[test]
    fn follow_and_json_are_flags() {
        assert!(matches!(
            p(&["log", "j1", "-f"]).unwrap().sub,
            Sub::Log { follow: true, .. }
        ));
        assert!(p(&["why", "j1", "--json"]).unwrap().json);
    }

    const PACK: &str = r#"jobs = 1
project = "hello"

[[stage]]
name = "lint"
run = ["true"]
host = true
"#;

    /// [D] pure
    #[test]
    fn pack_lint_prints_file_and_line() {
        assert!(pack_lint(PACK, ".drgnx/jobs.toml").is_empty());
        let bad = PACK.replace("run = [\"true\"]", "run = [\"true\"]\nbogus = 1");
        let lines = pack_lint(&bad, ".drgnx/jobs.toml");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(".drgnx/jobs.toml:") && lines[0].contains("bogus"),
            "{}",
            lines[0]
        );
        // the line is the key's own
        assert!(lines[0].starts_with(".drgnx/jobs.toml:7:"), "{}", lines[0]);
    }

    /// [D] pure
    #[test]
    fn pack_show_marks_overlay_replacements() {
        saman::entry(|b2| {
            use forseti::Role;
            use leidangr::runners::jobpack::{self, Source};
            struct S(&'static str, &'static str);
            impl Source for S {
                fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                    Ok(Some(self.0.into()))
                }
                fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                    Ok(Some(self.0.into()))
                }
                fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                    Ok(Some(self.1.into()))
                }
                fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
                    Ok(vec![])
                }
            }
            let overlay = r#"jobs = 1
project = "hello"

[[stage]]
name = "lint"
run = ["true", "--strict"]
host = true

[[stage]]
name = "island"
run = ["true"]
host = true
lane = "timing"
"#;
            let found = jobpack::discover(b2, Role::Author, &S(PACK, overlay))
                .unwrap()
                .unwrap();
            let text = pack_show(&found);
            let line = |name: &str| {
                text.lines()
                    .find(|l| l.contains(name))
                    .unwrap_or_default()
                    .to_string()
            };
            assert!(
                line("stage lint").contains("replaced by the overlay"),
                "{text}"
            );
            assert!(
                line("stage island").contains("added by the overlay"),
                "{text}"
            );
            assert!(text.contains("project hello"), "{text}");
            // an entry nobody touched is unmarked
            let plain = jobpack::discover(
                b2,
                Role::Author,
                &S(PACK, "jobs = 1\nproject = \"hello\"\n"),
            )
            .unwrap()
            .unwrap();
            assert!(
                !pack_show(&plain).contains("overlay"),
                "{}",
                pack_show(&plain)
            );
        })
        .unwrap();
    }

    fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
        let out = stofn::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output(b)
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// [D] pure (a temp repository)
    #[test]
    fn retire_refuses_a_dirty_worktree() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            eitri::fs::create_dir_all(b, &repo).unwrap();
            git(b, &repo, &["init", "-q", "-b", "main"]);
            eitri::fs::write(b, repo.join("a.txt"), "a").unwrap();
            git(b, &repo, &["add", "."]);
            git(b, &repo, &["commit", "-q", "-m", "one"]);
            let clean = dir.path().join("clean");
            let dirty = dir.path().join("dirty");
            git(
                b,
                &repo,
                &["worktree", "add", "-q", "-b", "c", clean.to_str().unwrap()],
            );
            git(
                b,
                &repo,
                &["worktree", "add", "-q", "-b", "d", dirty.to_str().unwrap()],
            );
            eitri::fs::write(b, dirty.join("new.txt"), "unsaved").unwrap();
            let e = remove_worktree(b, &dirty).unwrap_err().to_string();
            assert!(
                eitri::fs::present(b, dirty.join("new.txt")),
                "a dirty worktree is left alone: {e}"
            );
            assert!(
                e.contains("untracked") || e.contains("modified") || e.contains("changes"),
                "{e}"
            );
            remove_worktree(b, &clean).unwrap();
            assert!(!eitri::fs::present(b, &clean));
        })
        .unwrap();
    }
}
