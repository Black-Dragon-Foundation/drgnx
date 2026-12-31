//! The partner agent's side of the debugger (graphical debugging spec §19.5, D4): the hub's half of the `debug_*`
//! tools (`verk::debug`).  Each call is gated by the matrix's `debug.*` row for the calling session (an Ask is a
//! card, and the call is refused until the user's answer; then it is made again) and then acts:
//! - `debug_read` (`debug.read`): the live sessions and their stops, a project's recorded runs, a run's stops and
//!   lanes, a past stop's values, a fork's view, a stopped session's heap graph from an expression (not kept: the
//!   recorded runs keep the user's graphs only);
//! - `debug_probe` (`debug.probe`): probes and breakpoints in the user's session, marked as the session's (the editor
//!   rings them), and only its own removed;
//! - `debug_fork` (`debug.fork`): a what-if fork, sealed (a slow replay needs the user's yes: the agent is told so);
//! - `debug_live`: an evaluate (`debug.live-eval`) or a step (`debug.drive`) in the user's live session, at the stop
//!   the agent read: a session the user moved on since refuses it, so the user's own step wins;
//! - `debug_start` (`debug.run`): a new session whose program runs in a debug job on a runner;
//! - `debug_hypothesis` (`debug.read`): a `debug_hypothesis` record, and the `debug-investigation` event;
//! - `debug_fix` (`debug.fork`): the fix's files in a fresh fork of the run, run to its end against the predicate; only
//!   a pass is offered (the `debug-investigation` event's `fix`, which the editor shows as a card).
//!
//! **One door for `debug_read`.** Every answer of it is judged when it is read, as the deny list and the names of secret
//! files are then: of a private file it gives no source, no values and no path, and a list that cannot be read is an
//! error. An agent reads only the sessions and runs of its own project. The user's own views ask nothing. A private text
//! that the program read into a variable of a normal file cannot be known by its path.
//!
//! The edit history (`history/*`) is not reachable from here: agents act on forks.

use super::fork::{RunEnd, Watch};
use super::fork_wire::forks;
use crate::host::Host;
use runstav::methods::Params;
use runstav::methods::debug_fork::{DebugFork, DebugForkAt, DebugForkChange, DebugForkUntil};
use runstav::methods::debug_runs::{DebugRunGet, DebugRunStop, DebugRunsList};
use runstav::methods::matrix::Action;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use stofn::caller::Caller;

/// What stands in the place of a private file's path.
pub(crate) const PRIVATE_FILE: &str = "a private file";

/// The user's deny list as it is now; an error while it cannot be read.
pub(crate) async fn private_list(
    deny: Option<norn::deny::SharedDeny>,
) -> villa::Result<Arc<norn::deny::DenyList>> {
    let deny = deny.ok_or_else(|| villa::Error::unavailable("the deny list is not ready yet"))?;
    deny.look()
        .await
        .search()
        .map_err(|e| villa::Error::unavailable(format!("the deny list cannot be read: {e}")))
}

/// Every file that V names: each `path`, and the `unsaved` files of a run.
fn named_in(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            for (key, v) in o {
                match (key.as_str(), v) {
                    ("path", Value::String(p)) => {
                        out.insert(p.clone());
                    }
                    ("unsaved", Value::Array(all)) => {
                        out.extend(all.iter().filter_map(|p| p.as_str().map(str::to_owned)));
                    }
                    _ => named_in(v, out),
                }
            }
        }
        Value::Array(all) => all.iter().for_each(|v| named_in(v, out)),
        _ => {}
    }
}

/// Of the files that V names, those that LIST or their own name keep private.
pub(crate) async fn private_in(
    list: Arc<norn::deny::DenyList>,
    v: &Value,
) -> villa::Result<BTreeSet<String>> {
    let mut named = BTreeSet::new();
    named_in(v, &mut named);
    crate::clock::blocking(move |b| {
        named.retain(|p| {
            let path = Path::new(p);
            let listed = list.refusal(b, path);
            norn::deny::why_private(b, path, listed).is_some()
        });
        named
    })
    .await
    .map_err(|e| villa::Error::invalid(e.to_string()))
}

