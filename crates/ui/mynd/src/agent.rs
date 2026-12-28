//! The agent API (spec 11): an agent sees the UI as the user does, as typed objects and their commands, with the grants
//! its user gave it. There is no pixel access: every answer is read from the cells that draw.
//!
//! - [`Documents::panes`]: the open documents; [`Documents::read`]: a pane's text projection, a presentation marked
//!   inline as `[File main.rs]`, each mark with an address (pane and block) and an object reference (type and key);
//! - [`Documents::commands_of`]: the commands of an object's type, only those the agent's [`Grants`] allow;
//! - [`Documents::agent_run`]: runs a command on objects (origin `Agent(id)`), refused when it is not granted;
//! - [`Documents::subscribe`] and [`Documents::poll`]: summaries of what changed in a pane (counts of a collection's
//!   splices, never its rows), focus, the presentations that came and went, and the commands that ran.
//!
//! The calls are `bod` commands (`app/src/agent.rs`); the hub routes an agent's call to the editor that owns the pane.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use bod::CommandId;
use tafl::{AnyList, AnyObj, Engine, Follow, Key, Origin, Splice, Version};

use crate::block::{BlockId, InstanceId, Kind};
use crate::host::Documents;

/// What an agent may run: command ids, or `prefix.*` for all of a family. The hub's permission matrix gives it with
/// each call; the editor enforces what it is told and keeps no list of its own.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Grants(Vec<String>);

impl Grants {
    /// Grants for IDS (each an id such as `file.open`, or a family such as `file.*`).
    pub fn of(ids: &[&str]) -> Grants {
        Grants(ids.iter().map(|s| (*s).to_string()).collect())
    }

    /// Whether command ID is granted.
    pub fn allows(&self, id: &str) -> bool {
        self.0.iter().any(|g| match g.strip_suffix('*') {
            Some(prefix) => id.starts_with(prefix),
            None => g == id,
        })
    }
}

/// One open document.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PaneInfo {
    pub id: u32,
    /// What the pane is called: its document's name.
    pub title: String,
    pub document: String,
    pub window: u64,
    /// The window's focus is inside the pane.
    pub focus: bool,
}

/// A model object by its type and key: stable beyond the pane, and checked when it is used (a key of a freed object, or
/// of another type, names nothing).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ObjRef {
    pub ty: String,
    pub id: u64,
}

impl ObjRef {
    fn of(o: AnyObj) -> ObjRef {
        ObjRef {
            ty: o.ty().to_string(),
            id: o.key().0,
        }
    }
}

/// A block of a pane.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Address {
    pub pane: u32,
    pub part: u32,
}

/// A presentation in a pane's text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Mark {
    /// The line of the projection the mark is.
    pub line: usize,
    /// What the mark says: `File main.rs`.
    pub label: String,
    pub address: Address,
    pub object: ObjRef,
}

/// A pane's text, line by line, and the presentations in it.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Projection {
    pub lines: Vec<String>,
    pub marks: Vec<Mark>,
}

impl Projection {
    /// The lines joined by newlines.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// What changed in a subscribed pane.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Event {
    /// A collection of the pane changed: how many items were inserted, removed and moved (or it started over, and holds
    /// `total` items now). Never the items.
    Spliced {
        pane: u32,
        address: Address,
        inserted: usize,
        removed: usize,
        moved: usize,
        reset: Option<usize>,
    },
    /// The window's focus came into the pane or left it.
    Focus { pane: u32, focused: bool },
    /// Objects that are shown in the pane now and were not, and the reverse.
    Presented {
        pane: u32,
        added: Vec<ObjRef>,
        removed: Vec<ObjRef>,
    },
    /// A command ran (by whom is the origin's business, not the subscription's).
    Ran { command: String },
}

/// A subscription's number.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SubId(pub u64);

struct Sub {
    pane: u32,
    lists: HashMap<u32, (AnyList, Version)>,
    shown: BTreeSet<ObjRef>,
    focused: bool,
    ran: usize,
}

/// The agent API's state in the documents: the subscriptions and the log of commands that ran.
#[derive(Default)]
pub(crate) struct State {
    subs: HashMap<u64, Sub>,
    next: u64,
    /// The commands that ran, newest last, and how many came before the first one (a subscription's place in it).
    ran: RefCell<Ran>,
}

#[derive(Default)]
struct Ran {
    base: usize,
    log: Vec<CommandId>,
}

/// The most commands the log keeps.
const RAN_MAX: usize = 256;

impl State {
    pub(crate) fn note_run(&self, id: &CommandId) {
        let mut r = self.ran.borrow_mut();
        r.log.push(id.clone());
        if r.log.len() > RAN_MAX {
            r.log.remove(0);
            r.base += 1;
        }
    }
}

