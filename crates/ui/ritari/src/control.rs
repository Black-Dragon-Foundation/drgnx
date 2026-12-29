//! The control channel: one JSON object per line in, one per line out.  `handle` is the dispatch; later tasks add
//! commands to its `match`.
use crate::state::State;
use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use serde_json::{json, Value};
use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;

pub fn err(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": msg.into()})
}

/// `v` with every object's keys sorted.  The tests read the replies as text (`{"ack_serial":` opens each logged
/// commit), so the order is part of the format: without `preserve_order` a `Map` sorts, but another crate of the
/// workspace build turns the feature on, and objects then keep the order they were built in.
fn sorted(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<_> = m.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// Write one reply line on a (non-blocking) control stream.  What the socket does not take at once is queued on the
/// event loop and written when the socket is writable; the loop never waits on a slow reader.  (A client sends one
/// command and reads its reply before the next, so replies to one stream do not overtake each other.)
pub fn write_reply(state: &State, stream: &UnixStream, reply: &Value) {
    let mut line = sorted(reply.clone()).to_string();
    line.push('\n');
    let mut w = stream;
    let mut done = 0;
    while done < line.len() {
        match w.write(&line.as_bytes()[done..]) {
            Ok(n) => done += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let Ok(clone) = stream.try_clone() else {
                    return;
                };
                let bytes = line.into_bytes();
                let _registered = state.handle.insert_source(
                    Generic::new(clone, Interest::WRITE, Mode::Level),
                    move |_, s, _| {
                        let mut w: &UnixStream = s;
                        loop {
                            match w.write(&bytes[done..]) {
                                Ok(n) => done += n,
                                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                    return Ok(PostAction::Continue);
                                }
                                Err(_) => return Ok(PostAction::Remove),
                            }
                            if done == bytes.len() {
                                return Ok(PostAction::Remove);
                            }
                        }
                    },
                );
                return;
            }
            Err(_) => return,
        }
    }
}

/// Run one command line; returns the reply, or None when the reply comes later (`ping`).
pub fn handle(
    b: &saman::Blocking,
    state: &mut State,
    line: &str,
    stream: &UnixStream,
) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(err(format!("bad JSON: {e}"))),
    };
    let Some(cmd) = req.get("cmd").and_then(Value::as_str) else {
        return Some(err("missing \"cmd\""));
    };
    if cmd == "ping" {
        return crate::shell::ping(state, stream);
    }
    if cmd == "read" {
        return crate::selection::read(state, &req, stream);
    }
    if cmd == "wait" {
        return crate::wait::wait(state, &req, stream);
    }
    if cmd == "drag_drop" {
        return crate::dnd::drag_drop(state, &req, stream);
    }
    if let Some(reply) = crate::input::command(state, cmd, &req) {
        return Some(reply);
    }
    Some(match cmd {
        "snapshot" => crate::render::snapshot(b, state, &req),
        "configure" => crate::shell::configure(state, &req),
        "close" => crate::shell::close(state, &req),
        "decoration" => crate::shell::decoration(state, &req),
        "scale" => crate::scale::scale(state, &req),
        "offer" => crate::selection::offer(state, &req),
        "activation_log" => crate::selection::activation_log(state),
        "selections" => crate::selection::selections(state),
        "bell_log" | "idle_inhibitors" | "exports" | "session_log" => {
            crate::extras::command(state, cmd).unwrap_or_else(|| err("no such query"))
        }
        "export_mute" => {
            state.extras.export_mute = true;
            json!({"ok": true})
        }
        "output" => crate::scale::output(state, &req),
        "tree" => crate::shell::tree(state),
        "popup_done" => crate::shell::popup_done(state, &req),
        "click_outside" => crate::shell::click_outside(state),
        "present" => crate::clock::present(state, &req),
        "mode" => crate::clock::mode(state, &req),
        "occlude" => crate::clock::occlude(state, true),
        "unocclude" => crate::clock::occlude(state, false),
        "release" => crate::clock::release(state),
        "outstanding" => crate::clock::outstanding(state),
        "globals" => json!({"ok": true, "globals": state.globals}),
        "clients" => {
            let list: Vec<Value> = saman::lock(&state.clients)
                .iter()
                .map(|c| json!({"id": c.id, "pid": c.pid}))
                .collect();
            json!({"ok": true, "clients": list})
        }
        "log" => {
            let since = req.get("since").and_then(Value::as_u64).unwrap_or(0);
            let commits: Vec<&crate::log::Commit> = state.log.since(since).collect();
            json!({"ok": true, "next": state.log.next_seq(), "commits": commits, "restarts": state.log.restarts()})
        }
        "restart" | "restart_up" | "connections" => crate::restart::command(b, state, cmd, &req),
        // buffers whose bytes changed between their attach and their release, released in commit `since` or later
        "held_buffer_writes" => {
            let since = req.get("since").and_then(Value::as_u64).unwrap_or(0);
            let writes: Vec<&crate::log::HeldWrite> = state.log.writes_since(since).collect();
            json!({"ok": true, "next": state.log.next_seq(), "writes": writes})
        }
        // commits of toplevels, popups and subsurfaces (not cursors) that attach a new buffer and damage nothing
        "empty_buffer_commits" => {
            let since = req.get("since").and_then(Value::as_u64).unwrap_or(0);
            let commits: Vec<&crate::log::Commit> = state
                .log
                .since(since)
                .filter(|c| {
                    matches!(c.role.as_str(), "toplevel" | "popup" | "subsurface")
                        && c.buffer.is_some()
                        && c.damage.is_empty()
                })
                .collect();
            json!({"ok": true, "next": state.log.next_seq(), "commits": commits})
        }
        "quit" => {
            state.quit();
            json!({"ok": true})
        }
        other => err(format!("unknown command {other:?}")),
    })
}