fn touches(v: &Value, private: &BTreeSet<String>) -> bool {
    let mut named = BTreeSet::new();
    named_in(v, &mut named);
    !named.is_disjoint(private)
}

/// The private names of V give way to [`PRIVATE_FILE`], and no text stays beside one.
fn hide_names(v: &mut Value, private: &BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            if o.get("path")
                .and_then(Value::as_str)
                .is_some_and(|p| private.contains(p))
            {
                o.insert("path".into(), PRIVATE_FILE.into());
                if let Some(name) = o.get_mut("name") {
                    *name = PRIVATE_FILE.into();
                }
                if let Some(text) = o.get_mut("text") {
                    *text = Value::Null;
                }
            }
            for (key, v) in o.iter_mut() {
                if key == "unsaved" {
                    for p in v.as_array_mut().into_iter().flatten() {
                        if p.as_str().is_some_and(|p| private.contains(p)) {
                            *p = PRIVATE_FILE.into();
                        }
                    }
                } else {
                    hide_names(v, private);
                }
            }
        }
        Value::Array(all) => all.iter_mut().for_each(|v| hide_names(v, private)),
        _ => {}
    }
}

/// `debug_read`'s answer WHAT as an agent gets it when PRIVATE are the private files it names: no value of a stop or a
/// hit in one of them, and none of their names. RAN_PRIVATE: a fork's run stopped or probed in a private file.
pub(crate) fn hide(what: &str, v: &mut Value, private: &BTreeSet<String>, ran_private: bool) {
    if private.is_empty() && !ran_private {
        return;
    }
    match what {
        "sessions" => {
            for s in v["sessions"].as_array_mut().into_iter().flatten() {
                if touches(&s["stop"], private) {
                    s["stop"]["locals"] = Value::Null;
                }
            }
        }
        "run" => {
            for lane in v["lanes"].as_array_mut().into_iter().flatten() {
                if touches(lane, private) {
                    lane["hits"] = json!([]);
                }
            }
        }
        "stop" if touches(v, private) => {
            v["capture"]["scopes"] = json!([]);
            v["capture"]["description"] = Value::Null;
            v["heaps"] = json!([]);
        }
        "fork" if ran_private || touches(v, private) => {
            for key in ["locals", "value"] {
                if let Some(x) = v["now"].get_mut(key) {
                    *x = Value::Null;
                }
            }
            if let Some(lanes) = v.get_mut("lanes") {
                *lanes = json!([]);
            }
            if let Some(first) = v["matched"].get_mut("first") {
                *first = Value::Null;
            }
        }
        _ => {}
    }
    hide_names(v, private);
}

/// The hub's hypotheses so far: a new one's number.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A fix's run, at most (its predicate's time box).
pub const FIX_LIMIT: Duration = Duration::from_secs(120);

/// The matrix row that gates tool OP with ARGS.
pub fn action_of(op: &str, args: &Value) -> Option<Action> {
    Some(match op {
        // a heap graph of an expression evaluates it in the program: the same as `debug_live`'s evaluate
        "debug_read"
            if args.get("what").and_then(Value::as_str) == Some("heap")
                && args.get("expr").is_some_and(|e| !e.is_null()) =>
        {
            Action::DebugLiveEval
        }
        "debug_read" | "debug_hypothesis" => Action::DebugRead,
        "debug_start" => Action::DebugRun,
        "debug_probe" => Action::DebugProbe,
        "debug_fork" | "debug_fix" => Action::DebugFork,
        "debug_live" if args.get("op").and_then(Value::as_str) == Some("evaluate") => {
            Action::DebugLiveEval
        }
        "debug_live" => Action::DebugDrive,
        _ => return None,
    })
}