fn not_open(pane: u32) -> villa::Error {
    villa::Error::not_found(format!("The pane {pane} is not open."))
}

impl Documents {
    fn pane_root(&self, pane: u32) -> villa::Result<BlockId> {
        self.root(InstanceId(pane)).ok_or_else(|| not_open(pane))
    }

    /// The open documents, in the order they were opened.
    pub fn panes(&self) -> Vec<PaneInfo> {
        self.instances
            .iter()
            .enumerate()
            .filter_map(|(i, x)| {
                let x = x.as_ref()?;
                let id = u32::try_from(i).ok()?;
                Some(PaneInfo {
                    id,
                    title: x.name.to_string(),
                    document: x.name.to_string(),
                    window: x.at.window,
                    focus: self.focus_in(id),
                })
            })
            .collect()
    }

    /// Whether the focus of the pane's window is on a block of the pane.
    fn focus_in(&self, pane: u32) -> bool {
        let Some(x) = self.instances.get(pane as usize).and_then(Option::as_ref) else {
            return false;
        };
        self.focused(x.at.window)
            .and_then(|b| self.tree.get(b))
            .is_some_and(|n| n.key.instance == InstanceId(pane))
    }

    /// Pane PANE's text, line by line: each text, button label and field value is a line, and a presentation is one line,
    /// `[Type text]`, with a mark that carries its address and its object. ROWS cuts the lines (the marks of the lines
    /// cut away go with them).
    pub fn read(
        &self,
        e: &mut Engine,
        pane: u32,
        rows: Option<Range<usize>>,
    ) -> villa::Result<Projection> {
        let root = self.pane_root(pane)?;
        let mut p = Projection::default();
        self.project(e, root, pane, &mut p);
        if let Some(r) = rows {
            let start = r.start.min(p.lines.len());
            let end = r.end.min(p.lines.len()).max(start);
            p.lines = p.lines[start..end].to_vec();
            p.marks = p
                .marks
                .into_iter()
                .filter(|m| (start..end).contains(&m.line))
                .map(|m| Mark {
                    line: m.line - start,
                    ..m
                })
                .collect();
        }
        Ok(p)
    }

    fn project(&self, e: &mut Engine, b: BlockId, pane: u32, p: &mut Projection) {
        let Some(n) = self.tree.get(b) else { return };
        if n.mods.user_only {
            p.lines
                .push("[Only the user can read this part.]".to_owned());
            return;
        }
        if let Kind::Show { obj, .. } = &n.kind {
            let label = format!("{} {}", obj.ty(), self.text(e, b));
            p.marks.push(Mark {
                line: p.lines.len(),
                label: label.clone(),
                address: Address {
                    pane,
                    part: n.key.part,
                },
                object: ObjRef::of(*obj),
            });
            p.lines.push(format!("[{label}]"));
            return;
        }
        if let Some(t) = self.own_text(e, b)
            && !t.is_empty()
        {
            p.lines.push(t);
        }
        for c in self.tree.children(b) {
            self.project(e, c, pane, p);
        }
    }

    /// The object REF names, when it is alive and of its type. A type that is only for the user has none.
    pub fn resolve(&self, e: &Engine, r: &ObjRef) -> villa::Result<AnyObj> {
        let entry = self.pres.by_type.get(r.ty.as_str());
        let object = e.object(Key(r.id), &r.ty);
        object
            .filter(|_| entry.is_none_or(|t| !t.user_only))
            .ok_or_else(|| {
                villa::Error::not_found(format!(
                    "There is no {} with the key {} (it was closed, or the key is old).",
                    r.ty, r.id
                ))
            })
    }

    /// The commands on the menu of REF's type that GRANTS allow, the default first.
    pub fn commands_of(
        &self,
        e: &Engine,
        r: &ObjRef,
        grants: &Grants,
    ) -> villa::Result<Vec<CommandId>> {
        let o = self.resolve(e, r)?;
        Ok(self
            .menu_of(o)
            .into_iter()
            .filter(|c| grants.allows(&c.to_string()))
            .collect())
    }

    /// Run command COMMAND on ARGS for agent AGENT, as that agent (its writes carry `Origin::Agent`). A command GRANTS
    /// do not allow is refused before anything is looked up.
    pub fn agent_run(
        &self,
        e: &mut Engine,
        agent: u64,
        grants: &Grants,
        command: &str,
        args: &[ObjRef],
    ) -> villa::Result<()> {
        if !grants.allows(command) {
            return Err(villa::Error::refused(format!(
                "The command `{command}` is not granted to this agent."
            )));
        }
        let objs = args
            .iter()
            .map(|r| self.resolve(e, r))
            .collect::<villa::Result<Vec<_>>>()?;
        let id = CommandId::from(command);
        self.run(e, &id, &objs, Origin::Agent(agent))?;
        self.agent.note_run(&id);
        Ok(())
    }

