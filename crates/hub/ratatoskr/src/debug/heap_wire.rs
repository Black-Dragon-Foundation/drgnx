//! `debug/heap` and `debug/heap/close` (runstav `methods::debug_heap`): the handler over the open graphs, which are
//! `skyggna::heap_wire`'s (re-exported here, so `debug::heap_wire::Heaps` holds).

pub use skyggna::heap_wire::*;

use crate::dispatch::Caller;
use crate::front::Front;
use runstav::methods::Params;
use runstav::methods::debug_heap::DebugHeapClosed;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};

fn err(message: impl ToString) -> Error {
    Error {
        code: ErrorCode::Internal,
        message: message.to_string(),
        path: None,
    }
}

/// P served by the heap graph's methods, or handed back.
pub async fn serve(
    front: &Front,
    caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    let d = match front.debug.debug(front) {
        Ok(d) => d,
        Err(e) => return Ok(Err(err(e))),
    };
    Ok(match p {
        Params::DebugHeap(p) => d
            .heaps()
            .read(d, caller.conn_id, p)
            .await
            .map(|v| json!(v))
            .map_err(err),
        Params::DebugHeapClose(p) => Ok(json!(DebugHeapClosed {
            closed: d.heaps().close(&p.graph)
        })),
        other => return Err(Box::new(other)),
    })
}
