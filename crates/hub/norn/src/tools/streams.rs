//! The stream tools (editing model §5; docs/develop/coordination.md, "Edit tools"): `stream_read` (a file of a stream, with
//! the version it is at), `stream_edit` (changes against that version) and `stream_write` (the whole new text of a file).
//! Each is the hub's `streams/text` or `streams/edit` called as the agent: the events are the agent's own writer's, and the
//! hub refuses a path its task's plan does not name.

use mimir::BoxFuture;
use mimir::Tool;
use runstav::methods::streams::{EditParams, TextParams, WriteParams};

use super::guard::{CoordTool, guarded};
use super::plan::actor;
use super::{Coord, Ctx, Identity};

pub struct StreamRead;

impl CoordTool for StreamRead {
    type Args = TextParams;
    const NAME: &'static str = "stream_read";
    const DESCRIPTION: &'static str = "The text of a file in a stream now, and the version it is at (pass it as `seen` to stream_edit).";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: TextParams,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            Ok(coord.hub().exec(sid, "streams/text", p).await?.to_string())
        })
    }
}

pub struct StreamEdit;

impl CoordTool for StreamEdit {
    type Args = EditParams;
    const NAME: &'static str = "stream_edit";
    const DESCRIPTION: &'static str = "Change a file of your task's stream: `edits` (at, del, ins) against the text at `seen`. Only the paths your task's plan names.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: EditParams,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            Ok(coord.hub().exec(sid, "streams/edit", p).await?.to_string())
        })
    }
}

pub struct StreamWrite;

impl CoordTool for StreamWrite {
    type Args = WriteParams;
    const NAME: &'static str = "stream_write";
    const DESCRIPTION: &'static str = "Write the whole text of a file of your task's stream (made when it is new). Only the paths your task's plan names.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: WriteParams,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let edit = EditParams {
                stream: args.stream,
                path: args.path,
                edits: Vec::new(),
                text: Some(args.text),
                seen: Vec::new(),
            };
            let p = serde_json::to_value(&edit).map_err(|e| e.to_string())?;
            Ok(coord.hub().exec(sid, "streams/edit", p).await?.to_string())
        })
    }
}

/// `stream_read`, `stream_edit` and `stream_write`.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![
        guarded(StreamRead),
        guarded(StreamEdit),
        guarded(StreamWrite),
    ]
}