    /// Follow pane PANE: [`Documents::poll`] says what changed in it from now on.
    pub fn subscribe(&mut self, e: &Engine, pane: u32) -> villa::Result<SubId> {
        let root = self.pane_root(pane)?;
        let mut sub = Sub {
            pane,
            lists: HashMap::new(),
            shown: BTreeSet::new(),
            focused: self.focus_in(pane),
            ran: {
                let r = self.agent.ran.borrow();
                r.base + r.log.len()
            },
        };
        self.watch(e, root, &mut sub);
        let id = self.agent.next;
        self.agent.next += 1;
        self.agent.subs.insert(id, sub);
        Ok(SubId(id))
    }

    /// Stop following. False when SUB was not live.
    pub fn unsubscribe(&mut self, sub: SubId) -> bool {
        self.agent.subs.remove(&sub.0).is_some()
    }

    /// The lists and presentations of the pane under B, into SUB (the lists' versions now).
    fn watch(&self, e: &Engine, b: BlockId, sub: &mut Sub) {
        let Some(n) = self.tree.get(b).filter(|n| !n.mods.user_only) else {
            return;
        };
        match &n.kind {
            Kind::Each { list, .. } => {
                sub.lists.insert(n.key.part, (*list, list.version_now(e)));
            }
            Kind::Show { obj, .. } => {
                sub.shown.insert(ObjRef::of(*obj));
            }
            _ => {}
        }
        for c in self.tree.children(b) {
            self.watch(e, c, sub);
        }
    }

    /// What changed in the subscribed pane since the last poll (or since it was made), summarised.
    pub fn poll(&mut self, e: &Engine, sub: SubId) -> villa::Result<Vec<Event>> {
        let Some(mut s) = self.agent.subs.remove(&sub.0) else {
            return Err(villa::Error::not_found("That subscription is not live."));
        };
        let out = self.poll_one(e, &mut s);
        self.agent.subs.insert(sub.0, s);
        out
    }

    fn poll_one(&self, e: &Engine, s: &mut Sub) -> villa::Result<Vec<Event>> {
        let pane = s.pane;
        let root = self.pane_root(pane)?;
        let mut out = Vec::new();
        // the collections of the pane: a new one is a reset, a known one is what its log says
        let mut now = Sub {
            pane,
            lists: HashMap::new(),
            shown: BTreeSet::new(),
            focused: false,
            ran: 0,
        };
        self.watch(e, root, &mut now);
        let mut parts: Vec<u32> = now.lists.keys().copied().collect();
        parts.sort_unstable();
        for part in parts {
            let (list, v) = now.lists[&part];
            let address = Address { pane, part };
            match s.lists.get(&part) {
                None => out.push(Event::Spliced {
                    pane,
                    address,
                    inserted: 0,
                    removed: 0,
                    moved: 0,
                    reset: Some(list.len_now(e)),
                }),
                Some((_, seen)) => match list.follow_now(e, *seen) {
                    Follow::Same => {}
                    Follow::Restart => out.push(Event::Spliced {
                        pane,
                        address,
                        inserted: 0,
                        removed: 0,
                        moved: 0,
                        reset: Some(list.len_now(e)),
                    }),
                    Follow::Splices(sp) => {
                        let (mut inserted, mut removed, mut moved) = (0, 0, 0);
                        for x in sp {
                            match x {
                                Splice::Insert { items, .. } => inserted += items.len(),
                                Splice::Remove { keys } => removed += keys.len(),
                                Splice::Move { .. } => moved += 1,
                                Splice::Reset { .. } => {}
                            }
                        }
                        out.push(Event::Spliced {
                            pane,
                            address,
                            inserted,
                            removed,
                            moved,
                            reset: None,
                        });
                    }
                },
            }
            s.lists.insert(part, (list, v));
        }
        s.lists.retain(|p, _| now.lists.contains_key(p));
        let focused = self.focus_in(pane);
        if focused != s.focused {
            s.focused = focused;
            out.push(Event::Focus { pane, focused });
        }
        let added: Vec<ObjRef> = now.shown.difference(&s.shown).cloned().collect();
        let removed: Vec<ObjRef> = s.shown.difference(&now.shown).cloned().collect();
        if !added.is_empty() || !removed.is_empty() {
            out.push(Event::Presented {
                pane,
                added,
                removed,
            });
        }
        s.shown = now.shown;
        let ran = self.agent.ran.borrow();
        let from = s.ran.max(ran.base);
        for c in ran.log.iter().skip(from - ran.base) {
            out.push(Event::Ran {
                command: c.to_string(),
            });
        }
        s.ran = ran.base + ran.log.len();
        Ok(out)
    }
}
