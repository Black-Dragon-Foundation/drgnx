//! What the debugger's view asks (`debug/state`, `debug/stack`, `debug/children`, `debug/evaluate`,
//! `debug/set-value`, `debug/watch`). The state is the session's: these read it and ask the adapter. Every list is a
//! page and every text is cut, so a program with a very large value holds no view and fills no line.

use super::host::Host;
use super::session::{Handle, Op, Stop};
use runstav::methods::Params;
use runstav::methods::debug as w;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};

/// How many threads, watches and children an answer has at most.
const THREADS: usize = 256;
const CHILDREN: usize = 100;
/// The longest text of a value or a name, in characters.
const TEXT: usize = 1000;

fn text(v: &Value, key: &str) -> String {
    let s = v.get(key).and_then(Value::as_str).unwrap_or_default();
    s.chars().take(TEXT).collect()
}

fn number(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// A `Variable` of the adapter as the wire has it.
fn child(v: &Value) -> w::DebugChild {
    w::DebugChild {
        name: text(v, "name"),
        value: text(v, "value"),
        ty: Some(text(v, "type")).filter(|t| !t.is_empty()),
        reference: Some(number(v, "variablesReference")).filter(|r| *r > 0),
        memory: v["memoryReference"].as_str().map(str::to_owned),
        expr: Some(text(v, "evaluateName")).filter(|e| !e.is_empty()),
    }
}

fn point(v: &Value) -> w::DebugPoint {
    w::DebugPoint {
        id: v["id"].as_u64().unwrap_or(0),
        line: u32::try_from(number(v, "line")).unwrap_or(0),
        column: v["column"].as_u64().and_then(|c| u32::try_from(c).ok()),
        enabled: v["enabled"].as_bool().unwrap_or(true),
        condition: v["condition"].as_str().map(str::to_owned),
        log: v["log"].as_str().map(str::to_owned),
        hit: v["hit"].as_str().map(str::to_owned),
        triggered_by: v["triggered_by"].as_u64(),
        waiting: v["waiting"].as_bool() == Some(true),
    }
}

fn frame(v: &Value) -> w::DebugStackFrame {
    w::DebugStackFrame {
        id: number(v, "id"),
        name: text(v, "name"),
        path: v["source"]["path"].as_str().map(str::to_owned),
        line: u32::try_from(number(v, "line")).unwrap_or(0),
        instruction: v["instructionPointerReference"].as_str().map(str::to_owned),
        source: v["source"]["sourceReference"].as_i64().filter(|r| *r > 0),
    }
}

pub(crate) fn stop(s: &Stop) -> w::DebugStop {
    let scopes = s.scopes.iter().take(32).map(|scope| w::DebugScope {
        name: text(&scope.scope, "name"),
        reference: number(&scope.scope, "variablesReference"),
        expensive: scope.variables.is_none(),
        variables: scope
            .variables
            .iter()
            .flatten()
            .take(CHILDREN)
            .map(child)
            .collect(),
    });
    w::DebugStop {
        epoch: s.epoch,
        thread: s.thread,
        reason: s.reason.chars().take(TEXT).collect(),
        threads: s
            .threads
            .iter()
            .take(THREADS)
            .map(|t| w::DebugThread {
                id: number(t, "id"),
                name: text(t, "name"),
            })
            .collect(),
        frames: s.frames.iter().take(256).map(frame).collect(),
        total_frames: s.total_frames,
        frame: s.frame,
        scopes: scopes.collect(),
        exception: exception(s),
    }
}

/// The exception card of S, while the thread that raised it is the shown one.
fn exception(s: &Stop) -> Option<w::DebugException> {
    let raised = s.exception.as_ref()?["threadId"].as_i64();
    if raised != Some(s.thread) {
        return None;
    }
    let card = crate::exception_card(s);
    let cut = |t: String| t.chars().take(TEXT).collect::<String>();
    let kind = [text(&card, "type"), text(&card, "id")]
        .into_iter()
        .find(|t| !t.is_empty());
    Some(w::DebugException {
        ty: kind.map(cut),
        message: cut(text(&card, "message")),
    })
}

fn error(e: villa::Error) -> Error {
    let code = match e.kind() {
        villa::Kind::Invalid | villa::Kind::Conflict | villa::Kind::NotFound => {
            ErrorCode::InvalidParams
        }
        _ => ErrorCode::Internal,
    };
    Error::new(code, e.message().to_owned())
}

fn session(front: &dyn Host, id: &str) -> Result<Handle, Error> {
    let d = front.debug().debug().map_err(error)?;
    d.session(id)
        .ok_or_else(|| Error::new(ErrorCode::InvalidParams, "the session has ended"))
}

/// The stop of the session ID, which must be the one of EPOCH.
fn stopped(front: &dyn Host, id: &str, epoch: Option<u64>) -> Result<Stop, Error> {
    let d = front.debug().debug().map_err(error)?;
    let stop = d.stop_of(id).filter(|s| epoch.is_none_or(|e| s.epoch == e));
    stop.ok_or_else(|| Error::new(ErrorCode::InvalidParams, "the program ran on since"))
}

async fn state(front: &dyn Host, p: w::DebugStateOf) -> Result<w::DebugStateList, Error> {
    let d = front.debug().debug().map_err(error)?;
    d.loaded().await;
    let sessions: Vec<_> = d.snapshot(&p.root).into_iter().take(64).collect();
    // the exception filters each running adapter offers, once per adapter type
    let mut filters: Vec<w::DebugExceptionFilter> = vec![];
    for s in &sessions {
        let Some(offered) = s.caps["exceptionBreakpointFilters"].as_array() else {
            continue;
        };
        if filters.iter().any(|f| f.adapter == s.adapter) {
            continue;
        }
        let on = d
            .filters_on(&p.root, &s.adapter, &s.caps)
            .map_err(|e| error(e.into()))?;
        let conditions = d
            .filter_conditions(&p.root, &s.adapter)
            .map_err(|e| error(e.into()))?;
        for f in offered.iter().take(32) {
            let filter = text(f, "filter");
            filters.push(w::DebugExceptionFilter {
                adapter: s.adapter.clone(),
                label: Some(text(f, "label"))
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| filter.clone()),
                on: on.contains(&filter),
                condition: conditions.get(&filter).cloned(),
                takes_condition: crate::breakpoints::takes_condition(&s.caps, &filter),
                filter,
            });
        }
    }
    let (functions, files) = d.bp_lists(&p.root).map_err(|e| error(e.into()))?;
    Ok(w::DebugStateList {
        functions: functions
            .iter()
            .take(256)
            .map(|f| w::DebugFunctionPoint {
                name: text(f, "name"),
                condition: f["condition"].as_str().map(str::to_owned),
            })
            .collect(),
        filters,
        sessions: sessions
            .into_iter()
            .map(|s| w::DebugSession {
                id: s.id,
                name: s.name,
                state: s.state.to_owned(),
                adapter: s.adapter,
                attach: s.attach,
                stop: s.stop.as_ref().map(stop),
            })
            .collect(),
        watches: d.watches(&p.root).map_err(|e| error(e.into()))?,
        breakpoints: files
            .into_iter()
            .take(256)
            .map(|(path, list)| w::DebugFilePoints {
                path,
                points: list.iter().take(256).map(point).collect(),
            })
            .collect(),
    })
}