/// The agent read the session at stop READ; it is at NOW (none: running or gone). The user's step wins: a session
/// that moved on refuses the agent's.
pub fn still_at(session: &str, read: u64, now: Option<u64>) -> villa::Result<()> {
    match now {
        Some(e) if e == read => Ok(()),
        Some(e) => Err(villa::Error::invalid(format!(
            "session {session} moved on since stop {read} (it is at stop {e} now: the user's step wins); read it again"
        ))),
        None => Err(villa::Error::invalid(format!(
            "session {session} is not stopped (the user may have continued it); read it again"
        ))),
    }
}

/// What makes a fix pass: the watch its run keeps, and the probe value it must never show.
#[derive(Clone, Debug, PartialEq)]
pub struct Predicate {
    pub watch: Watch,
    pub not: Option<String>,
}

/// `debug_fix`'s predicate: `{exception: "path:line"}` or `{probe: "path:line", expr, not}`, paths relative to the
/// project.
pub fn predicate(v: &Value) -> villa::Result<Predicate> {
    let place = |s: &str| -> villa::Result<(String, u32)> {
        let (p, l) = s
            .rsplit_once(':')
            .ok_or_else(|| villa::Error::invalid(format!("{s:?} is not path:line")))?;
        let line = l
            .parse()
            .map_err(|_| villa::Error::invalid(format!("{s:?} is not path:line")))?;
        Ok((p.to_owned(), line))
    };
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    if let Some(at) = text("exception") {
        let (path, line) = place(at).map_err(|e| villa::Error::invalid(e.to_string()))?;
        return Ok(Predicate {
            watch: Watch::Exception { path, line },
            not: None,
        });
    }
    if let Some(at) = text("probe") {
        let (path, line) = place(at).map_err(|e| villa::Error::invalid(e.to_string()))?;
        let expr = text("expr")
            .ok_or_else(|| villa::Error::invalid("a probe predicate needs expr"))?
            .to_owned();
        let not = text("not")
            .ok_or_else(|| villa::Error::invalid("a probe predicate needs not"))?
            .to_owned();
        return Ok(Predicate {
            watch: Watch::Probe { path, line, expr },
            not: Some(not),
        });
    }
    Err(villa::Error::invalid(
        "a predicate is {exception: \"path:line\"} or {probe: \"path:line\", expr, not}",
    ))
}

/// Whether END (the fix's run) passes P: it exited 0 in time, the watched exception never came, and the probe never
/// showed the bad value.  The reason when it does not.
pub fn passes(p: &Predicate, end: &RunEnd) -> villa::Result<()> {
    if end.timed_out {
        return Err(villa::Error::invalid(
            "the run did not end within its time box",
        ));
    }
    if let Some((path, line)) = &end.exception_at {
        return Err(villa::Error::invalid(format!(
            "the exception is still raised at {path}:{line}"
        )));
    }
    if let Some(bad) = &p.not
        && end.probe_values.iter().any(|v| v == bad)
    {
        return Err(villa::Error::invalid(format!(
            "the probe still shows {bad}"
        )));
    }
    match end.exit {
        Some(0) => Ok(()),
        Some(c) => Err(villa::Error::invalid(format!(
            "the program exited with {c}"
        ))),
        None => Err(villa::Error::invalid("the program's exit code is unknown")),
    }
}

/// Whether session SID may remove a mark whose owner is OWNER (none: the user's): only its own.
pub fn may_remove(what: &str, owner: Option<&str>, sid: &str) -> villa::Result<()> {
    if owner == Some(sid) {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "{what} is not yours: only your own are removed"
        )))
    }
}

