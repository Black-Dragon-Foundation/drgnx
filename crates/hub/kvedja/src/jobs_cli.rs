//! `ratatoskr jobs …`: the runners' jobs from a terminal (docs/guide/jobs.md; `ratatoskr job` is the plan jobs'). A
//! client of the running hub, `ensure`d first: every subcommand is one or a few hub calls, so the rules are the hub's.
//!
//! - `jobs [--once] [--wide]`: the live jobs and each machine (role, mode, controller state, need, free for jobs,
//!   pressure, the island's holder, the disk); `--wide` adds the terms of free for jobs.
//! - `jobs reads J [--unit U]`: what a traced job's recording gave for each unit: a record, or why it has none.
//! - `jobs debug WORKTREE STAGE[=ROW] [--config NAME]`: a debug session whose program runs in a job of STAGE.
//! - `jobs why J`, `jobs log J [-f]`, `jobs stop J`, `jobs history JOB` (also `jobs --history JOB`).
//! - `jobs disk [--days N]`: what the recorded runs say of each machine's disk, in plain words.
//! - `jobs peaks [JOB] [--top N] [--over 3G]`: the biggest processes by memory peak, by command and unit.
//! - `jobs check WORKTREE [tag=NAME] STAGE… [--wait|--detach] [--out DIR] [--fresh] [--role gate]`: a check; with
//!   `--wait` (the default) it writes `summary.txt` (`STAGE rc=N`) and one log per stage into DIR and exits 0, 1 or 75.
//! - `jobs run [--light] [--machine M] [--mem MIB] [--feature F]… --image NAME -- CMD…`: one container job.
//! - `jobs pin add|rm ID`, `jobs pin list`; `jobs artifacts [--kind K] [--offset N]`.
//! - `jobs pack show [--json] [--overlay DIR] [WORKTREE]`, `jobs pack lint FILE`: the project file, read here;
//!   `jobs pack schema`: what this binary's pack reader knows, as JSON (a project's install contract).
//! - `jobs green WORKTREE|COMMIT [--run [--wait]] [--tag T]`: whether every unit of the project's `[gate]` has a pass
//!   record at that tree (`MISSING stage unit` lines); exit 0 green, 1 something missing, 2 no answer. `--wait`
//!   follows the missing stages' check to its end and asks again.
//! - `jobs output WORKTREE STAGE [--path]`: the folder of the files STAGE returned in the pass that answers it at that
//!   tree; exit 1 with the command that makes a pass when there is none.
//! - `jobs records prune`: the pass records unused for 14 days go now.
//! - `jobs records forget STAGE [--project P]`: the pass records and recorded manifests of every stage named STAGE go;
//!   one line for each project; exit 1 when no stage of that name is known.
//! - `jobs project add PATH [--name N]`, `jobs project list`, `jobs project remove ID`: register a repository (prints
//!   its id), list them, forget one.
//! - `jobs move J --machine M`, `jobs start J --force`, `jobs project send ID heavy|all|none`: place a waiting job,
//!   start it past the soft holds, set a project's send mode; an agent's session is judged by the permissions matrix.
//! - `jobs allow PROJECT CLASS [VALUE] [--rm]`: add (or remove) an image, tool, host, net or build-net entry of a project's
//!   allow-list; without VALUE, list it.
//! - `jobs retire NAME…`: `git worktree remove` (never `--force`), then the hub lets go of what it held for each.
//!
//! Exit 0 when the hub did what was asked, 1 when it answered with an error or a check failed, 2 for arguments that do
//! not parse, 75 when a check had no result (infra).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::debug::{DebugConfigList, DebugStarted};
use runstav::methods::runners::{
    Artifacts, CheckPriority, CheckRole, CheckStarted, CheckState, DiskLearned, GreenAnswer,
    History, JobsStatus, NOT_RUN, Peaks, Pins, RecordsForgotten, RecordsPruned, Verdict, Why,
};
use runstav::paths::Env;
use serde_json::{Value, json};

