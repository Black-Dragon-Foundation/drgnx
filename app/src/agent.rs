//! The agent API as commands (spec 11, docs/develop/ui.md "The agent API"): an agent reads the open panes as typed
//! marks, lists the commands of an object that its grants allow, runs one, and follows a pane through summaries.
//!
//! Every command here is exposed to agents only. A handler of the registry checks and names the call;
//! [`App::agent_ui`] does it, as [`App::ui_command`] does for the user. The grants come with the call (the hub's
//! permission matrix gives them); the editor keeps no list of its own. An agent that is not granted a command cannot
//! run it, and cannot see it in `ui.commands`.

use mynd::{Event, Grants, ObjRef, SubId};
use serde_json::{Value, json};

use crate::frame::{App, Changed};

/// One argument that is a number.
fn number(name: &str, required: bool, doc: &str) -> bod::Arg {
    bod::Arg {
        name: name.to_string(),
        kind: bod::ArgKind::Number,
        required,
        doc: doc.to_string(),
    }
}

/// One argument that is text.
fn text(name: &str, required: bool, doc: &str) -> bod::Arg {
    bod::Arg {
        name: name.to_string(),
        kind: bod::ArgKind::String,
        required,
        doc: doc.to_string(),
    }
}

bod::command! {
    id: "ui.panes",
    title: "List the open panes",
    doc: "List the documents the editor has open, each with its number, its document, its window and whether it has the focus.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Agent,
    handler: |_cx, _args| Ok(json!({ "agent": "panes" })),
}

bod::command! {
    id: "ui.read",
    title: "Read a pane",
    doc: "Read the text of the pane PANE, line by line. An object shown in its type's presentation is one line, `[File main.rs]`, and has a mark with its address and its object (its type and its id). FROM and TO cut the lines.",
    args: bod::ArgSpec {
        args: vec![
            number("pane", true, "The pane's number (`ui.panes`)."),
            number("from", false, "The first line to read."),
            number("to", false, "The line after the last one to read."),
        ],
    },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let pane = args["pane"].as_u64().ok_or_else(|| villa::Error::invalid("ui.read needs a `pane` number."))?;
        Ok(json!({ "agent": "read", "pane": pane, "from": args["from"], "to": args["to"] }))
    },
}

bod::command! {
    id: "ui.commands",
    title: "List the commands of an object",
    doc: "List the commands that you may run on the object of type TYPE with id ID (from a mark of `ui.read`), the default first. A command you are not granted is not listed.",
    args: bod::ArgSpec {
        args: vec![
            text("type", true, "The object's type, such as `File`."),
            number("id", true, "The object's id."),
        ],
    },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let (Some(ty), Some(id)) = (args["type"].as_str(), args["id"].as_u64()) else {
            return Err(villa::Error::invalid("ui.commands needs a `type` and an `id`."));
        };
        Ok(json!({ "agent": "commands", "type": ty, "id": id }))
    },
}

bod::command! {
    id: "ui.run",
    title: "Run a command on objects",
    doc: "Run the command COMMAND (one `ui.commands` listed) on the object of type TYPE with id ID. A command that takes two objects (a drop) also takes TYPE2 and ID2. A command you are not granted is refused.",
    args: bod::ArgSpec {
        args: vec![
            text("command", true, "The command's id."),
            text("type", true, "The first object's type."),
            number("id", true, "The first object's id."),
            text("type2", false, "The second object's type."),
            number("id2", false, "The second object's id."),
        ],
    },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let (Some(command), Some(ty), Some(id)) =
            (args["command"].as_str(), args["type"].as_str(), args["id"].as_u64())
        else {
            return Err(villa::Error::invalid("ui.run needs a `command`, a `type` and an `id`."));
        };
        let mut objects = vec![json!({ "type": ty, "id": id })];
        if let (Some(t2), Some(i2)) = (args["type2"].as_str(), args["id2"].as_u64()) {
            objects.push(json!({ "type": t2, "id": i2 }));
        }
        Ok(json!({ "agent": "run", "command": command, "objects": objects }))
    },
}

bod::command! {
    id: "ui.subscribe",
    title: "Follow a pane",
    doc: "Follow the pane PANE: `ui.poll` then says what changed in it, as counts (items inserted, removed, moved), focus, the objects shown and gone, and the commands that ran. It never sends the items.",
    args: bod::ArgSpec { args: vec![number("pane", true, "The pane's number (`ui.panes`).")] },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let pane = args["pane"].as_u64().ok_or_else(|| villa::Error::invalid("ui.subscribe needs a `pane` number."))?;
        Ok(json!({ "agent": "subscribe", "pane": pane }))
    },
}

bod::command! {
    id: "ui.poll",
    title: "What changed in a followed pane",
    doc: "Say what changed in the pane that subscription SUB follows since the last poll (or since `ui.subscribe`).",
    args: bod::ArgSpec { args: vec![number("sub", true, "The subscription (`ui.subscribe`).")] },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let sub = args["sub"].as_u64().ok_or_else(|| villa::Error::invalid("ui.poll needs a `sub` number."))?;
        Ok(json!({ "agent": "poll", "sub": sub }))
    },
}