/// The `debug-investigation` data offering the fix ARGS (`debug_fix`'s) of session SID for ROOT, or why it is not
/// offered: only a run END that passes P is.
pub fn offer(
    p: &Predicate,
    end: &RunEnd,
    args: &Value,
    root: &str,
    sid: &str,
) -> villa::Result<Value> {
    passes(p, end)?;
    Ok(
        json!({"root": root, "fix": {"hypothesis": args.get("hypothesis"), "run": args.get("run"), "agent": sid,
              "passed": true, "files": args.get("files"), "predicate": args.get("predicate"), "exit": end.exit}}),
    )
}

fn arg<'a>(args: &'a Value, k: &str) -> villa::Result<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| villa::Error::invalid(format!("{k} is needed")))
}

/// The hub's side of session SID's debugger tool OP with ARGS.
pub async fn tool(f: &dyn Host, sid: &str, op: &'static str, args: Value) -> villa::Result<String> {
    let a = action_of(op, &args)
        .ok_or_else(|| villa::Error::invalid(format!("no debugger tool {op}")))?;
    let stages = eykt::stages::Stages::new(op, sid);
    f.gate(sid, op, a, &args).await?;
    stages.at("the matrix gate");
    let v = match op {
        "debug_read" => read(f, sid, &args).await?,
        "debug_probe" => probe(f, sid, &args).await?,
        "debug_fork" => fork(f, sid, &args).await?,
        "debug_live" => live(f, &args).await?,
        "debug_hypothesis" => hypothesis(f, sid, &args).await?,
        "debug_fix" => fix(f, sid, &args).await?,
        "debug_start" => run(f, sid, &args).await?,
        _ => return Err(villa::Error::invalid(format!("no debugger tool {op}"))),
    };
    stages.at("the tool's work");
    Ok(v.to_string())
}

/// `debug_start`: the configuration ARGS names (its id or its name) of ROOT, started on STAGE's debug job.
async fn run(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    let (root, named, stage) = (
        arg(args, "root")?,
        arg(args, "config")?,
        arg(args, "stage")?,
    );
    let caller = Caller {
        class: runstav::registry::Class::Agent,
        sid: Some(sid.to_owned()),
        job: None,
        conn_id: 0,
    };
    let listed = debug_method(f, &caller, "debug/configs", json!({"root": root})).await?;
    let found = listed["configs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == named || c["name"] == named)
        .and_then(|c| c["id"].as_str())
        .ok_or_else(|| villa::Error::invalid(format!("no configuration {named:?} in {root}")))?;
    let started = debug_method(
        f,
        &caller,
        "debug/start",
        json!({"root": root, "config": found, "on_runner": {"stage": stage}}),
    )
    .await?;
    match started.get("session") {
        Some(id) => Ok(json!({"debug_session": id})),
        None => Err(villa::Error::invalid(format!(
            "not started: the user must answer first: {}",
            started["needs"]
        ))),
    }
}

/// METHOD of the debug methods with PARAMS, for CALLER.
async fn debug_method(
    f: &dyn Host,
    caller: &Caller,
    method: &str,
    params: Value,
) -> villa::Result<Value> {
    let p = match method {
        "debug/configs" => serde_json::from_value(params).map(Params::DebugConfigs),
        _ => serde_json::from_value(params).map(Params::DebugStart),
    }
    .map_err(|e| villa::Error::invalid(e.to_string()))?;
    match super::wire::serve(f, caller, p).await {
        Ok(r) => r.map_err(|e| villa::Error::invalid(e.message)),
        Err(_) => Err(villa::Error::invalid("not a debug method")),
    }
}

/// Params P served by the recorded runs' methods.
async fn runs(f: &dyn Host, p: Params) -> villa::Result<Value> {
    let caller = Caller {
        class: runstav::registry::Class::Agent,
        sid: None,
        job: None,
        conn_id: 0,
    };
    match super::runs_wire::serve(f, &caller, p).await {
        Ok(r) => r.map_err(|e| villa::Error::invalid(e.message)),
        Err(_) => Err(villa::Error::invalid("not a recorded runs' method")),
    }
}

/// ROOT, when it is of session SID's project.
async fn mine<'a>(f: &dyn Host, sid: &str, root: &'a str) -> villa::Result<&'a str> {
    if f.same_project(sid, root).await {
        Ok(root)
    } else {
        Err(villa::Error::refused(
            "an agent reads only the debugger sessions and runs of its own project",
        ))
    }
}

