//! `debug/origin` (runstav `methods::debug_origin`): a trail started on a task, its levels sent as `debug-origin`
//! events with the card (`origin::rows`).  The replay is D2's sealed fork ([`ForkReplay`], set when the hub binds);
//! the static candidates read the files from the run's launch snapshot (the stop's file and its stack's).

use super::BoxFut;
use super::origin::{self, Link, Replay};
use super::record::Runs;
use crate::host::Host;
use runstav::methods::Params;
use runstav::methods::debug_origin::{DebugOrigin, DebugOriginStarted};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use stofn::caller::Caller;

/// The hub's trails: the replay they use.
#[derive(Default)]
pub struct Origins {
    replay: OnceLock<Arc<dyn Replay>>,
    next: AtomicU64,
}

impl Origins {
    /// The replay trails use (D2's forks).
    pub fn set_replay(&self, r: Arc<dyn Replay>) {
        annall::done(self.replay.set(r), "origin_wire");
    }
}

/// D2's sealed forks as the trails' replay: the run replayed to the stop in a trace's tree with the tracer in it
/// (`fork_wire::trace`), its records read back as the project's; the tree goes with the guard.
pub struct ForkReplay {
    pub front: Weak<dyn Host>,
}

impl Replay for ForkReplay {
    fn trace(
        &self,
        run: &str,
        stop: u64,
        watch: Vec<String>,
    ) -> BoxFut<'static, villa::Result<origin::Traced>> {
        let (front, run) = (self.front.upgrade(), run.to_owned());
        Box::pin(async move {
            let front = front
                .ok_or("the hub is stopping")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let no_run = || villa::Error::invalid(format!("no recorded run {run}"));
            let rec = front.debug().debug()?.records().ok_or_else(no_run)?;
            let at = run.clone();
            let root = crate::clock::blocking(move |b| rec.run(b, &at))
                .await?
                .map(|i| PathBuf::from(i.root))
                .ok_or_else(no_run)?;
            let languages = super::wire::languages(&*front);
            let tree = super::fork_wire::trace(
                front,
                run,
                stop,
                move |t: &Path| origin::trace_env(t, &watch),
                origin::trace_files(&languages),
                vec![],
            )
            .await?;
            let (path, root2) = (tree.path.clone(), root);
            let got = crate::clock::blocking(move |b| origin::read_trace(b, &path, &root2))
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            drop(tree);
            got
        })
    }

    fn probe(
        &self,
        run: &str,
        stop: u64,
        probes: Vec<super::record::RunProbe>,
    ) -> BoxFut<'static, villa::Result<Vec<super::record::RunHit>>> {
        let (front, run) = (self.front.upgrade(), run.to_owned());
        Box::pin(async move {
            let front = front
                .ok_or("the hub is stopping")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let tree = super::fork_wire::trace(front, run, stop, |_: &Path| vec![], vec![], probes)
                .await?;
            Ok(tree.hits.clone())
        })
    }
}

fn err(code: ErrorCode, message: impl ToString) -> Error {
    Error::new(code, message.to_string())
}

/// The files the static candidates are looked for in: the stop's and those of its stack, as they ran.
fn sources(
    b: &saman::Blocking,
    rec: &super::record::Records,
    run: &str,
    stop: u64,
) -> Vec<(String, String)> {
    let Ok(past) = rec.past_stop(b, run, stop, None) else {
        return Vec::new();
    };
    let mut paths: Vec<String> = past["source"]["path"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    for f in past["capture"]["frames"].as_array().into_iter().flatten() {
        if let Some(p) = f["source"]["path"].as_str()
            && p.ends_with(".py")
            && !paths.iter().any(|q| q == p)
        {
            paths.push(p.to_owned());
        }
    }
    paths
        .into_iter()
        .filter_map(|p| {
            let v = rec.past_stop(b, run, stop, Some(&p)).ok()?;
            let text = v["source"]["text"].as_str()?.to_owned();
            Some((p, text))
        })
        .collect()
}

async fn start(front: &dyn Host, p: DebugOrigin) -> Result<DebugOriginStarted, Error> {
    let origins = &front.debug().origins;
    let rec = front
        .debug()
        .debug()
        .map_err(|e| err(ErrorCode::Internal, e))?
        .records()
        .ok_or_else(|| err(ErrorCode::Internal, "runs are not recorded"))?;
    let (r2, at, stop) = (rec.clone(), p.run.clone(), p.stop);
    let n = crate::clock::blocking(move |b| -> villa::Result<Value> {
        r2.past_stop(b, &at, stop, None)?;
        r2.get(b, &at, 0, 1)
    })
    .await
    .map_err(|e| err(ErrorCode::Internal, e))?
    .map_err(|e| err(ErrorCode::InvalidParams, e))?;
    let replay = origins.replay.get().cloned().ok_or_else(|| {
        err(
            ErrorCode::Internal,
            "the hub is not ready to replay a run yet",
        )
    })?;
    let id = format!("o{}", origins.next.fetch_add(1, Ordering::Relaxed) + 1);
    let editors = front.sink();
    let base = json!({"origin": id, "run": p.run, "stop": p.stop, "expr": p.expr,
                      "n": n["run"]["n"].as_u64().unwrap_or(0)});
    let send = move |mut v: Value| {
        v["rows"] = serde_json::to_value(origin::rows(&v)).unwrap_or(Value::Null);
        editors.broadcast("debug-origin", v, None);
    };
    let (run, stop, expr, depth) = (
        p.run.clone(),
        p.stop,
        p.expr.clone(),
        p.depth.unwrap_or(origin::DEPTH_MAX),
    );
    let set = front.parsers().current();
    crate::clock::spawn("debug:origin", async move {
        let mut links: Vec<Link> = Vec::new();
        let mut level = 1u64;
        let mut first = base.clone();
        first["state"] = json!("tracing");
        first["level"] = json!(1);
        send(first);
        // the run's files as they ran: read once, on a blocking thread (a recorded run does not change)
        let (r2, at) = (rec.clone(), run.clone());
        let files = crate::clock::blocking(move |b| sources(b, &r2, &at, stop))
            .await
            .unwrap_or_default();
        let src = || files.clone();
        let r = origin::trail(
            &set,
            replay.as_ref(),
            &origin::Ask {
                run: &run,
                stop,
                question: &expr,
                depth,
            },
            src,
            |found| {
                links.extend(found.iter().cloned());
                level += 1;
                let mut v = base.clone();
                v["state"] = json!("tracing");
                v["level"] = json!(level);
                v["links"] = json!(links.iter().map(origin::link_json).collect::<Vec<_>>());
                send(v);
            },
        )
        .await;
        let mut v = base.clone();
        match r {
            Ok(t) => {
                v["state"] = json!("done");
                v["links"] = json!(t.links.iter().map(origin::link_json).collect::<Vec<_>>());
                if let Some(n) = t.note {
                    v["note"] = json!(n);
                }
            }
            Err(e) => {
                v["state"] = json!("failed");
                v["why"] = json!(e.message());
                v["links"] = json!(links.iter().map(origin::link_json).collect::<Vec<_>>());
            }
        }
        send(v);
    });
    Ok(DebugOriginStarted { origin: id })
}

/// P served by `debug/origin`, or handed back.
pub async fn serve(
    front: &dyn Host,
    _caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match p {
        Params::DebugOrigin(p) => start(front, p).await.map(|v| json!(v)),
        other => return Err(Box::new(other)),
    })
}
