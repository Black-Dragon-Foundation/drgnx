//! The service's side of the hub's own job calls ([`crate::port::calls`]), over the service's runner.

use crate::exec::{Runner, ends};
use crate::port::{calls, wire_of};
use crate::runners::queue::{Machine, Moved};
use runstav::service::{Service, ServiceState};
use runstav::wire::{Error, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[cfg(test)]
mod tests;

/// The bytes of a log that [`calls::LOG_HEAD`] reads its 3 lines from.
const HEAD_BYTES: u64 = 4096;

/// The answer of METHOD with PARAMS; none when it is no call of this file. A runner that is not open answers
/// `unavailable`: never "no job".
pub async fn serve(r: &Runner, method: &str, params: Value) -> Option<Result<Value, Error>> {
    let ours = [
        calls::GET,
        calls::DONE,
        calls::LIVE,
        calls::ENDED,
        calls::STOP,
        calls::PROCESS_GONE,
        calls::BUSY_IN_TREE,
        calls::SETTLED,
        calls::OWED_ENDS,
        calls::SLOTS,
        calls::LOG_HEAD,
        calls::MOVED,
        calls::EVIDENCE,
        calls::NO_EVIDENCE,
        calls::META,
        calls::PREFER,
        calls::MOVE,
        calls::RESTART_ON,
        calls::STATUS,
    ];
    if !ours.contains(&method) {
        return None;
    }
    // why nothing runs: the runners are down, or their queue could not be opened yet
    let shut = r.down().map(str::to_owned).or_else(|| r.closed());
    // `status` answers for such a runner: it is where the reason belongs
    if method == calls::STATUS
        && let Some(why) = &shut
    {
        let mut degraded: Vec<_> = r.store_missing().into_iter().collect();
        degraded.push(runstav::methods::hub::Degraded {
            part: "runners".into(),
            kind: "down".into(),
            why: why.clone(),
        });
        return Some(answer(calls::Status {
            busy: Vec::new(),
            degraded,
        }));
    }
    if !r.is_open() || r.down().is_some() {
        // nothing was done: the call may be sent again
        let mut away = Error::unavailable(Service::Runners, ServiceState::Backoff, false, None);
        if let Some(why) = shut {
            away.message = format!("{} The runners are down: {why}", away.message);
        }
        return Some(Err(away));
    }
    Some(answer_of(r, method, params).await)
}

fn params<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|e| Error::new(ErrorCode::InvalidParams, e.to_string()))
}

fn answer<T: Serialize>(value: T) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))
}

async fn answer_of(r: &Runner, method: &str, data: Value) -> Result<Value, Error> {
    let id = |data| params::<calls::Id>(data).map(|p| p.id);
    let on = |data| params::<calls::On>(data);
    match method {
        calls::STATUS => {
            let q = r
                .open_queue()
                .map_err(|e| Error::new(ErrorCode::Internal, e.message))?;
            let mut degraded: Vec<_> = r.store_missing().into_iter().collect();
            degraded.extend(q.local_degraded());
            degraded.extend(r.disk_degraded());
            degraded.extend(r.settings_degraded());
            degraded.extend(r.ends_degraded());
            answer(calls::Status {
                busy: q.unended_jobs().await.map_err(wire_of)?,
                degraded,
            })
        }
        calls::GET => answer(r.get(&id(data)?).await.map_err(wire_of)?),
        calls::DONE => answer(r.done(&id(data)?).await.map_err(wire_of)?),
        calls::LIVE => answer(r.list(None, true).await?),
        calls::ENDED => {
            let p: calls::After = params(data)?;
            answer(
                r.ended_sessions(p.after.as_deref(), calls::ENDED_PAGE)
                    .await?,
            )
        }
        calls::STOP => answer(r.stop(&id(data)?).await?),
        calls::PROCESS_GONE => answer(r.process_gone(&id(data)?).await.map_err(wire_of)?),
        calls::BUSY_IN_TREE => {
            let p: calls::Top = params(data)?;
            answer(r.busy_in_tree(&p.top).await)
        }
        calls::SETTLED => {
            r.settled(&id(data)?).await.map_err(wire_of)?;
            answer(())
        }
        calls::OWED_ENDS => answer(r.owed_ends().await.map_err(wire_of)?),
        calls::SLOTS => {
            let slots = r.slot_counts().await;
            answer(slots.map(|(total, free)| calls::Slots { total, free }))
        }
        calls::LOG_HEAD => {
            let log = r.log_bytes_async(&id(data)?, 0, HEAD_BYTES).await;
            answer(log.text.lines().take(3).collect::<Vec<_>>().join(" / "))
        }
        calls::MOVED => {
            let moved = r.moved(&id(data)?).await;
            answer(moved.map(|(files, facts)| calls::MovedTree { files, facts }))
        }
        calls::EVIDENCE => {
            let p: calls::EvidenceOf = params(data)?;
            answer(ends::of_job(r, &p.id, &p.task).await.map_err(wire_of)?)
        }
        calls::NO_EVIDENCE => answer(ends::no_evidence(r, &id(data)?).await.map_err(wire_of)?),
        calls::META => {
            let meta = r.meta(&id(data)?).await.map_err(wire_of)?;
            answer(meta.map(|m| calls::JobMeta {
                cwd: m.cwd,
                argv: m.argv,
                kind: m.kind,
                image: m.image,
            }))
        }
        calls::PREFER => {
            let p: calls::Prefer = params(data)?;
            let to = Machine::parse(Some(&p.machine));
            answer(r.prefer(&p.session, to).await.map_err(wire_of)?)
        }
        calls::MOVE => {
            let p = on(data)?;
            let to = Machine::parse(Some(&p.machine));
            let moved = r.move_job(&p.id, to, &p.by).await.map_err(wire_of)?;
            answer(match moved {
                Moved::Requeued => calls::Moved::Requeued,
                Moved::Same => calls::Moved::Same,
                Moved::Running(on) => calls::Moved::Running(on),
            })
        }
        _ => {
            let p = on(data)?;
            let to = Machine::parse(Some(&p.machine));
            answer(r.restart_on(&p.id, to, &p.by).await.map_err(wire_of)?)
        }
    }
}