/// `debug_read`: the answer of [`read_all`] through the one door.
async fn read(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    let what = arg(args, "what")?;
    let list = private_list(f.deny()).await?;
    let mut v = read_all(f, sid, args, &list).await?;
    // a fork's values may come from any place its run went
    let ran = match (what, v["run"].as_str()) {
        ("fork", Some(run)) => {
            let info = forks(f)?.recorded_on(run).await?;
            let paths = info.stops.iter().map(|s| &s.path);
            let paths = paths.chain(info.probes.iter().map(|p| &p.path));
            Value::Array(paths.map(|p| json!({"path": p})).collect())
        }
        _ => Value::Null,
    };
    let ran_private = !private_in(list.clone(), &ran).await?.is_empty();
    let private = private_in(list, &v).await?;
    hide(what, &mut v, &private, ran_private);
    if what == "run" {
        v["strip"] = json!(super::strip::rows(&v, 0, None));
    }
    Ok(v)
}

/// The recorded run RUN, its first COUNT stops.
async fn run_get(f: &dyn Host, run: &str, count: u32) -> villa::Result<Value> {
    let p = DebugRunGet {
        run: run.to_owned(),
        from: 0,
        count,
        current: None,
    };
    runs(f, Params::DebugRunGet(p)).await
}

/// What `debug_read` reads for session SID, before the door.
async fn read_all(
    f: &dyn Host,
    sid: &str,
    args: &Value,
    list: &Arc<norn::deny::DenyList>,
) -> villa::Result<Value> {
    let d = f.debug().debug()?;
    match arg(args, "what")? {
        "sessions" => {
            let mut all = Vec::new();
            for (id, parent) in d.list() {
                let Some(root) = d.root_of(&id) else { continue };
                if !f.same_project(sid, &root).await {
                    continue;
                }
                let stop = d.stop_of(&id);
                // judged by every frame, though only the first five are given
                let frames = json!(stop.as_ref().map(|s| &s.frames));
                let kept = !private_in(list.clone(), &frames).await?.is_empty();
                let stop = stop.map(|s| {
                    let locals = (!kept)
                        .then(|| s.scopes.first().and_then(|v| v.variables.clone()))
                        .flatten();
                    json!({
                        "epoch": s.epoch, "thread": s.thread, "reason": s.reason,
                        "frames": s.frames.iter().take(5).collect::<Vec<_>>(),
                        "locals": locals,
                    })
                });
                all.push(
                    json!({"debug_session": id, "parent": parent, "root": root, "stop": stop}),
                );
            }
            Ok(json!({"sessions": all}))
        }
        "runs" => {
            runs(
                f,
                Params::DebugRunsList(DebugRunsList {
                    root: mine(f, sid, arg(args, "root")?).await?.to_owned(),
                    limit: args.get("limit").and_then(Value::as_u64).map(|n| n as u32),
                    cursor: args
                        .get("cursor")
                        .and_then(Value::as_str)
                        .and_then(|c| runstav::types::Cursor::new(c.to_owned()).ok()),
                }),
            )
            .await
        }
        "run" => {
            let v = run_get(f, arg(args, "run")?, 200).await?;
            mine(f, sid, v["run"]["root"].as_str().unwrap_or_default()).await?;
            Ok(v)
        }
        "stop" => {
            let of = run_get(f, arg(args, "run")?, 0).await?;
            mine(f, sid, of["run"]["root"].as_str().unwrap_or_default()).await?;
            runs(
                f,
                Params::DebugRunStop(DebugRunStop {
                    run: arg(args, "run")?.to_owned(),
                    stop: args
                        .get("stop")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| villa::Error::invalid("stop is needed"))?,
                    file: None,
                }),
            )
            .await
        }
        "fork" => {
            let v = forks(f)?.view(arg(args, "fork")?)?;
            mine(f, sid, v["root"].as_str().unwrap_or_default()).await?;
            Ok(v)
        }
        "heap" => {
            let session = arg(args, "debug_session")?;
            let root = d.root_of(session).unwrap_or_default();
            mine(f, sid, &root).await?;
            let stop = d.stop_of(session);
            // a graph holds values, and an expression runs in the program: judged before either
            let frames = json!(stop.as_ref().map(|s| &s.frames));
            if !private_in(list.clone(), &frames).await?.is_empty() {
                return Err(villa::Error::refused(
                    "the program is stopped in a private file: its values are not read",
                ));
            }
            let epoch = stop.map(|s| s.epoch);
            let frame = args.get("frame").and_then(Value::as_i64);
            let g = super::heap::read(
                d,
                session,
                frame,
                args.get("expr").and_then(Value::as_str),
                Default::default(),
            )
            .await?;
            Ok(json!({"debug_session": session, "epoch": epoch, "graph": g}))
        }
        w => Err(villa::Error::invalid(format!(
            "debug op=read reads sessions, runs, run, stop, fork or heap, not {w}"
        ))),
    }
}