bod::command! {
    id: "ui.unsubscribe",
    title: "Stop following a pane",
    doc: "Stop the subscription SUB.",
    args: bod::ArgSpec { args: vec![number("sub", true, "The subscription (`ui.subscribe`).")] },
    exposure: bod::Exposure::Agent,
    handler: |_cx, args| {
        let sub = args["sub"].as_u64().ok_or_else(|| villa::Error::invalid("ui.unsubscribe needs a `sub` number."))?;
        Ok(json!({ "agent": "unsubscribe", "sub": sub }))
    },
}

fn object_of(v: &Value) -> villa::Result<ObjRef> {
    match (v["type"].as_str(), v["id"].as_u64()) {
        (Some(ty), Some(id)) => Ok(ObjRef {
            ty: ty.to_string(),
            id,
        }),
        _ => Err(villa::Error::invalid("An object is a `type` and an `id`.")),
    }
}

fn obj_json(o: &ObjRef) -> Value {
    json!({ "type": o.ty, "id": o.id })
}

fn event_json(e: &Event) -> Value {
    match e {
        Event::Spliced {
            pane,
            address,
            inserted,
            removed,
            moved,
            reset,
        } => json!({
            "event": "spliced", "pane": pane, "part": address.part,
            "inserted": inserted, "removed": removed, "moved": moved, "reset": reset,
        }),
        Event::Focus { pane, focused } => {
            json!({ "event": "focus", "pane": pane, "focused": focused })
        }
        Event::Presented {
            pane,
            added,
            removed,
        } => json!({
            "event": "presented", "pane": pane,
            "added": added.iter().map(obj_json).collect::<Vec<_>>(),
            "removed": removed.iter().map(obj_json).collect::<Vec<_>>(),
        }),
        Event::Ran { command } => json!({ "event": "ran", "command": command }),
    }
}

impl App {
    /// The number tafl writes for agent AGENT: its place in the list of agents that have called, from 1.
    fn agent_number(&mut self, agent: &str) -> u64 {
        let at = match self.agents.iter().position(|a| a == agent) {
            Some(i) => i,
            None => {
                self.agents.push(agent.to_string());
                self.agents.len() - 1
            }
        };
        at as u64 + 1
    }

    /// Run the agent API's command ID with ARGS for agent AGENT, who may run GRANTS. The answer is JSON; a command
    /// that changes the UI also says that a frame is needed.
    pub fn agent_ui(
        &mut self,
        agent: &str,
        grants: &Grants,
        id: &str,
        args: Value,
    ) -> villa::Result<(Value, Changed)> {
        let v = self.registry.run(id, args, &mut bod::Cx::agent(agent))?;
        let number = self.agent_number(agent);
        let pane_of = |v: &Value| {
            u32::try_from(v["pane"].as_u64().unwrap_or(u64::MAX))
                .map_err(|_| villa::Error::invalid("That pane number is too large."))
        };
        let docs = self.docs.documents();
        let answer = match v["agent"].as_str() {
            Some("panes") => {
                let panes = docs
                    .panes()
                    .into_iter()
                    .map(|p| {
                        json!({
                            "pane": p.id, "title": p.title, "document": p.document,
                            "window": p.window, "focus": p.focus,
                        })
                    })
                    .collect::<Vec<_>>();
                json!({ "panes": panes })
            }
            Some("read") => {
                let rows = match (v["from"].as_u64(), v["to"].as_u64()) {
                    (None, None) => None,
                    (from, to) => Some(
                        usize::try_from(from.unwrap_or(0)).unwrap_or(usize::MAX)
                            ..usize::try_from(to.unwrap_or(u64::MAX)).unwrap_or(usize::MAX),
                    ),
                };
                let p = docs.read(&mut self.engine, pane_of(&v)?, rows)?;
                json!({
                    "text": p.text(),
                    "marks": p.marks.iter().map(|m| json!({
                        "line": m.line, "label": m.label,
                        "address": { "pane": m.address.pane, "part": m.address.part },
                        "object": obj_json(&m.object),
                    })).collect::<Vec<_>>(),
                })
            }
            Some("commands") => {
                let o = object_of(&v)?;
                let cmds = docs.commands_of(&self.engine, &o, grants)?;
                json!({ "commands": cmds.iter().map(ToString::to_string).collect::<Vec<_>>() })
            }
            Some("run") => {
                let objs = v["objects"]
                    .as_array()
                    .map(|a| a.iter().map(object_of).collect::<villa::Result<Vec<_>>>())
                    .transpose()?
                    .unwrap_or_default();
                let command = v["command"].as_str().unwrap_or_default();
                docs.agent_run(&mut self.engine, number, grants, command, &objs)?;
                json!({ "ran": command })
            }
            Some("subscribe") => {
                let SubId(n) = docs.subscribe(&self.engine, pane_of(&v)?)?;
                json!({ "sub": n })
            }
            Some("poll") => {
                let events =
                    docs.poll(&self.engine, SubId(v["sub"].as_u64().unwrap_or(u64::MAX)))?;
                json!({ "events": events.iter().map(event_json).collect::<Vec<_>>() })
            }
            Some("unsubscribe") => {
                let was = docs.unsubscribe(SubId(v["sub"].as_u64().unwrap_or(u64::MAX)));
                json!({ "stopped": was })
            }
            _ => return Err(villa::Error::invalid("An agent UI action names no kind.")),
        };
        let changed = if v["agent"].as_str() == Some("run") {
            self.all_dirty()
        } else {
            Changed::Nothing
        };
        Ok((answer, changed))
    }
}
