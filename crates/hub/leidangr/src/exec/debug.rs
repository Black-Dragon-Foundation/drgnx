//! The start of a debug job (docs/develop/sleipnir.md, "Debug jobs"): a check of one stage word whose job runs the
//! debug adapter after the stage's command, and the relay of its stream to the hub's socket
//! ([`crate::runners::debug_stream`]).

use super::*;
use crate::host::Host;
use crate::port::calls::DebugStart;
use crate::runners::check::PackJob;
use crate::runners::debug_stream::relay;
use runstav::methods::runners::CheckStarted;
use runstav::wire::{Error, ErrorCode};
use stofn::caller::Caller;

/// JOB as a debug job runs it: the adapter ADAPTER after its command. It joins and reuses nothing, keeps no outputs and
/// records no pass.
pub(super) fn make_debug(job: &mut PackJob, adapter: forseti::DebugSpec) {
    job.derived.debug = Some(adapter);
    job.identity.clear();
    job.units = None;
    job.outputs.clear();
}

fn refused(code: ErrorCode, why: impl ToString) -> Error {
    Error::new(code, why.to_string())
}

/// Connects to the hub's socket, starts the debug job of ASK and hands the socket to its relay.
pub async fn start<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    ask: DebugStart,
) -> Result<CheckStarted, Error> {
    let [word] = ask.params.stages.as_slice() else {
        return Err(refused(
            ErrorCode::InvalidParams,
            "debug runs one stage: give one stage word",
        ));
    };
    if ask.adapter.is_empty() {
        return Err(refused(
            ErrorCode::InvalidParams,
            "no debug adapter is named",
        ));
    }
    let word = crate::runners::check_priority::split_word(word.as_str()).0;
    let stage = crate::runners::check::parse_word(word).stage;
    let hub = eitri::socket::connect_unix_async(&ask.socket)
        .await
        .and_then(|s| {
            s.set_nonblocking(true)?;
            tokio::net::UnixStream::from_std(s)
        })
        .map_err(|e| {
            refused(
                ErrorCode::Internal,
                format!("the debug session's socket: {e}"),
            )
        })?;
    let adapter = forseti::DebugSpec {
        adapter: ask.adapter,
    };
    let started = super::check::start_with(f, call, c, ask.params, Some(adapter)).await?;
    let job = started
        .stages
        .iter()
        .find(|s| s.stage == stage)
        .map(|s| s.job.clone())
        .ok_or_else(|| refused(ErrorCode::Internal, "the debug stage started no job"))?;
    let r = runner(f)?;
    let queue = r
        .open_queue()
        .map_err(|e| refused(ErrorCode::Internal, e.message))?;
    let words = queue
        .debug
        .attach(&job)
        .ok_or_else(|| refused(ErrorCode::Internal, "the debug job has a relay already"))?;
    // an end before the relay attached told nobody
    if r.done(&job)
        .await
        .map_err(|e| refused(ErrorCode::Internal, e.message()))?
        .is_some()
    {
        queue.debug.ended(&job);
    }
    let of = job.clone();
    drop(crate::clock::spawn("runners:debug-relay", async move {
        let over = relay(hub, words).await;
        tracing::info!("runners: {of}: the debug session ended: {}", over.why);
        if over.stop {
            let now = crate::clock::wall_secs() as u64;
            if let Err(e) = queue.stop(&of, "the debug session ended", now).await {
                tracing::debug!("runners: {of} is not stopped: {}", e.message());
            }
        }
    }));
    Ok(started)
}