async fn probe(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    let d = f.debug().debug()?;
    let root = arg(args, "root")?;
    let line = || {
        args.get("line")
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l).ok())
            .ok_or_else(|| villa::Error::invalid("line is needed"))
    };
    match arg(args, "op")? {
        "probe" => {
            let rec = d
                .records()
                .ok_or_else(|| villa::Error::invalid("runs are not recorded"))?;
            let (path, line, expr) = (
                arg(args, "path")?.to_owned(),
                line()?,
                arg(args, "expr")?.to_owned(),
            );
            let who = sid.to_owned();
            let (path, id) = on_probes(rec, root, move |s| {
                let (path, id) = s.apply(super::probes::Op::Add { path, line, expr })?;
                let id = id.ok_or_else(|| villa::Error::invalid("no probe was added"))?;
                s.mark(&id, &who)?;
                Ok::<_, villa::Error>((path, id))
            })
            .await??;
            d.probes_changed(root, &path).await;
            probes_event(f, root).await;
            Ok(json!({"probe": id}))
        }
        "breakpoint" => {
            let v = d
                .breakpoints(
                    root,
                    Some(super::breakpoints::Op::Add {
                        path: arg(args, "path")?.to_owned(),
                        line: line()?,
                        column: None,
                        enabled: true,
                        condition: None,
                        hit: None,
                        log: None,
                    }),
                    None,
                )
                .await;
            let id = v
                .get("added")
                .and_then(Value::as_u64)
                .ok_or_else(|| villa::Error::invalid("that line has a breakpoint already"))?;
            d.mark_breakpoint(root, id, sid).await;
            Ok(json!({"breakpoint": format!("b{id}")}))
        }
        "remove" => {
            let id = arg(args, "id")?;
            if let Some(n) = id.strip_prefix('b').and_then(|n| n.parse::<u64>().ok()) {
                may_remove(
                    &format!("breakpoint {id}"),
                    d.breakpoint_owner(root, n).await.as_deref(),
                    sid,
                )?;
                d.breakpoints(root, Some(super::breakpoints::Op::Remove { id: n }), None)
                    .await;
                return Ok(json!({"removed": id}));
            }
            let rec = d
                .records()
                .ok_or_else(|| villa::Error::invalid("runs are not recorded"))?;
            let (pid, who) = (id.to_owned(), sid.to_owned());
            let path = on_probes(rec, root, move |s| {
                may_remove(
                    &format!("probe {pid}"),
                    s.list()
                        .iter()
                        .find(|p| p.id == pid)
                        .and_then(|p| p.agent.as_deref()),
                    &who,
                )?;
                s.apply(super::probes::Op::Remove { id: pid })
                    .map(|(p, _)| p)
            })
            .await??;
            d.probes_changed(root, &path).await;
            probes_event(f, root).await;
            Ok(json!({"removed": id}))
        }
        o => Err(villa::Error::invalid(format!(
            "debug op=probe does probe, breakpoint or remove, not {o}"
        ))),
    }
}