/// This user's processes, newest first: what the process picker offers.
async fn processes(p: w::DebugProcessesOf) -> Result<w::DebugProcessList, Error> {
    let query = p.query.unwrap_or_default().to_lowercase();
    let all = crate::clock::blocking(stofn::peer::own_processes)
        .await
        .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
    let mut found: Vec<_> = all
        .into_iter()
        .filter(|p| {
            query.is_empty()
                || p.name.to_lowercase().contains(&query)
                || p.command.to_lowercase().contains(&query)
        })
        .collect();
    found.sort_by_key(|p| std::cmp::Reverse(p.pid));
    Ok(w::DebugProcessList {
        processes: found
            .into_iter()
            .take(256)
            .map(|p| w::DebugProcess {
                pid: p.pid,
                name: p.name,
                command: p.command.chars().take(TEXT).collect(),
            })
            .collect(),
    })
}

async fn stack(front: &dyn Host, p: w::DebugStack) -> Result<w::DebugStackPage, Error> {
    let thread = stopped(front, &p.session, Some(p.epoch))?.thread;
    let more = session(front, &p.session)?
        .more_frames(p.epoch, thread)
        .await
        .map_err(error)?;
    Ok(w::DebugStackPage {
        frames: more.iter().take(256).map(frame).collect(),
    })
}

async fn children(front: &dyn Host, p: w::DebugChildren) -> Result<w::DebugChildList, Error> {
    let epoch = stopped(front, &p.session, p.epoch)?.epoch;
    let start = p.start.unwrap_or(0) as usize;
    let args = json!({"variablesReference": p.reference, "start": start, "count": CHILDREN});
    let all = session(front, &p.session)?
        .variables_with(epoch, args)
        .await
        .map_err(error)?;
    // an adapter without paging answers every child from the first
    let skip = if all.len() > CHILDREN { start } else { 0 };
    Ok(w::DebugChildList {
        variables: all.iter().skip(skip).take(CHILDREN).map(child).collect(),
    })
}

