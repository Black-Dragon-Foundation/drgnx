//! What the Work view says of its tasks, as pure functions of the outline and of who needs the user: the state of a row,
//! the strongest state below a parent, the order of the tree, the lines that show and the columns of the board
//! (docs/develop/work-space.md). Nothing of this is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use runstav::methods::tasks::{OutlineKind, OutlineRow};

/// The state of a row, the one that asks for more first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum State {
    NeedsYou,
    Review,
    Running,
    Ready,
    Waiting,
    Done,
}

impl State {
    pub(super) fn words(self) -> &'static str {
        match self {
            State::NeedsYou => "needs you",
            State::Review => "review",
            State::Running => "running",
            State::Ready => "ready",
            State::Waiting => "waiting",
            State::Done => "done",
        }
    }
}

/// The rows of the outline, by id, with the order in which the hub gave them (the age).
#[derive(Clone, Debug, Default)]
pub(super) struct Tree {
    pub rows: BTreeMap<String, (u64, OutlineRow)>,
    next: u64,
}

impl Tree {
    pub(super) fn put(&mut self, row: OutlineRow) {
        let seq = match self.rows.get(&row.id) {
            Some((seq, _)) => *seq,
            None => {
                self.next += 1;
                self.next
            }
        };
        self.rows.insert(row.id.clone(), (seq, row));
    }

    pub(super) fn get(&self, id: &str) -> Option<&OutlineRow> {
        self.rows.get(id).map(|(_, r)| r)
    }

    /// The parent of ID, when it is in the outline.
    pub(super) fn parent(&self, id: &str) -> Option<&str> {
        let p = self.get(id)?.parent.as_deref()?;
        self.rows.contains_key(p).then_some(p)
    }

    /// The parents of ID, the top first.
    pub(super) fn above(&self, id: &str) -> Vec<&str> {
        let mut seen = HashSet::from([id]);
        let mut out = Vec::new();
        let mut at = id;
        while let Some(p) = self.parent(at) {
            if !seen.insert(p) {
                break;
            }
            out.push(p);
            at = p;
        }
        out.reverse();
        out
    }

    /// The children of each parent ("" for the tops), by priority then age. A row in a circle of parents counts as a
    /// top, once.
    pub(super) fn children(&self) -> HashMap<&str, Vec<&str>> {
        let mut all: Vec<&(u64, OutlineRow)> = self.rows.values().collect();
        all.sort_by_key(|(seq, r)| (r.priority.unwrap_or(i64::MAX), *seq));
        let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
        for (_, r) in all {
            let parent = self.parent(&r.id).filter(|_| !self.circles(&r.id));
            out.entry(parent.unwrap_or("")).or_default().push(&r.id);
        }
        out
    }

    /// Whether the parents of ID lead back to it.
    fn circles(&self, id: &str) -> bool {
        let mut seen = HashSet::new();
        let mut at = id;
        while let Some(p) = self.parent(at) {
            if p == id {
                return true;
            }
            if !seen.insert(p) {
                break;
            }
            at = p;
        }
        false
    }
}

fn closed(state: &str) -> bool {
    matches!(
        state,
        "done" | "accepted" | "dropped" | "superseded" | "parked"
    )
}

/// The session of an agent that holds ROW.
pub(super) fn session_of(row: &OutlineRow) -> Option<&str> {
    let holder = row.holder.as_ref()?;
    holder.id.strip_prefix("agent:")
}

/// The state of ROW itself. ASKS are the sessions of agents that wait for the user.
pub(super) fn state_of(row: &OutlineRow, asks: &BTreeSet<String>) -> State {
    if closed(&row.state) {
        return State::Done;
    }
    if row.state == "needs-input" || session_of(row).is_some_and(|s| asks.contains(s)) {
        return State::NeedsYou;
    }
    if row.state == "in-review" {
        return State::Review;
    }
    // every part is closed and nobody holds it: somebody must look and close it
    if row.below.all > 0 && row.below.done == row.below.all && row.holder.is_none() {
        return State::NeedsYou;
    }
    let held = row.holder.as_ref().is_some_and(|h| h.kind != "user");
    if row.state == "claimed" || row.state == "running" || held {
        return State::Running;
    }
    if row.can_claim {
        State::Ready
    } else {
        State::Waiting
    }
}

/// The strongest state of each row and all below it.
pub(super) fn strongest(tree: &Tree, asks: &BTreeSet<String>) -> HashMap<String, State> {
    let mut out: HashMap<String, State> = HashMap::new();
    for (_, row) in tree.rows.values() {
        let own = state_of(row, asks);
        let mut at = row.id.as_str();
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(at) {
                break;
            }
            let held = out.entry(at.to_owned()).or_insert(own);
            *held = (*held).min(own);
            match tree.parent(at) {
                Some(p) => at = p,
                None => break,
            }
        }
    }
    out
}

/// One line of the list: the task, how deep it stands, and for a hit of the filter the path of its parents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub id: String,
    pub level: usize,
    pub path: String,
}