/// F on ROOT's probes in REC, on a blocking thread (the probes' file is read there on first use).
async fn on_probes<R: Send + 'static>(
    rec: std::sync::Arc<super::record::Records>,
    root: &str,
    f: impl FnOnce(&mut super::probes::Probes) -> R + Send + 'static,
) -> villa::Result<R> {
    let root = root.to_owned();
    crate::clock::blocking(move |b| rec.probes(b, &root, f)).await
}

/// ROOT's probes changed by an agent: the editors draw them again (`debug-probes`, `debug/probe/op`'s answer).
async fn probes_event(f: &dyn Host, root: &str) {
    let Some(rec) = f.debug().debug().ok().and_then(|d| d.records()) else {
        return;
    };
    let Ok(probes) = on_probes(rec, root, |s| {
        s.list()
            .iter()
            .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
            .collect::<Vec<Value>>()
    })
    .await
    else {
        return;
    };
    f.broadcast("debug-probes", json!({"root": root, "probes": probes}));
}

async fn fork(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    let at: DebugForkAt = serde_json::from_value(args.get("at").cloned().unwrap_or(Value::Null))
        .map_err(|e| villa::Error::invalid(format!("at: {e}")))?;
    let change: Option<DebugForkChange> = match args.get("change") {
        Some(c) => Some(
            serde_json::from_value(c.clone())
                .map_err(|e| villa::Error::invalid(format!("change: {e}")))?,
        ),
        None => None,
    };
    if change.as_ref().is_some_and(|c| c.code) {
        return Err(villa::Error::invalid(
            "an agent's code what-if is a fix: debug op=fix",
        ));
    }
    let until: Option<DebugForkUntil> = match args.get("until") {
        Some(u) => Some(
            serde_json::from_value(u.clone())
                .map_err(|e| villa::Error::invalid(format!("until: {e}")))?,
        ),
        None => None,
    };
    let p = DebugFork {
        run: arg(args, "run")?.to_owned(),
        at,
        change,
        until,
        confirm: false,
        anyway: false,
        inputs: vec![],
    };
    let v = super::fork_wire::serve(f, Params::DebugFork(p))
        .await
        .map_err(|e| e.message)
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    if let Some(id) = v.get("fork").and_then(Value::as_str) {
        forks(f)?.mark(id, sid);
        return Ok(
            json!({"fork": id, "then": "debug op=read what=fork for its view once it is done"}),
        );
    }
    if let Some(q) = v.get("ask").and_then(Value::as_str) {
        return Err(villa::Error::invalid(format!(
            "{q}: only the user can say yes to that"
        )));
    }
    Err(villa::Error::invalid(
        "the run's configuration needs an input or trust only the user can give (`drgnx trust add PATH`)",
    ))
}