fn console_line(n: u64, l: &Value) -> w::DebugLine {
    let small = |v: &Value| u32::try_from(v.as_u64().unwrap_or(0)).unwrap_or(0);
    let list = |k: &str| l[k].as_array().map_or(&[][..], Vec::as_slice);
    let run = |r: &Value| Some((small(&r[0]), small(&r[1]), r[2].as_str()?.to_owned()));
    w::DebugLine {
        n,
        text: text(l, "text"),
        category: text(l, "category"),
        count: u32::try_from(number(l, "count")).unwrap_or(1),
        runs: list("runs").iter().filter_map(run).collect(),
        depth: small(&l["depth"]),
        group: l["group"].as_u64(),
        collapsed: l["collapsed"] == true,
        within: list("within").iter().filter_map(Value::as_u64).collect(),
        time: l["time"].as_u64().unwrap_or(0),
        path: l["source"]["path"].as_str().map(str::to_owned),
        line: l["source"]["line"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok()),
    }
}

fn console(front: &dyn Host, p: w::DebugConsole) -> Result<w::DebugConsoleLines, Error> {
    let d = front.debug().debug().map_err(error)?;
    let (lines, next) = d.console_since(&p.session, p.since.unwrap_or(0), 256);
    Ok(w::DebugConsoleLines {
        lines: lines
            .into_iter()
            .map(|(n, l)| console_line(n, &l))
            .collect(),
        next,
    })
}

async fn evaluate(front: &dyn Host, p: w::DebugEvaluate) -> Result<w::DebugEvaluated, Error> {
    let d = front.debug().debug().map_err(error)?;
    let at = d.stop_of(&p.session);
    let mut args = json!({"expression": p.expr, "context": p.context});
    if let Some(frame) = p.frame.or(at.as_ref().map(|s| s.frame)) {
        args["frameId"] = json!(frame);
    }
    let got = session(front, &p.session)?
        .request("evaluate", args)
        .await
        .map_err(error)?;
    Ok(w::DebugEvaluated {
        result: text(&got, "result"),
        ty: Some(text(&got, "type")).filter(|t| !t.is_empty()),
        reference: Some(number(&got, "variablesReference")).filter(|r| *r > 0),
        epoch: at.map(|s| s.epoch),
    })
}

async fn set_value(front: &dyn Host, p: w::DebugSetValue) -> Result<w::DebugValue, Error> {
    stopped(front, &p.session, Some(p.epoch))?;
    let args = json!({"variablesReference": p.reference, "name": p.name, "value": p.value});
    let got = session(front, &p.session)?
        .request("setVariable", args)
        .await
        .map_err(error)?;
    // the stop's variables are read again: the state has the new value, and what follows from it
    let d = front.debug().debug().map_err(error)?;
    if let Some(frame) = d.stop_of(&p.session).map(|s| s.frame) {
        d.control(
            &p.session,
            Op::Select {
                thread: None,
                frame,
            },
        )
        .await
        .map_err(error)?;
    }
    Ok(w::DebugValue {
        value: text(&got, "value"),
    })
}

async fn watch(front: &dyn Host, p: w::DebugWatch) -> Result<w::DebugWatchList, Error> {
    let d = front.debug().debug().map_err(error)?;
    d.loaded().await;
    let mut list = d.watches(&p.root).map_err(|e| error(e.into()))?;
    let bad = || Error::new(ErrorCode::InvalidParams, "no such watch");
    let at = p.index.map(|i| i as usize);
    let expr = p.expr.map(|e| e.chars().take(TEXT).collect::<String>());
    match (p.op.as_str(), at, expr) {
        ("add", _, Some(expr)) if list.len() < THREADS => list.push(expr),
        ("edit", Some(i), Some(expr)) => *list.get_mut(i).ok_or_else(bad)? = expr,
        ("remove", Some(i), _) if i < list.len() => {
            list.remove(i);
        }
        ("move", Some(i), _) if i < list.len() => {
            let to = (p.to.ok_or_else(bad)? as usize).min(list.len() - 1);
            let moved = list.remove(i);
            list.insert(to, moved);
        }
        _ => return Err(bad()),
    }
    d.set_watches(&p.root, list.clone())
        .map_err(|e| error(e.into()))?;
    Ok(w::DebugWatchList { expressions: list })
}

fn answer<T: serde::Serialize>(r: Result<T, Error>) -> Result<Value, Error> {
    r.map(|v| json!(v))
}

/// The method of PARAMS, or PARAMS back when they are not one of these.
pub async fn serve(front: &dyn Host, params: Params) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match params {
        Params::DebugState(p) => answer(state(front, p).await),
        Params::DebugStack(p) => answer(stack(front, p).await),
        Params::DebugProcesses(p) => answer(processes(p).await),
        Params::DebugChildren(p) => answer(children(front, p).await),
        Params::DebugEvaluate(p) => answer(evaluate(front, p).await),
        Params::DebugConsole(p) => answer(console(front, p)),
        Params::DebugSetValue(p) => answer(set_value(front, p).await),
        Params::DebugWatch(p) => answer(watch(front, p).await),
        p => return Err(Box::new(p)),
    })
}