use crate::cli::ENSURE_TIMEOUT;
use crate::client::{Client, Patient, Process, Wait, hub_listens, moves_services};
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
        /// `--wide`: each machine's terms of free for jobs too.
        wide: bool,
    },
    Why {
        id: String,
    },
    /// `debug WORKTREE STAGE[=ROW] [--config NAME]`: a debug session whose program runs in a job of STAGE on a runner.
    Debug {
        worktree: PathBuf,
        stage: String,
        config: Option<String>,
    },
    /// `reads JOB [--unit U]`: what a traced job's recording gave for each unit: a record, or why it has none.
    Reads {
        id: String,
        unit: Option<String>,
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
    Disk {
        days: Option<u32>,
    },
    Peaks {
        job: Option<String>,
        /// The page size, the wire's `limit`.
        top: Option<u32>,
        cursor: Option<String>,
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
        /// `--priority urgent|gate|author|background`: the priority of every stage with no `STAGE@PRIORITY` word.
        priority: Option<CheckPriority>,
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
        offset: Option<u32>,
    },
    PackShow {
        worktree: Option<PathBuf>,
        overlay: Option<PathBuf>,
    },
    PackLint {
        file: PathBuf,
    },
    /// `pack schema`: what this binary's pack reader knows, as JSON (the install contract's file).
    PackSchema,
    Retire {
        names: Vec<String>,
    },
    /// `green WORKTREE|COMMIT [--run [--wait]] [--tag T]`: whether every unit of the project's gate has a pass record at
    /// that tree (drgnx-green's equal).
    Green {
        /// A worktree folder, or a commit (hex) frozen from the repository directly.
        target: String,
        run: bool,
        /// With `run`: the missing stages' check is followed to its end, then the gate is asked again (a worktree only).
        wait: bool,
        tag: Option<String>,
        /// Whose passes answer: the gate's (the default) or the author's own.
        role: CheckRole,
    },
    /// `output WORKTREE STAGE [--path]`: the folder of the files STAGE returned in the pass that answers it at the
    /// worktree's tree (what `outputs` of the stage names); prints that folder, or what to run when there is no pass.
    Output {
        worktree: PathBuf,
        stage: String,
    },
    /// `records prune`: the pass records unused for 14 days go now.
    RecordsPrune,
    /// `records forget STAGE [--project P]`: the pass records of the stages of that name go.
    RecordsForget {
        stage: String,
        project: Option<String>,
    },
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
    /// `move J --machine M [--restart]`: waiting job J pinned to machine M; a job that runs is refused unless `--restart`
    /// stops it and queues it again on M (the matrix's `job.move` for an agent).
    Move {
        id: String,
        machine: String,
        restart: bool,
    },
    /// `start J --force`: waiting job J starts past the soft holds (the matrix's `job.force` for an agent).
    StartForce {
        id: String,
    },
    /// `pause J`: queued job J is held, running job J is frozen, until `resume` (the matrix's `job.force` for an agent).
    Pause {
        id: String,
    },
    /// `resume J`: paused job J is queued again, or its frozen attempt goes on.
    Resume {
        id: String,
    },
    /// `priority J|tag=T WORD`: the live job J, or every live job of the check tagged T, goes to priority WORD
    /// (`urgent`, `gate`, `author` or `background`; the matrix's `job.move` for an agent).
    Priority {
        job: Option<String>,
        tag: Option<String>,
        word: String,
    },
    /// `project send ID heavy|all|none`: project ID's send mode (the matrix's `job.send-mode` for an agent).
    ProjectSend {
        id: String,
        mode: String,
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
        "over", "tag", "days", "wall", "name", "limit", "priority", "cursor", "unit", "config",
        "offset",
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
                allowed(&["once", "wide"])?;
                Sub::Status {
                    once: has("once"),
                    wide: has("wide"),
                }
            }
        }
        Some("debug") => {
            allowed(&["config"])?;
            let [worktree, stage] = rest.as_slice() else {
                return Err(bad("debug needs a worktree and one stage"));
            };
            Sub::Debug {
                worktree: worktree.into(),
                stage: stage.clone(),
                config: val("config"),
            }
        }
        Some("reads") => {
            allowed(&["unit"])?;
            Sub::Reads {
                id: one("a job id", &rest)?,
                unit: val("unit"),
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
        Some("disk") => {
            allowed(&["days"])?;
            if let [extra, ..] = rest.as_slice() {
                return Err(bad(format!("unexpected argument {extra:?}")));
            }
            let days = val("days").map(|d| {
                d.parse::<u32>()
                    .map_err(|_| bad(format!("--days is a number, not {d:?}")))
            });
            Sub::Disk {
                days: days.transpose()?,
            }
        }
        Some("peaks") => {
            allowed(&["top", "over", "cursor"])?;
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
            let cursor = val("cursor");
            Sub::Peaks {
                job,
                top,
                cursor,
                over_mib,
            }
        }
        Some("check") => {
            allowed(&[
                "wait", "detach", "out", "fresh", "role", "image", "priority",
            ])?;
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
            let priority = match val("priority") {
                None => None,
                Some(w) => Some(CheckPriority::parse(&w).ok_or_else(|| {
                    bad(format!(
                        "--priority is urgent, gate, author or background, not {w:?}"
                    ))
                })?),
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
                priority,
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
            allowed(&["kind", "offset"])?;
            if let Some(extra) = rest.first() {
                return Err(bad(format!("unexpected argument {extra:?}")));
            }
            let offset = val("offset").map(|o| {
                o.parse::<u32>()
                    .map_err(|_| bad(format!("--offset is a number, not {o:?}")))
            });
            Sub::Artifacts {
                kind: val("kind"),
                offset: offset.transpose()?,
            }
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
            Some((v, r)) if v == "schema" => {
                allowed(&[])?;
                if let Some(extra) = r.first() {
                    return Err(bad(format!("unexpected argument {extra:?}")));
                }
                Sub::PackSchema
            }
            _ => return Err(bad("pack is `show [WORKTREE]`, `lint FILE` or `schema`")),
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
            [v, stage] if v == "forget" => {
                allowed(&["project"])?;
                Sub::RecordsForget {
                    stage: stage.clone(),
                    project: val("project"),
                }
            }
            _ => return Err(bad("records is `prune` or `forget STAGE`")),
        },
        Some("green") => {
            allowed(&["run", "wait", "tag", "role"])?;
            let role = match val("role").as_deref() {
                None | Some("gate") => CheckRole::Gate,
                Some("author") => CheckRole::Author,
                Some(other) => return Err(bad(format!("--role is author or gate, not {other:?}"))),
            };
            if has("wait") && !has("run") {
                return Err(bad("--wait follows what --run starts: give --run too"));
            }
            Sub::Green {
                target: one("a worktree or a commit", &rest)?,
                run: has("run"),
                wait: has("wait"),
                tag: val("tag"),
                role,
            }
        }
        Some("output") => {
            allowed(&["path"])?;
            match rest.as_slice() {
                [wt, stage] => Sub::Output {
                    worktree: wt.into(),
                    stage: stage.clone(),
                },
                [] | [_] => return Err(bad("output is `WORKTREE STAGE [--path]`")),
                [_, _, extra, ..] => return Err(bad(format!("unexpected argument {extra:?}"))),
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
            Some((v, [id, mode])) if v == "send" => {
                allowed(&[])?;
                Sub::ProjectSend {
                    id: id.clone(),
                    mode: mode.clone(),
                }
            }
            _ => {
                return Err(bad(
                    "project is `add PATH [--name N]`, `list`, `remove ID` or `send ID heavy|all|none`",
                ));
            }
        },
        Some("move") => {
            allowed(&["machine", "restart"])?;
            Sub::Move {
                id: one("a job id", &rest)?,
                machine: val("machine")
                    .ok_or_else(|| bad("move needs --machine M (local or a runner's name)"))?,
                restart: has("restart"),
            }
        }
        Some("start") => {
            allowed(&["force"])?;
            if !has("force") {
                return Err(bad(
                    "start is `JOB --force`: a job starts by itself, --force passes the soft holds",
                ));
            }
            Sub::StartForce {
                id: one("a job id", &rest)?,
            }
        }
        Some("pause") => {
            allowed(&[])?;
            Sub::Pause {
                id: one("a job id", &rest)?,
            }
        }
        Some("resume") => {
            allowed(&[])?;
            Sub::Resume {
                id: one("a job id", &rest)?,
            }
        }
        Some("priority") => {
            allowed(&[])?;
            let [what, word] = rest.as_slice() else {
                return Err(bad(
                    "priority is `JOB|tag=TAG urgent|gate|author|background`",
                ));
            };
            if !matches!(word.as_str(), "urgent" | "gate" | "author" | "background") {
                return Err(bad(format!(
                    "priority is urgent, gate, author or background, not {word:?}"
                )));
            }
            let (job, tag) = match what.strip_prefix("tag=") {
                Some(t) => (None, Some(t.to_string())),
                None => (Some(what.clone()), None),
            };
            Sub::Priority {
                job,
                tag,
                word: word.clone(),
            }
        }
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
            Sub::Status { .. } => (
                "jobs/status",
                json!({"limit": runstav::methods::runners::JOBS_STATUS_MAX_LIMIT}),
            ),
            Sub::Why { id } => ("jobs/why", json!({"id": id})),
            Sub::Debug { worktree, .. } => {
                ("debug/configs", json!({"root": absolute(cwd, worktree)}))
            }
            Sub::Reads { id, unit } => (
                "jobs/reads",
                match unit {
                    Some(u) => json!({"id": id, "unit": u}),
                    None => json!({"id": id}),
                },
            ),
            Sub::Checks { limit } => (
                "jobs/checks",
                limit.map_or_else(|| json!({}), |l| json!({"limit": l})),
            ),
            Sub::Log { id, .. } => ("exec/log", json!({"id": id, "tail_bytes": 65536})),
            Sub::Stop { id } => ("exec/stop", json!({"id": id})),
            Sub::History { job } => ("jobs/history", json!({"job": job})),
            Sub::Disk { days } => (
                "jobs/disk",
                days.map_or_else(|| json!({}), |d| json!({"days": d})),
            ),
            Sub::Peaks {
                job,
                top,
                cursor,
                over_mib,
            } => {
                let mut p = json!({});
                if let Some(j) = job {
                    p["job"] = json!(j);
                }
                if let Some(t) = top {
                    p["limit"] = json!(t);
                }
                if let Some(c) = cursor {
                    p["cursor"] = json!(c);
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
                priority,
                ..
            } => {
                let mut p = json!({"worktree": absolute(cwd, worktree), "stages": stages});
                if let Some(pr) = priority {
                    p["priority"] = json!(pr.name());
                }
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
            Sub::Artifacts { kind, offset } => {
                let mut p = json!({});
                if let Some(k) = kind {
                    p["kind"] = json!(k);
                }
                if let Some(o) = offset {
                    p["offset"] = json!(o);
                }
                ("jobs/artifacts", p)
            }
            Sub::Green {
                target,
                run,
                wait,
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
                // with --wait the client starts the missing stages' check itself, to follow it ([`green_wait`])
                if *run && !*wait {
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
            Sub::Output { worktree, stage } => (
                "jobs/output",
                json!({"worktree": absolute(cwd, worktree), "stage": stage}),
            ),
            Sub::RecordsPrune => ("jobs/records-prune", json!({})),
            Sub::RecordsForget { stage, project } => {
                let mut p = json!({"stage": stage});
                if let Some(pr) = project {
                    p["project"] = json!(pr);
                }
                ("jobs/records-forget", p)
            }
            Sub::ProjectAdd { path, name } => {
                let mut p = json!({"path": absolute(cwd, path)});
                if let Some(n) = name {
                    p["name"] = json!(n);
                }
                ("jobs/project-add", p)
            }
            Sub::ProjectList => ("jobs/project-list", json!({})),
            Sub::ProjectRemove { id } => ("jobs/project-remove", json!({"id": id})),
            Sub::Move {
                id,
                machine,
                restart,
            } => {
                let mut p = json!({"job": id, "machine": machine});
                if *restart {
                    p["restart"] = json!(true);
                }
                ("jobs/move", p)
            }
            Sub::StartForce { id } => ("jobs/force", json!({"job": id})),
            Sub::Pause { id } => ("jobs/pause", json!({"job": id})),
            Sub::Resume { id } => ("jobs/resume", json!({"job": id})),
            Sub::Priority { job, tag, word } => {
                let mut p = json!({"priority": word});
                if let Some(j) = job {
                    p["job"] = json!(j);
                }
                if let Some(t) = tag {
                    p["tag"] = json!(t);
                }
                ("jobs/priority", p)
            }
            Sub::ProjectSend { id, mode } => {
                ("jobs/project-send", json!({"project": id, "mode": mode}))
            }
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
            Sub::PackShow { .. } | Sub::PackLint { .. } | Sub::PackSchema | Sub::Retire { .. } => {
                return None;
            }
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
    render_status_with(s, false)
}

/// `jobs`' frame; WIDE (`jobs --wide`) adds each machine's terms of free for jobs.
pub fn render_status_with(s: &JobsStatus, wide: bool) -> String {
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
                ExecStatus::Running => {
                    let on = j.machine.as_deref().unwrap_or("local");
                    match &j.paused {
                        Some(why) => ("paused", format!("on {on}: {why}")),
                        None => ("running", format!("on {on}")),
                    }
                }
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
            // its priority, and the worktree and the tag of the check it belongs to: whose job waits
            let mut who: Vec<String> = vec![];
            if let Some(p) = j.priority {
                who.push(leidangr::runners::waits::priority_word(p).to_string());
            }
            if let Some(w) = &j.worktree {
                who.push(
                    std::path::Path::new(w)
                        .file_name()
                        .map_or_else(|| w.clone(), |n| n.to_string_lossy().into_owned()),
                );
            }
            if let Some(t) = &j.tag {
                who.push(format!("tag {t}"));
            }
            let who = if who.is_empty() {
                String::new()
            } else {
                format!("  [{}]", who.join(", "))
            };
            out.push_str(&format!(
                "  {}  {state}  {name}  {detail}{tests}{who}\n",
                j.id
            ));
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
                        w.priority,
                        w.head.as_deref().zip(w.head_need_mib)
                    )
                ));
            }
        }
    }
    out.push_str("machines\n");
    let gib = |mib: f64| mib / 1024.0;
    for m in &s.machines {
        // one line per machine from its last state frame (the allocator design, 5.6): role, mode and state, then the
        // jobs, their need and the one free figure
        let control = m.control.as_ref().map_or(String::new(), |c| {
            format!("{} · {} · {}, ", c.role, c.mode, c.state)
        });
        let mut line = format!(
            "  {}: {control}{} running · need {:.1} GiB · free for jobs {:.1} GiB",
            m.name,
            m.running,
            gib(m.need_mib as f64),
            gib(m.free_mib as f64)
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
        if let Some(t) = m.terms.filter(|_| wide) {
            out.push_str(&format!(
                "    free for jobs = available {} − floor {} − reserve {} − owed {} MiB\n",
                t.avail_mib, t.floor_mib, t.reserve_mib, t.owed_mib
            ));
        }
        for n in &m.notes {
            out.push_str(&format!("    {n}\n"));
        }
    }
    // the view asks for the most jobs a page holds: more than that is said, not cut without a word
    if let Some(n) = s.remaining {
        out.push_str(&format!("{n} more jobs and waiters are not shown\n"));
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
        R::DoesNotCompile { line, exit: e } => (
            "red",
            format!("the tree does not compile{}: {line}", exit(e, &None)),
        ),
        R::Stopped { by } => ("stopped", format!("{by} stopped it")),
        R::NotRun { stage, job } => (
            "stopped",
            format!("not run: the tree does not compile (`{stage}`, job {job})"),
        ),
        R::NeedFailed { job, verdict } => {
            ("infra", format!("the job it needs, {job}, ended {verdict}"))
        }
        R::NoMachine => ("infra", "no machine can take it".into()),
        R::InputFailed { input, job, last } => (
            "infra",
            match last {
                Some(l) => format!("its input {input} failed (job {job}): {l}"),
                None => format!("its input {input} failed (job {job})"),
            },
        ),
        R::WaitedPast { limit_s } => ("infra", format!("it waited past its limit of {limit_s} s")),
        R::Denied => ("infra", "you denied its card".into()),
        R::RunnerLost { runner } => ("infra", format!("runner {runner} was lost")),
        R::HubRestarted => ("infra", "the jobs service restarted while it ran".into()),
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
/// `jobs reads`' text: for each unit that it has a record (with its entry count) or the losses that kept it from one,
/// and the aborted calls; then the recorder's calls by kind and the histogram of its answer times.
pub fn render_reads(c: &runstav::methods::runners::Reads) -> String {
    let mut out = String::new();
    match &c.outcome {
        Some(o) => out.push_str(&format!("recording: {o}\n")),
        None => out.push_str("no recording\n"),
    }
    for u in &c.units {
        if u.recorded {
            out.push_str(&format!(
                "{}: recorded, {} entries, green by its manifest\n",
                u.unit, u.entries
            ));
        } else if u.green_by.as_deref() == Some("tree-pass") {
            out.push_str(&format!(
                "{}: not recorded, green by the whole-tree pass (it can never be recorded)\n",
                u.unit
            ));
        } else {
            out.push_str(&format!("{}: not recorded, it runs again\n", u.unit));
        }
        for l in &u.losses {
            out.push_str(&format!("  lost: {l}\n"));
        }
        if u.aborted > 0 {
            out.push_str(&format!("  aborted calls: {}\n", u.aborted));
        }
    }
    for (kind, n) in &c.counts {
        out.push_str(&format!("calls {kind}: {n}\n"));
    }
    for (bound, n) in &c.answer_ns {
        out.push_str(&format!("answers up to {bound} ns: {n}\n"));
    }
    out
}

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
    if w.steps.is_empty() && w.lines.is_empty() && w.end.is_none() && w.quiet_since.is_none() {
        return "no such job, or it has ended\n".into();
    }
    for (i, s) in w.steps.iter().enumerate() {
        out.push_str(&" ".repeat(i * 2));
        out.push_str(&format!("{}: {}", s.job, s.text));
        if let Some(e) = s.eta_s {
            out.push_str(&format!(" (about {})", eta(e)));
        }
        out.push('\n');
    }
    for l in &w.lines {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// What an earlier check left in OUT goes before the check of STAGES is followed: its `summary.txt`, and the log of each
/// stage that its summary or this check names. A caller gives the same OUT (the same tag) again, and a stage that then does
/// not run writes no log: the old one would be read as this check's. Nothing else in OUT is touched, as the folder can be
/// the caller's own.
fn clear_earlier(
    b: &saman::Blocking,
    stages: &[runstav::methods::runners::StageStarted],
    out: &Path,
) -> villa::Result<()> {
    let gone = |path: PathBuf| match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    let summary = out.join("summary.txt");
    let earlier = match eitri::fs::read_to_string(b, &summary) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        text => text.unwrap_or_default(),
    };
    let named = earlier
        .lines()
        .filter_map(|l| l.split_once(" rc="))
        .map(|(stage, _)| stage)
        // the words of a stage may hold `rc=` too: a stage's name is one word and no path
        .filter(|stage| !stage.contains(['/', ' ', ':']));
    for stage in named.chain(stages.iter().map(|s| s.stage.as_str())) {
        gone(out.join(format!("{stage}.log")))?;
    }
    // last: a removal that was cut off finds the names again
    gone(summary)?;
    Ok(())
}

/// Each stage of STATE that has ended (no longer queued or running) and not yet in WRITTEN: its log copied to
/// `OUT/<stage>.log` now, so a red stage's log is there while the check goes on (and if it is stopped), and the files its
/// `outputs` made copied to `OUT/<stage>/`.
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
        let log = st.log.as_ref().and_then(|l| eitri::fs::read(b, l).ok());
        if log.is_none() && st.outputs.is_none() {
            continue;
        }
        eitri::fs::create_dir_all(b, out)?;
        if let Some(bytes) = log {
            eitri::fs::write(b, out.join(format!("{}.log", st.stage)), bytes)?;
        }
        if let Some(from) = &st.outputs {
            copy_tree(b, Path::new(from), &out.join(&st.stage))?;
        }
        written.push(st.stage.clone());
    }
    Ok(())
}

/// The files and folders of FROM copied into TO (made as needed), each file with its mode (an executable output stays
/// executable: `hlaup::copy`, which never leaves the new file busy for the exec that may follow). What a runner returns
/// holds only regular files and folders (`archive_ok`), so a link is never met; one found is left out.
fn copy_tree(b: &saman::Blocking, from: &Path, to: &Path) -> villa::Result<()> {
    eitri::fs::create_dir_all(b, to)?;
    for entry in eitri::fs::read_dir(b, from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if kind.is_dir() {
            copy_tree(b, &src, &dst)?;
        } else if kind.is_file() {
            hlaup::copy(b, &src, &dst)?;
        }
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
/// when one failed, 75 when one had no result. A stage that did not run because the tree does not compile ([`NOT_RUN`])
/// has no result of its own, but the code is the cause and not a machine: it says so after its `rc=no-result`, and for the
/// exit code it is a red.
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
    let mut not_run = String::new();
    for s in &state.stages {
        let v = state_verdict(&s.state);
        if s.state.starts_with(NOT_RUN) {
            verdicts.push(Verdict::Fail);
            let words = s.state.trim_start_matches("stopped: ");
            not_run.push_str(&format!("{}: {words}\n", s.stage));
        } else {
            verdicts.push(v);
        }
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
    let mut text = check::summary_lines(&rows);
    if state.stages.is_empty() {
        text.push_str("the check has no stage: nothing ran\n");
    }
    text.push_str(&not_run);
    // what the hub says of a stage (its listing failed, no test matched its filter, nothing was recorded)
    for line in state.stages.iter().flat_map(|s| &s.warnings) {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&phase_lines(state));
    (text, code)
}

/// The phase rows of a check, as lines after the `STAGE rc=N` lines of its `summary.txt`: `phase check check` (the whole
/// check, from its first row to the end of its last), then for each stage `phase STAGE stage` (the same for the stage) and
/// `phase STAGE NAME` for each row of its job (the hub's phases, then its runner's), each as `start=EPOCH secs=S.S`. The
/// rows come from the hub (`StageState::phases`): no clock is read here. A name is any word. No row: no line.
pub fn phase_lines(state: &CheckState) -> String {
    use forseti::phase_row::{PhaseRow, name};
    // the span of ROWS as one row called N: from the first start to the last end
    fn span(n: &str, rows: &[PhaseRow]) -> Option<PhaseRow> {
        let start = rows.iter().map(|r| r.start).min()?;
        let end = rows
            .iter()
            .map(|r| r.start as f64 + r.secs)
            .fold(f64::MIN, f64::max);
        Some(PhaseRow {
            phase: n.into(),
            start,
            secs: (end - start as f64).max(0.0),
        })
    }
    let stages: Vec<(&str, Vec<PhaseRow>)> = state
        .stages
        .iter()
        .map(|s| {
            let rows: Vec<PhaseRow> = s.phases.iter().filter_map(|l| PhaseRow::parse(l)).collect();
            (s.stage.as_str(), rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect();
    let all: Vec<PhaseRow> = stages.iter().flat_map(|(_, r)| r.iter().cloned()).collect();
    let Some(whole) = span(name::CHECK, &all) else {
        return String::new();
    };
    let mut out = format!("phase check {}\n", whole.line());
    for (stage, rows) in &stages {
        if let Some(row) = span(name::STAGE, rows) {
            out.push_str(&format!("phase {stage} {}\n", row.line()));
        }
        for r in rows {
            out.push_str(&format!("phase {stage} {}\n", r.line()));
        }
    }
    out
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
        match p.resolved(&s.name) {
            Ok(r) => {
                for (cache, why) in &r.left_out {
                    out.push_str(&format!(
                        "    the preset's cache {cache} is not mounted: it {why} (to use it: caches = [\"{cache}\"])\n"
                    ));
                }
            }
            Err(e) => out.push_str(&format!("    refused: {e}\n")),
        }
    }
    if !p.pipelines.is_empty() {
        out.push_str("pipelines\n");
        for pl in &p.pipelines {
            out.push_str(&format!("  {}: {}\n", pl.name, pl.stages.join(" ")));
        }
    }
    for n in &p.notes {
        out.push_str(&format!("note: {n}\n"));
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

/// `jobs pack schema`: this binary's pack schema as pretty JSON, the text a project keeps as its install contract
/// (`vordr::contract`).
pub fn pack_schema() -> String {
    serde_json::to_string_pretty(&vordr::contract::schema()).unwrap_or_default()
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
        "{}  {}  send {}  {}",
        text("id"),
        text("name"),
        text("send"),
        if origin.is_empty() {
            "(no origin)"
        } else {
            &origin
        }
    )
}

/// The folder every check's own folder (`TAG/`) is made in when `--out` is not given: `check/` in the product's state
/// folder, the same whatever folder the command runs in.
fn default_out_base(env: &Env) -> PathBuf {
    runstav::paths::state_dir(env).join("check")
}

/// Where a check's summary and logs go: OUT (`--out`, relative to CWD) when given, else TAG under [`default_out_base`].
fn check_out(env: &Env, cwd: &Path, out: Option<&Path>, tag: &str) -> PathBuf {
    match out {
        Some(o) => cwd.join(o),
        None => default_out_base(env).join(tag),
    }
}

/// A followed check that ended without its result: the hub went away (or answered an error). The check is in the hub's
/// store, so what to run next is said: the same command, without `--fresh`, joins the stages that still run. The exit is
/// 75 (no result), never a verdict on the check.
fn fail_following(check: &str, e: villa::Error) -> i32 {
    if e.kind() == villa::Kind::Unavailable {
        annall::err_line(&format!(
            "drgnx jobs: the check {check} has no result here: {e}. Its jobs are in the hub's store: run `ratatoskr \
             jobs checks` to see where it stands, and the same `drgnx jobs check` command again, without --fresh, to \
             wait for it"
        ));
        return 75;
    }
    fail("the check", e)
}

/// The exit code of SUB, which did not start for E: the jobs service is down, or the hub went away.
fn not_started(sub: &Sub, e: villa::Error) -> i32 {
    match sub {
        Sub::Log { follow: true, .. } | Sub::Status { once: false, .. } => fail_away(e),
        Sub::Green { .. } => {
            fail("the hub", e);
            2
        }
        _ => fail("the hub", e),
    }
}

/// A view that ended with E: 75 when the hub or its jobs service is away (no result), 1 for any other error.
fn fail_away(e: villa::Error) -> i32 {
    let away = e.kind() == villa::Kind::Unavailable;
    let code = fail("the hub", e);
    if away { 75 } else { code }
}

fn say(line: &str) {
    annall::out_line(line);
}

/// The warning `jobs allow` prints when it adds an entry that opens more than one thing.
fn allow_warning(class: &str, value: Option<&str>, on: bool) -> Option<String> {
    leidangr::runners::allow::Allow::warning(class, value.filter(|_| on)?)
}

fn fail(what: &str, e: impl std::fmt::Display) -> i32 {
    annall::err_line(&format!("drgnx jobs: {what}: {e}"));
    1
}

/// The hub as a followed check needs it: the patient connection, or a test's fake.
pub(crate) trait CheckHub {
    /// METHOD with PARAMS, waited for as long as the hub is held alive.
    fn call(&mut self, method: &str, params: Value) -> villa::Result<Value>;
    /// The next change of the job store (or its resync), or POLL passing without one.
    fn changed(&mut self) -> villa::Result<()>;
    /// The connection again, after the hub went away (an install restarts it): once a hub serves, the same calls work;
    /// the subscription is made again by the caller. Unavailable when no hub comes back.
    fn reconnect(&mut self) -> villa::Result<()>;
    /// This connection follows the job store and the hub's services on the change bus from now on: every commit to a job is
    /// an event on it ([`CheckHub::changed`]), and so is the end of the jobs service. The first delivery is a resync to
    /// where the job store is. Waits first while that service comes back by itself; unavailable, with what the user does,
    /// when it is down. True: its process is the one that this connection followed before.
    fn follow(&mut self) -> villa::Result<bool>;
    /// A short wait, for a service that runs and refuses.
    fn pause(&mut self);
}

/// The running hub for a command that follows something: the patient connection, and the way to make it again when the
/// hub is restarted (an install does it) while the command waits.
pub(crate) struct Hub<'p, 'a> {
    patient: &'p mut Patient<'a>,
    /// The jobs service's process that this command follows.
    process: Option<Process>,
    b: &'p saman::Blocking,
    env: &'p Env,
    socket: &'p Path,
}

impl Hub<'_, '_> {
    /// METHOD with PARAMS; each event that comes before the answer goes to KEEP.
    pub(crate) fn call_keeping(
        &mut self,
        method: &str,
        params: Value,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Value> {
        self.patient.call_keeping(method, params, keep)
    }

    /// The next event, or none after WITHIN. Unavailable when it says that the jobs service's process has ended: what that
    /// process held for this connection is gone. Each event that comes while this is asked goes to KEEP.
    pub(crate) fn event(
        &mut self,
        within: Duration,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Option<(String, Value)>> {
        let event = self.patient.event(within)?;
        if let Some((name, data)) = &event
            && moves_services(name, data)
            && let Some(process) = self.process
        {
            self.patient.still(process, keep)?;
        }
        Ok(event)
    }
}

impl CheckHub for Hub<'_, '_> {
    fn call(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        self.patient.call(method, params)
    }

    /// The wait is the hub's event, and POLL only bounds it for what time alone changes (a wait that has gone on for ten
    /// minutes).
    fn changed(&mut self) -> villa::Result<()> {
        self.event(POLL, &mut |_, _| {}).map(drop)
    }

    /// `ensure` brings the hub up (a start that is under way is waited for), then the connection is made once the hub
    /// listens.
    fn reconnect(&mut self) -> villa::Result<()> {
        if crate::supervise::ensure_quiet(self.b, self.env, ENSURE_TIMEOUT) != 0 {
            return Err(villa::Error::unavailable("the hub did not come back"));
        }
        let ctl = crate::control::client::ctl_of(self.socket);
        let b = self.b;
        let mut alive = || hub_listens(b, &ctl);
        let mut wait = Wait::While {
            slice: SLICE,
            alive: &mut alive,
        };
        let client = Client::user_waiting(self.b, self.socket, Duration::from_secs(5), &mut wait)?;
        self.patient.replace(client);
        Ok(())
    }

    fn follow(&mut self) -> villa::Result<bool> {
        let now = self.patient.follow_process("jobs/check-state", &["jobs"])?;
        let same = now.is_some() && now == self.process;
        self.process = now;
        Ok(same)
    }

    fn pause(&mut self) {
        // timer: a service that refuses a call because it has too many sends no event when it has fewer
        stund::real::sleep_blocking(POLL);
    }
}

/// A call or a wait that ended because the hub or its jobs service went away: the hub is brought back, the connection made
/// again, the service waited for and the job store followed again, so the loop goes on with the same check. A service that
/// is down, and any other error, is the caller's.
pub(crate) fn resume(hub: &mut dyn CheckHub, e: villa::Error) -> villa::Result<()> {
    if e.kind() != villa::Kind::Unavailable {
        return Err(e);
    }
    hub.reconnect().map_err(|_| e)?;
    if hub.follow()? {
        hub.pause();
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(v: Value) -> villa::Result<T> {
    serde_json::from_value(v).map_err(|e| villa::Error::invalid(format!("the hub's answer: {e}")))
}

/// `green --run --wait`: the gate asked (PARAMS, a worktree's, without `run`); if something is missing, a check of the
/// missing stages in ROLE (tagged TAG, else the check's id) is started and followed to its end, its summary in
/// OUT/TAG, and the gate is asked again. The answer's `MISSING` lines are printed; the exit is the last answer's (0
/// green, 1 missing). An error: the gate or the check could not be asked, or the check had no result.
fn green_wait(
    b: &saman::Blocking,
    hub: &mut dyn CheckHub,
    params: &Value,
    tag: Option<&str>,
    role: CheckRole,
    out: &Path,
) -> villa::Result<i32> {
    let ask = |hub: &mut dyn CheckHub| -> villa::Result<Green> {
        let g: GreenAnswer = decode(hub.call("jobs/green", params.clone())?)?;
        Ok(Green {
            missing: g.missing.into_iter().map(|m| (m.stage, m.unit)).collect(),
            no_facts: g.no_facts,
            by_tree: g.by_tree.into_iter().map(|m| (m.stage, m.unit)).collect(),
        })
    };
    let first = ask(hub)?;
    if first.missing.is_empty() {
        return Ok(green::exit_code(&Ok(first)));
    }
    let Some(worktree) = params.get("worktree").cloned() else {
        return Err(villa::Error::invalid(
            "--wait follows a check of a worktree: give a worktree, not a commit",
        ));
    };
    let mut p = json!({"worktree": worktree, "stages": green::run_stages(&first)});
    if let Some(t) = tag {
        p["tag"] = json!(t);
    }
    if role == CheckRole::Gate {
        p["role"] = json!("gate");
    }
    let started: CheckStarted = decode(hub.call("jobs/check", p)?)?;
    say(&format!("check {} started", started.check));
    let name = tag.map_or_else(|| started.check.clone(), str::to_string);
    // the check's own verdict is in its summary; the gate's answer after it is what this command says
    follow_check(b, hub, &started, &name, &out.join(&name))?;
    let last = ask(hub)?;
    annall::out_text(&green::lines(&last));
    Ok(green::exit_code(&Ok(last)))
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
    clear_earlier(b, &started.stages, out)?;
    hub.follow()?;
    // the lines of a follow that ended because what is left waits for the user
    let mut user_lines: Vec<String> = vec![];
    let state: CheckState = loop {
        let answer = match hub.call("jobs/check-state", json!({"check": started.check})) {
            Ok(a) => a,
            Err(e) => {
                resume(hub, e)?;
                continue;
            }
        };
        let s: CheckState = decode(answer)?;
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
            // the units of a traced stage that have no record, and why (`jobs reads`)
            for w in &st.warnings {
                if !said.contains(w) {
                    say(w);
                    said.push(w.clone());
                }
            }
        }
        write_ended_logs(b, &s, out, &mut logs_written)?;
        if s.done {
            break s;
        }
        // what is left waits for the user alone: no event of the hub ends it, so the follow ends here, saying what ends it
        if let Some(lines) = waits_on_user(&s) {
            for l in &lines {
                say(l);
            }
            user_lines = lines;
            break s;
        }
        if let Err(e) = hub.changed() {
            resume(hub, e)?;
        }
    };
    eitri::fs::create_dir_all(b, out)?;
    for st in &state.stages {
        if let Some(log) = &st.log
            && let Ok(bytes) = eitri::fs::read(b, log)
        {
            eitri::fs::write(b, out.join(format!("{}.log", st.stage)), bytes)?;
        }
    }
    let (mut summary, mut code) = summary_of(&state);
    if !user_lines.is_empty() {
        for l in &user_lines {
            summary.push_str(&format!("{l}\n"));
        }
        code = 1;
    }
    eitri::fs::write(b, out.join("summary.txt"), &summary)?;
    annall::out_text(&summary);
    say(&format!("check {tag}: {}", out.display()));
    Ok(code)
}

/// What a check that is not done waits for, when it waits for the user alone: each stage not ended has one thing or more
/// that only the user ends (the hub's `needs_user`), with the command. None while a stage runs or waits for anything else:
/// it may still end the wait.
fn waits_on_user(s: &CheckState) -> Option<Vec<String>> {
    use runstav::methods::runners::{NeedsUser, StageState};
    let open: Vec<&StageState> = s.stages.iter().filter(|st| st.rc.is_none()).collect();
    if open.is_empty() || open.iter().any(|st| st.needs_user.is_empty()) {
        return None;
    }
    Some(
        open.iter()
            .flat_map(|st| {
                st.needs_user.iter().map(move |n| match n {
                    NeedsUser::Allow { entry, command } => {
                        format!(
                            "{}: waits for you ({entry} is not allowed): {command}",
                            st.stage
                        )
                    }
                    NeedsUser::Refused {
                        machine,
                        command,
                        text,
                    } => format!("{}: waits for you ({machine}: {text}): {command}", st.stage),
                })
            })
            .collect(),
    )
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
    // these read files here, or nothing, and need no hub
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
            // a clean file may still hold words that nobody reads; they fail nothing
            if let Ok(pack) = vordr::jobs::load(&text, &file.to_string_lossy()) {
                for n in &pack.notes {
                    say(&format!("note: {n}"));
                }
            }
            return i32::from(!lines.is_empty());
        }
        Sub::PackSchema => {
            say(&pack_schema());
            return 0;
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
    let mut alive = || hub_listens(b, &ctl);
    let connected = {
        let mut wait = Wait::While {
            slice: SLICE,
            alive: &mut alive,
        };
        Client::user_waiting(b, &socket, Duration::from_secs(5), &mut wait)
    };
    let mut patient = match connected {
        Ok(c) => Patient::new(c, SLICE, &mut alive),
        Err(e) => return fail("the hub", e),
    };
    if let Sub::Retire { names } = &cmd.sub {
        return retire(b, names, &cwd, &mut patient);
    }
    let mut hub = Hub {
        patient: &mut patient,
        process: None,
        b,
        env,
        socket: &socket,
    };
    let Some((method, params)) = cmd.request(b, &cwd) else {
        return 2;
    };
    // a command that has just started the hub is before its services
    if let Err(e) = hub.follow() {
        return not_started(&cmd.sub, e);
    }
    // a frame that refreshes until interrupted
    if let Sub::Status { once: false, wide } = &cmd.sub
        && !cmd.json
    {
        let e = live_status(&mut hub, method, &params, &mut |s| {
            annall::out_text(&format!("\x1b[2J\x1b[H{}", render_status_with(s, *wide)))
        });
        return fail_away(e);
    }
    if let Sub::Green {
        wait: true,
        tag,
        role,
        ..
    } = &cmd.sub
    {
        let out = default_out_base(env);
        return match green_wait(b, &mut hub, &params, tag.as_deref(), *role, &out) {
            Ok(code) => code,
            // could not ask, or the check had no result: never read as green or as missing
            Err(e) => {
                fail("the hub", e);
                2
            }
        };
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
            let out = check_out(env, &cwd, out.as_deref(), &tag);
            match follow_check(b, &mut hub, &started, &tag, &out) {
                Ok(code) => code,
                Err(e) => fail_following(&started.check, e),
            }
        }
        _ if cmd.json => {
            say(&answer.to_string());
            0
        }
        Sub::Output { .. } => match decode::<runstav::methods::runners::OutputAnswer>(answer) {
            Ok(o) => {
                say(&o.path);
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Status { wide, .. } => match decode::<JobsStatus>(answer) {
            Ok(s) => {
                annall::out_text(&render_status_with(&s, *wide));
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
        Sub::Reads { .. } => match decode::<runstav::methods::runners::Reads>(answer) {
            Ok(c) => {
                annall::out_text(&render_reads(&c));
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
                    let peak = l
                        .mem_max_mib
                        .map_or(String::new(), |m| format!(", highest peak {m} MiB"));
                    let mem = format!("{mem}{peak}");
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
        Sub::Disk { .. } => match decode::<DiskLearned>(answer) {
            Ok(d) if d.lines.is_empty() => {
                say("no job ran on a runner in this time");
                0
            }
            Ok(d) => {
                d.lines.iter().for_each(|l| say(l));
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
                if let Some(next) = &p.next {
                    say(&format!(
                        "{} more: the next page is --cursor {} (a page of --top N, up to 1000), or fewer lines with --over",
                        p.remaining.unwrap_or(0),
                        next.as_str()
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
                if let Some(n) = a.next {
                    say(&format!("more: jobs artifacts --offset {n}"));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Green { .. } => match decode::<GreenAnswer>(answer) {
            Ok(g) => {
                let green = Green {
                    missing: g.missing.into_iter().map(|m| (m.stage, m.unit)).collect(),
                    no_facts: g.no_facts,
                    by_tree: g.by_tree.into_iter().map(|m| (m.stage, m.unit)).collect(),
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
        Sub::Move { .. } => {
            say(answer["said"].as_str().unwrap_or("moved"));
            0
        }
        Sub::StartForce { id } => {
            say(&format!(
                "job {id} starts past its soft holds, by {}; the machine's own memory check still applies: a runner with less memory free than the job needs refuses it again (`jobs why {id}` says what it needs)",
                answer["by"].as_str().unwrap_or("user")
            ));
            0
        }
        Sub::Pause { id } | Sub::Resume { id } => {
            say(&format!(
                "job {id}: {}",
                answer["now"].as_str().unwrap_or_default()
            ));
            0
        }
        Sub::Priority { .. } => {
            let jobs: Vec<&str> = answer["jobs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            say(&format!(
                "priority {} for {}",
                answer["priority"].as_str().unwrap_or_default(),
                jobs.join(", ")
            ));
            0
        }
        Sub::ProjectSend { .. } => {
            say(&format!(
                "project {} sends {} jobs, by {}",
                answer["project"].as_str().unwrap_or_default(),
                answer["send"].as_str().unwrap_or_default(),
                answer["by"].as_str().unwrap_or("user")
            ));
            0
        }
        Sub::Allow {
            class, value, on, ..
        } => {
            if let Some(w) = allow_warning(class, value.as_deref(), *on) {
                annall::err_line(&w);
            }
            if let Some(lost) = answer["lost"].as_str() {
                annall::err_line(&match value {
                    Some(_) => format!("a new list; the old one is lost: {lost}"),
                    None => lost.to_string(),
                });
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
        Sub::RecordsForget { .. } => match decode::<RecordsForgotten>(answer) {
            Ok(r) => {
                for p in &r.projects {
                    let project = if p.project.is_empty() {
                        "(no project)"
                    } else {
                        &p.project
                    };
                    say(&format!(
                        "{project}: {} pass record(s), {} manifest(s) forgotten",
                        p.passes, p.manifests
                    ));
                }
                0
            }
            Err(e) => fail("the hub", e),
        },
        Sub::Log { id, follow } => log_flow(&mut hub, id, *follow, &answer),
        Sub::Debug {
            worktree,
            stage,
            config,
        } => debug_on_runner(
            &mut hub,
            &absolute(&cwd, worktree),
            stage,
            config.as_deref(),
            answer,
        ),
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

/// `jobs debug`: from CONFIGS (`debug/configs`' answer for ROOT) the configuration NAME, by its name or id, or else
/// the first `launch` one; then `debug/start` on STAGE. Prints the session id that the debugger's tools take.
fn debug_on_runner(
    hub: &mut dyn CheckHub,
    root: &str,
    stage: &str,
    name: Option<&str>,
    configs: Value,
) -> i32 {
    let list: DebugConfigList = match decode(configs) {
        Ok(l) => l,
        Err(e) => return fail("the hub", e),
    };
    if let Some(e) = list.error {
        return fail(&e.path, format!("line {}: {}", e.line, e.message));
    }
    let found = list.configs.into_iter().find(|c| match name {
        Some(n) => c.name == n || c.id == n,
        None => c.request == "launch",
    });
    let Some(found) = found else {
        return fail(
            "jobs debug",
            match name {
                Some(n) => format!("no configuration {n:?} in {root}"),
                None => format!("no launch configuration in {root}"),
            },
        );
    };
    let params = json!({"root": root, "config": found.id, "on_runner": {"stage": stage}});
    let started: DebugStarted = match hub.call("debug/start", params).and_then(decode) {
        Ok(s) => s,
        Err(e) => return fail("jobs debug", e),
    };
    match (started.session, started.needs) {
        (Some(id), _) => {
            say(&id);
            0
        }
        (None, Some(n)) if n == "trust" => fail(
            "jobs debug",
            format!("the project is not trusted: run `drgnx trust add {root}` first"),
        ),
        (None, needs) => fail(
            "jobs debug",
            format!(
                "the configuration asks for input, which this command cannot give: {}",
                needs.unwrap_or_default()
            ),
        ),
    }
}

/// `jobs log J`: the end of the log; with `-f` its lines as they come, until the job ends.
fn log_flow(hub: &mut Hub<'_, '_>, id: &str, follow: bool, tail: &Value) -> i32 {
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
        Err(e) => fail_away(e),
    }
}

/// The jobs as METHOD with PARAMS shows them, to SHOW: now, and again at each change. It goes on when the hub or its jobs
/// service has come back. It ends only with an error, which it gives.
fn live_status(
    hub: &mut dyn CheckHub,
    method: &str,
    params: &Value,
    show: &mut dyn FnMut(&JobsStatus),
) -> villa::Error {
    // whether the service's process that runs now tells of the tests' progress, which wakes the frame too
    let mut hears_tests = false;
    loop {
        let mut frame = || -> villa::Result<()> {
            if !hears_tests {
                hub.call("jobs/tests/subscribe", json!({"ids": []}))?;
                hears_tests = true;
            }
            show(&decode(hub.call(method, params.clone())?)?);
            hub.changed()
        };
        if let Err(e) = frame() {
            hears_tests = false;
            if let Err(e) = resume(hub, e) {
                return e;
            }
        }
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
        presets: Vec<(String, String)>,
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
            Ok(self.presets.clone())
        }
        fn base_files(&self) -> &dyn leidangr::runners::netid::Files {
            &leidangr::runners::netid::NoFiles
        }
    }
    /// The project's own presets of the folder TOP, by name; none when it has no such folder.
    fn presets_of(b: &saman::Blocking, top: &Path) -> villa::Result<Vec<(String, String)>> {
        let dir = top.join(vordr::jobs::PRESETS_DIR);
        let entries = match eitri::fs::read_dir(b, &dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut out = vec![];
        for entry in entries {
            let file = entry?.file_name().to_string_lossy().into_owned();
            if let Some(name) = file.strip_suffix(".toml").filter(|n| !n.is_empty())
                && let Some(text) = read_opt(b, &dir.join(&file))?
            {
                out.push((name.to_string(), text));
            }
        }
        out.sort();
        Ok(out)
    }
    fn read_opt(b: &saman::Blocking, p: &Path) -> villa::Result<Option<String>> {
        match eitri::fs::read_to_string(b, p) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    let tree = cwd.join(worktree.unwrap_or(Path::new(".")));
    let presets = match presets_of(b2, &tree) {
        Ok(p) => p,
        Err(e) => return fail("pack show", e),
    };
    let src = Files {
        tree,
        overlay: overlay.map(|o| cwd.join(o)),
        presets,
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
mod tests;