async fn live(f: &dyn Host, args: &Value) -> villa::Result<Value> {
    let d = f.debug().debug()?;
    let session = arg(args, "debug_session")?;
    let read = args
        .get("epoch")
        .and_then(Value::as_u64)
        .ok_or_else(|| villa::Error::invalid("epoch is needed"))?;
    let stop = d.stop_of(session);
    still_at(session, read, stop.as_ref().map(|s| s.epoch))?;
    let stop = stop.ok_or_else(|| villa::Error::invalid("not stopped"))?;
    let t = Some(stop.thread);
    let op = match arg(args, "op")? {
        "evaluate" => {
            let h = d
                .session(session)
                .ok_or_else(|| villa::Error::invalid("no such session"))?;
            let r = h
                .request(
                    "evaluate",
                    json!({"expression": arg(args, "expr")?, "frameId": stop.frame, "context": "repl"}),
                )
                .await?;
            return Ok(json!({"result": r.get("result"), "type": r.get("type")}));
        }
        "continue" => super::session::Op::Continue { thread: t },
        "next" => super::session::Op::Next { thread: t },
        "step-in" => super::session::Op::StepIn { thread: t },
        "step-out" => super::session::Op::StepOut { thread: t },
        o => {
            return Err(villa::Error::invalid(format!(
                "debug op=live does evaluate, continue, next, step-in or step-out, not {o}"
            )));
        }
    };
    // checked again at the last moment: a step of the user's in between wins
    still_at(session, read, d.stop_of(session).map(|s| s.epoch))?;
    d.control(session, op).await?;
    Ok(json!({"done": true}))
}

async fn hypothesis(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    let root = arg(args, "root")?.to_owned();
    let title = arg(args, "title")?.to_owned();
    let state = arg(args, "state")?.to_owned();
    let evidence: Vec<String> = args
        .get("evidence")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(str::to_owned))
        .collect();
    let id = match args.get("id").and_then(Value::as_str) {
        Some(i) => i.to_owned(),
        None => format!(
            "{sid}-h{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
        ),
    };
    // an outside agent writes as its own id, class `ext`; a session as `agent:SID`
    let (actor, class) = if vitni::coord::is_ext(sid) {
        (sid.to_owned(), urdr::graph::Class::Ext)
    } else {
        (format!("agent:{sid}"), urdr::graph::Class::Agent)
    };
    let tm = urdr::graph::TxMeta {
        session: Some(sid.to_owned()),
        ..urdr::graph::TxMeta::new(actor, class, "mcp:debug_hypothesis")
    };
    let (i, s, r, t, st, ev) = (
        id.clone(),
        sid.to_owned(),
        root.clone(),
        title.clone(),
        state.clone(),
        evidence.clone(),
    );
    let eid = f
        .writer()
        .db
        .write(tm, move |tx| {
            norn::write::debug::hypothesis(tx, &i, &s, &r, &t, &st, &ev)
        })
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    f.broadcast(
        "debug-investigation",
        json!({"root": root, "hypothesis": {"id": id, "record": eid, "title": title, "state": state,
               "evidence": evidence, "agent": sid}}),
    );
    Ok(json!({"hypothesis": id}))
}

async fn fix(f: &dyn Host, sid: &str, args: &Value) -> villa::Result<Value> {
    arg(args, "hypothesis")?;
    let run = arg(args, "run")?.to_owned();
    let p = predicate(args.get("predicate").unwrap_or(&Value::Null))?;
    let files: Vec<(String, String)> = args
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| {
            Some((
                x.get("path")?.as_str()?.to_owned(),
                x.get("text")?.as_str()?.to_owned(),
            ))
        })
        .collect();
    if files.is_empty() {
        return Err(villa::Error::invalid("a fix changes at least one file"));
    }
    let info = forks(f)?
        .recorded_on(&run)
        .await
        .map_err(|_| villa::Error::invalid(format!("no recorded run {run}")))?;
    let resolved = super::fork_wire::resolved_for(f, &info).await?;
    let end = forks(f)?
        .check_fix(&run, resolved, &files, p.watch.clone(), FIX_LIMIT)
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    // only a fix that passed in a fresh fork is offered: the editor shows it as a card
    match offer(&p, &end, args, &info.root, sid) {
        Err(why) => Ok(json!({"passed": false, "why": why.message(), "offered": false})),
        Ok(data) => {
            f.broadcast("debug-investigation", data);
            Ok(json!({"passed": true, "offered": true}))
        }
    }
}