/// The lines of the tree with the branches of OPEN, down from the top or from ROOT.
pub(super) fn lines(tree: &Tree, open: &BTreeSet<String>, root: Option<&str>) -> Vec<Shown> {
    let children = tree.children();
    let mut out = Vec::new();
    let mut stack: Vec<(&str, usize)> = children
        .get(root.unwrap_or(""))
        .into_iter()
        .flatten()
        .rev()
        .map(|id| (*id, 0))
        .collect();
    let mut seen = HashSet::new();
    while let Some((id, level)) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        out.push(Shown {
            id: id.to_owned(),
            level,
            path: String::new(),
        });
        if open.contains(id) {
            let parts = children.get(id).into_iter().flatten().rev();
            stack.extend(parts.map(|c| (*c, level + 1)));
        }
    }
    out
}

/// Whether ROW passes each word of WORDS: `type:x`, `label:x`, `held:x`, `is:x` (a state), else a part of the title,
/// the type, a label, the holder or the id.
pub(super) fn passes(row: &OutlineRow, state: State, words: &str) -> bool {
    let word = row.word.as_deref().unwrap_or("").to_lowercase();
    let holder = row.holder.as_ref().map(|h| h.name.to_lowercase());
    let holder = holder.unwrap_or_default();
    let labels: Vec<String> = row.labels.iter().map(|l| l.to_lowercase()).collect();
    words.split_whitespace().all(|w| {
        let w = w.to_lowercase();
        match w.split_once(':') {
            Some(("type", v)) => word == v,
            Some(("label", v)) => labels.iter().any(|l| l == v),
            Some(("held", v)) => holder.contains(v),
            Some(("is", v)) => state.words().replace(' ', "-") == v,
            _ => {
                row.title.to_lowercase().contains(&w)
                    || word.contains(&w)
                    || holder.contains(&w)
                    || labels.iter().any(|l| l.contains(&w))
                    || row.id.to_lowercase().contains(&w)
            }
        }
    })
}

/// The hits of WORDS, flat, each with the path of its parents.
pub(super) fn hits(tree: &Tree, asks: &BTreeSet<String>, words: &str) -> Vec<Shown> {
    let children = tree.children();
    let mut order = Vec::new();
    let mut stack: Vec<&str> = children
        .get("")
        .into_iter()
        .flatten()
        .rev()
        .copied()
        .collect();
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            order.push(id);
            stack.extend(children.get(id).into_iter().flatten().rev());
        }
    }
    order
        .into_iter()
        .filter(|id| {
            tree.get(id)
                .is_some_and(|r| passes(r, state_of(r, asks), words))
        })
        .map(|id| Shown {
            id: id.to_owned(),
            level: 0,
            path: path_words(tree, id),
        })
        .collect()
}

/// The titles of the parents of ID, the top first.
pub(super) fn path_words(tree: &Tree, id: &str) -> String {
    let titles = tree.above(id).into_iter().filter_map(|p| tree.get(p));
    let titles: Vec<&str> = titles.map(|r| r.title.as_str()).collect();
    titles.join(" \u{203a} ")
}

/// The columns of the board, in the order of the screen.
pub(super) const COLUMNS: [State; 5] = [
    State::NeedsYou,
    State::Review,
    State::Running,
    State::Ready,
    State::Done,
];

/// The cards of each column, and the tasks that wait for others. A card is a task with no open part; the order is by
/// priority then age.
pub(super) fn board(tree: &Tree, asks: &BTreeSet<String>) -> ([Vec<String>; 5], Vec<String>) {
    let mut all: Vec<&(u64, OutlineRow)> = tree.rows.values().collect();
    all.sort_by_key(|(seq, r)| (r.priority.unwrap_or(i64::MAX), *seq));
    let mut columns: [Vec<String>; 5] = Default::default();
    let mut waiting = Vec::new();
    for (_, row) in all {
        if row.kind != OutlineKind::Task {
            continue;
        }
        let state = state_of(row, asks);
        // a parent whose parts are all closed is a card too: it comes to the user
        let open_parts = row.below.all > row.below.done;
        if open_parts || matches!(row.state.as_str(), "dropped" | "superseded" | "parked") {
            continue;
        }
        match COLUMNS.iter().position(|c| *c == state) {
            Some(at) => columns[at].push(row.id.clone()),
            None => waiting.push(row.id.clone()),
        }
    }
    (columns, waiting)
}

/// What waits for the user, the oldest first.
pub(super) fn needs_you(tree: &Tree, asks: &BTreeSet<String>) -> Vec<String> {
    let mut all: Vec<&(u64, OutlineRow)> = tree.rows.values().collect();
    all.sort_by_key(|(seq, _)| *seq);
    all.into_iter()
        .filter(|(_, r)| matches!(state_of(r, asks), State::NeedsYou | State::Review))
        .map(|(_, r)| r.id.clone())
        .collect()
}

#[cfg(test)]
mod tests;
