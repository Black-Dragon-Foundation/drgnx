//! The marks of the agent hook, in memory (`docs/develop/agent-tools.md`, "Which agent calls"): a mark says which agent
//! makes the drgnx call with one number. The hook sends it before the call starts, and the call takes it once.
//!
//! A mark is a message that waits for its call, not a record: nothing keeps it over a restart of the hub. A bridge holds
//! at most [`MARKS_MAX`] of them, the oldest go first, and they end with their bridge. There is no timer. A number that
//! two different agents name is nobody's (a wrong join would give one agent the records of another).
//!
//! test-pattern: property (random marks, calls, restarts and numbers used twice) and table (one case for each row of the
//! rule of the caller)

use std::collections::{HashMap, HashSet, VecDeque};

/// The most marks, and the most numbers already used, that one bridge keeps.
pub const MARKS_MAX: usize = 256;

/// What the hook said of the agent that makes a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The CLI's session id (for the main agent's conversation, and as a name of the agent; never a key).
    pub session: String,
    /// The CLI's id of a helper; none for the main agent.
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
}

/// Who makes a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// The main agent of the process.
    Main,
    /// A helper of it.
    Helper {
        agent_id: String,
        agent_type: Option<String>,
    },
    /// The hub cannot tell which agent calls.
    Unknown,
}

/// What a call's number and mark count as (`drgnx agents hook stats`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// The mark was there.
    Joined,
    /// The call carries no number.
    NoNumber,
    /// The session has marks or a start, and this call has none.
    NoMark,
    /// No mark and no sign of the hooks: the main agent, as before.
    NoHooks,
    /// The mark names no helper but another type than the session's: against the documents.
    TypeMismatch,
}

impl Count {
    /// The word in the hub's count log.
    pub fn word(self) -> &'static str {
        match self {
            Count::Joined => "joined",
            Count::NoNumber => "no-number",
            Count::NoMark => "no-mark",
            Count::NoHooks => "no-hooks",
            Count::TypeMismatch => "type-mismatch",
        }
    }
}

/// The caller of a call that has a NUMBER (or none), with its MARK, in a session where the hooks were seen (HOOKED) and
/// whose main agent has MAIN_TYPE: the table "Who calls" of the design.
pub fn caller_of(
    number: bool,
    mark: Option<&Mark>,
    hooked: bool,
    main_type: Option<&str>,
) -> (Caller, Count) {
    if !number {
        return (Caller::Main, Count::NoNumber);
    }
    let Some(mark) = mark else {
        return match hooked {
            true => (Caller::Unknown, Count::NoMark),
            false => (Caller::Main, Count::NoHooks),
        };
    };
    if let Some(agent_id) = &mark.agent_id {
        let helper = Caller::Helper {
            agent_id: agent_id.clone(),
            agent_type: mark.agent_type.clone(),
        };
        return (helper, Count::Joined);
    }
    match (mark.agent_type.as_deref(), main_type) {
        (Some(t), Some(main)) if t != main => (Caller::Unknown, Count::TypeMismatch),
        _ => (Caller::Main, Count::Joined),
    }
}

/// What became of a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    /// It waits for its call.
    Waiting,
    /// Its call came before it.
    Late,
    /// Its number was used: it is dropped, or two agents named it and nobody gets it.
    Dropped,
}

#[derive(Default)]
struct Bridge {
    /// Number and mark, the oldest first; no mark: two agents named the number.
    waiting: VecDeque<(String, Option<Mark>)>,
    /// The numbers whose call came, the oldest first; `true`: it had no mark.
    used: VecDeque<(String, bool)>,
}

impl Bridge {
    fn spend(&mut self, number: &str, unmarked: bool) {
        self.used.push_back((number.to_owned(), unmarked));
        while self.used.len() > MARKS_MAX {
            self.used.pop_front();
        }
    }
}

/// The marks of every bridge.
#[derive(Default)]
pub struct Marks {
    bridges: HashMap<String, Bridge>,
    /// The bridge identities with no start time whose process the hub saw end.
    broken: HashSet<String>,
}

impl Marks {
    /// The hook's mark for the call NUMBER of BRIDGE.
    pub fn put(&mut self, bridge: &str, number: &str, mark: Mark) -> Put {
        let b = self.bridges.entry(bridge.to_owned()).or_default();
        if let Some((_, unmarked)) = b.used.iter_mut().find(|(n, _)| n == number) {
            return match std::mem::take(unmarked) {
                true => Put::Late,
                false => Put::Dropped,
            };
        }
        if let Some((_, waiting)) = b.waiting.iter_mut().find(|(n, _)| n == number) {
            if waiting.as_ref() == Some(&mark) {
                return Put::Waiting;
            }
            *waiting = None;
            return Put::Dropped;
        }
        b.waiting.push_back((number.to_owned(), Some(mark)));
        while b.waiting.len() > MARKS_MAX {
            b.waiting.pop_front();
        }
        Put::Waiting
    }

    /// The mark of the call NUMBER of BRIDGE, taken: one mark is for one call.
    pub fn take(&mut self, bridge: &str, number: &str) -> Option<Mark> {
        let b = self.bridges.entry(bridge.to_owned()).or_default();
        let found = b
            .waiting
            .iter()
            .position(|(n, _)| n == number)
            .and_then(|i| b.waiting.remove(i));
        let mark = found.and_then(|(_, m)| m);
        b.spend(number, mark.is_none());
        mark
    }

    /// The bridge BRIDGE ended: its marks go with it.
    pub fn drop_bridge(&mut self, bridge: &str) {
        self.bridges.remove(bridge);
    }

    /// The process of the identity NAME ended.
    pub fn ended(&mut self, name: &str) {
        self.drop_bridge(name);
        self.broken.insert(name.to_owned());
    }

    /// Whether the process of the identity NAME was seen to end.
    pub fn saw_end(&self, name: &str) -> bool {
        self.broken.contains(name)
    }
}

#[cfg(test)]
mod tests;
