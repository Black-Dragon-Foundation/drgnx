//! The Flow lens as rows and a model (`work/flow/subscribe`; docs/develop/orchestration.md, "The Flow lens"): a plan
//! run's tasks as rows, the gates as columns (Brief, Red first, Build, Author check, Merge batch, Review), each cell a
//! chip of the gate's state; under them the merge batch, the line gate and the rule pack.  Pure: the facts in, the
//! cells, the model and the rows out.
//!
//! The model is the lens's own: a `task` node per task with the `flow` form's links (up and down), the lists `tasks`
//! and `held` (the tasks a gate holds: the needs-you chips).

use crate::view::kit_env;
use crate::view::model::Doc;
use rodd::faces::FaceId;
use rodd::fit::Measure;
use rodd::kit::{self, ButtonStyle, Comp, Size, State as KitState};
use rodd::{ImageId, Row, RowBuilder};
use runstav::methods::view::{Display, ViewEnv};
use serde_json::{Map, Value, json};
use vordr::evidence::Evidence;
use vordr::gates::{State, checks, selector_of, state};
use vordr::pack::Pack;
use vordr::rows::{Verdict, failing};

/// The gate columns, left to right.
pub(crate) const GATES: [&str; 6] = [
    "Brief",
    "Red first",
    "Build",
    "Author check",
    "Merge batch",
    "Review",
];

/// A gate's state in one cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chip {
    Ok,
    /// Running (in the accent).
    Run,
    /// Held: the user's attention.
    Held,
    Err,
    /// Not yet (subtle).
    Wait,
    /// The pack has no such gate.
    Na,
}

/// The Flow's text faces (drgnx-work-flow.el: the UI font, the theme's tokens): the table's and cards' text (12 px),
/// labels, headings.
const TEXT: &str = FaceId::WorkFlowText.name();
const LABEL: &str = FaceId::WorkFlowLabel.name();
const HEAD: &str = FaceId::WorkFlowHeading.name();
/// The detail tile's text (12.5 px), its section heads (muted, semibold) and the agent's name on its head.
const DTEXT: &str = FaceId::WorkFlowDetailText.name();
const SECTION: &str = FaceId::WorkFlowSection.name();
const AGENT: &str = FaceId::WorkFlowAgent.name();
/// A row's light under the pointer (the mockup's `--hover`).
const HOVER: &str = FaceId::Hover.name();
/// A key's badge (the keycap).
const KEY: &str = FaceId::WorkFlowKey.name();
/// The detail's action rows, logical px: as tall as the kit's small button (22; its box fills the row) and the mockup's 6 px
/// between two rows (`.detail .acts`).
const ACT_ROW: f32 = 22.0;
const ACT_GAP: f32 = 6.0;
/// A card's fill (drgnx-work-flow.el: the panel's surface), and the text faces on it.
const CARD: &str = FaceId::WorkFlowCard.name();
const CARD_TEXT: &str = FaceId::WorkFlowCardText.name();
const CARD_LABEL: &str = FaceId::WorkFlowCardLabel.name();
const CARD_HEAD: &str = FaceId::WorkFlowCardHeading.name();
/// Names in the code font (a check's selector, a tip), and its card twin.
const CODE: &str = FaceId::WorkFlowCode.name();
const CARD_CODE: &str = FaceId::WorkFlowCardCode.name();
/// The text property that marks a block Glitnir draws over the rows (`glitnir-blocks`): `["ring", ID, X0, X1]` on a
/// card's span of each of its rows, `["rule", KEY, X0, X1]` on a row with a hairline under it (device px).
const BLOCK: &str = "drgnx-work-flow-block";

impl Chip {
    /// The chip's face.
    pub(crate) fn face(self) -> &'static str {
        match self {
            Chip::Ok => FaceId::WorkFlowChipOk.name(),
            Chip::Run => FaceId::WorkFlowChipRun.name(),
            Chip::Held => FaceId::WorkFlowChipHeld.name(),
            Chip::Err => FaceId::WorkFlowChipErr.name(),
            Chip::Wait => FaceId::WorkFlowChipWait.name(),
            Chip::Na => LABEL,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Chip::Ok => "ok",
            Chip::Run => "run",
            Chip::Held => "held",
            Chip::Err => "err",
            Chip::Wait => "wait",
            Chip::Na => "na",
        }
    }
}

/// One cell: its chip and its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub chip: Chip,
    pub text: String,
}

fn cell(chip: Chip, text: impl Into<String>) -> Cell {
    Cell {
        chip,
        text: text.into(),
    }
}

/// Where a task stands in the merge queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Queue {
    #[default]
    None,
    /// Its gates passed; waiting for a batch.
    Ready,
    /// In the batch being checked.
    Batch,
}

/// What the hub knows of one task.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TaskFacts {
    pub id: String,
    pub n: i64,
    pub title: String,
    pub status: String,
    /// The agent's label.
    pub agent: Option<String>,
    /// Its evidence, oldest first.
    pub evidence: Vec<Evidence>,
    pub queue: Queue,
    /// The state of the merge that carries it (its newest generation), when one does: the merge chip reads it.
    pub merge: Option<norn::lifecycle::merge::State>,
    /// Why a gate holds it (its open `gate` card), when one does.
    pub held: Option<String>,
    /// That card's id (its actions: `job/card`).
    pub card: Option<i64>,
    /// Where its tree started.
    pub base: Option<String>,
    /// Its commits after the base, oldest first.
    pub commits: Vec<CommitFact>,
    /// Its agent's session on the map (its label there, when the model is the agent's name), minutes, spend and
    /// context used (percent).
    pub session: Option<String>,
    pub minutes: Option<u64>,
    pub spend: Option<String>,
    pub context: Option<u8>,
}

/// One commit of a task's branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommitFact {
    pub sha: String,
    pub subject: String,
    /// It changes test paths only (the pack's test globs).
    pub tests: bool,
}

/// One task's row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Task {
    pub id: String,
    pub label: String,
    pub title: String,
    pub agent: Option<String>,
    pub cells: [Cell; 6],
    pub held: Option<String>,
    pub card: Option<i64>,
}

/// One member of the merge batch.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Member {
    pub label: String,
    pub title: String,
    /// Its tip, short.
    pub tip: String,
    /// What the queue said to it last (its turn).
    pub said: Option<String>,
}

/// A gate's runs at one tree: the batch's affected groups at the combined tree, or the push tiers at the line's head.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Runs {
    /// The tree the gate judged.
    pub at: String,
    /// The checks it needs there.
    pub checks: Vec<vordr::pack::Check>,
    /// Their runs, oldest first.
    pub evidence: Vec<Evidence>,
}

/// The lens's facts: the job, its pack, its tasks, the batch and the line gate.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Flow {
    pub job: String,
    pub title: String,
    pub pack: Option<Pack>,
    pub tasks: Vec<TaskFacts>,
    /// The merge batch being checked.
    pub batch: Vec<Member>,
    /// Its affected groups' runs, once the groups gate judged it.
    pub groups: Option<Runs>,
    /// The push tiers' runs at the line's head, once a push was asked.
    pub push: Option<Runs>,
    /// The machines' load: (label, slots used, slots), as the map's strip has them.
    pub machines: Vec<(String, u32, u32)>,
    /// The run's spend in USD and its plan's USD budget, when it has one.
    pub cost: Option<(f64, Option<f64>)>,
    /// How many agents the run works with at once, once a task started.
    pub agents: Option<u32>,
    /// The run takes its tasks in an order the user set.
    pub ordered: bool,
    /// Where the run's line started (its first tree's base), once a task started.
    pub base: Option<String>,
}

/// What one Flow view shows: the lens, one task's detail tile, or the Rules tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Lens,
    Detail(String),
    /// The Rules tile, with the selected task its Evidence tab names.
    Rules(Option<String>),
}

/// TASK's cells under PACK (none: the job runs no gates).
pub(crate) fn cells(t: &TaskFacts, pack: Option<&Pack>) -> [Cell; 6] {
    let on = |id: &str| pack.is_some_and(|p| p.on(id));
    let queued = matches!(t.status.as_str(), "" | "open" | "queued");
    let done = matches!(t.status.as_str(), "done" | "merged");
    let brief = if queued {
        cell(Chip::Wait, "queued")
    } else {
        cell(Chip::Ok, "sent")
    };
    // red first: the oldest red run's failing rows
    let red = t
        .evidence
        .iter()
        .find(|e| e.kind == "red" && failing(&e.rows).next().is_some());
    let red_first = if !on("red-first") {
        cell(Chip::Na, "—")
    } else if let Some(r) = red {
        cell(
            Chip::Ok,
            format!("{} failed · base", failing(&r.rows).count()),
        )
    } else if t.status == "in-review" || t.held.is_some() {
        cell(Chip::Held, "no red · held")
    } else if queued {
        cell(Chip::Wait, "—")
    } else {
        cell(Chip::Run, "editing")
    };
    // build: the newest run's rows
    let build = match t.evidence.iter().rev().find(|e| e.kind != "waiver") {
        None if queued => cell(Chip::Wait, "—"),
        None => cell(Chip::Wait, "no run"),
        Some(e) => {
            let fails = failing(&e.rows).count();
            if fails > 0 && e.kind != "red" {
                cell(Chip::Err, format!("{fails} fail"))
            } else if e.kind == "red" {
                cell(Chip::Wait, "red only")
            } else {
                let pass = e.rows.iter().filter(|r| r.verdict == Verdict::Pass).count();
                cell(Chip::Ok, format!("{pass} pass"))
            }
        }
    };
    // the author check: its checks' newest runs, by selector
    let author = match pack.map(checks).filter(|c| !c.is_empty()) {
        None if on("author-check") => cell(Chip::Na, "own tests"),
        None => cell(Chip::Na, "—"),
        Some(cs) => {
            let states: Vec<State> = cs
                .iter()
                .map(|c| {
                    let sel = selector_of(c);
                    let newest = t.evidence.iter().rev().find(|e| e.facts.selector == sel);
                    newest.map_or(State::Missing, |e| {
                        state(&t.evidence, &e.facts.tree_key, &sel)
                    })
                })
                .collect();
            let green = states.iter().filter(|s| **s == State::Green).count();
            let text = format!("{green}/{}", cs.len());
            if states.iter().any(|s| matches!(s, State::Red(_))) {
                cell(Chip::Err, text)
            } else if green == cs.len() {
                cell(Chip::Ok, text)
            } else if red_first.chip == Chip::Held {
                // the author check runs at the tip once red first has its red
                cell(Chip::Na, "waits red")
            } else if queued {
                cell(Chip::Wait, "—")
            } else {
                cell(Chip::Run, text)
            }
        }
    };
    let merge = if done {
        cell(Chip::Ok, "merged")
    } else if t.held.is_some() {
        cell(Chip::Held, "held")
    } else {
        match t.queue {
            Queue::Batch => cell(Chip::Run, "checking"),
            Queue::Ready => cell(Chip::Wait, "ready"),
            Queue::None => cell(Chip::Wait, "—"),
        }
    };
    // the review happens at the plan's end whether the pack gates on it or routes it; advice is no review
    let reviewed = pack.is_some_and(|p| {
        p.rules
            .iter()
            .any(|r| r.id == "review" && r.kind != "advice")
    });
    let review = if reviewed {
        cell(Chip::Wait, "at plan end")
    } else {
        cell(Chip::Na, "—")
    };
    [brief, red_first, build, author, merge, review]
}

/// FLOW's task rows.
pub(crate) fn tasks(flow: &Flow) -> Vec<Task> {
    flow.tasks
        .iter()
        .map(|t| Task {
            id: t.id.clone(),
            label: format!("T{}", t.n),
            title: t.title.clone(),
            agent: t.agent.clone(),
            cells: cells(t, flow.pack.as_ref()),
            held: t.held.clone(),
            card: t.card,
        })
        .collect()
}

/// The lens's model.
pub(crate) fn flow_doc(flow: &Flow) -> Doc {
    let mut d = Doc {
        descriptor: json!({
            "scheme": "links",
            "chain_kinds": [],
            "match_fields": ["label"],
            "lists": ["tasks", "held"],
            "classes": ["selected", "match", "lit", "dim"],
            "flags": [],
            "forms": [{"name": "flow"}],
            "start": "tasks",
        }),
        ..Doc::default()
    };
    let ts = tasks(flow);
    let (mut all, mut held) = (Vec::new(), Vec::new());
    for (i, t) in ts.iter().enumerate() {
        let mut links = Map::new();
        if let Some(up) = i.checked_sub(1).map(|k| &ts[k]) {
            links.insert("up".into(), json!(up.id));
        }
        if let Some(down) = ts.get(i + 1) {
            links.insert("down".into(), json!(down.id));
        }
        let mut fields = vec![
            json!(["label", format!("{} {}", t.label, t.title)]),
            json!(["job", flow.job]),
        ];
        for (g, c) in GATES.iter().zip(&t.cells) {
            fields.push(json!([g, c.chip.name()]));
        }
        if let Some(why) = &t.held {
            fields.push(json!(["held", why]));
            held.push(t.id.clone());
        }
        d.nodes.insert(
            t.id.clone(),
            json!({"id": t.id, "kind": "task", "flags": 0, "navs": {"flow": Value::Object(links)},
                   "fields": fields}),
        );
        all.push(t.id.clone());
    }
    d.lists.insert("tasks".into(), all);
    d.lists.insert("held".into(), held);
    d
}

/// TEXT's width in device px drawn in FACE, in the font the editor says FACE draws in (M measures).
fn text_px(m: &dyn Measure, face: &str, text: &str) -> u32 {
    rodd::fit::width_in(m, Some(face), text).ceil() as u32
}

/// TEXT drawn in FACE cut with an ellipsis to PX device px.
fn fit_px(m: &dyn Measure, face: &str, text: &str, px: u32) -> String {
    rodd::fit::fit_in(m, Some(face), text, px as f32)
}

/// The face C's text is drawn in ([`draw_cell`]): a gate the pack lacks in the label face, else on its chip's.
fn cell_face(c: &Cell) -> &'static str {
    match c.chip {
        Chip::Na => LABEL,
        _ => c.chip.face(),
    }
}

/// The width CELL of GATE takes as [`draw_cell`] draws it, ICON the icons' size.
fn cell_px(m: &dyn Measure, icon: u32, gate: &str, c: &Cell) -> u32 {
    let face = cell_face(c);
    let sp = text_px(m, face, " ");
    match c.chip {
        Chip::Wait if c.text == "—" => icon,
        Chip::Na => text_px(m, face, &c.text),
        Chip::Held => 3 * sp + icon + text_px(m, face, &c.text),
        Chip::Ok if gate == "Author check" => 3 * sp + icon + text_px(m, face, &c.text),
        _ => 2 * sp + text_px(m, face, &c.text),
    }
}

/// The least the task column keeps, in logical px.
const TASK_MIN: f32 = 96.0;

/// The least a gate column keeps when it gives way, in logical px.
const GATE_MIN: f32 = 44.0;

/// The columns' left edges for TS in ENV (device px, M measuring): the task, the agent, then the six gates; and the
/// gates' widths.  Each gate column wants its widest cell or heading, the agent's is its widest agent, each with a gap
/// after.  The task column wants its widest title, up to a third of the window; when the gates' wants don't leave it
/// that, the widest gate columns give way first (their cells are cut, [`fit_cell`]), down to [`GATE_MIN`] each, and
/// only then the titles, down to [`TASK_MIN`].
fn columns(ts: &[Task], env: &ViewEnv, m: &dyn Measure) -> (Vec<u32>, Vec<u32>) {
    let (icon, gap) = (dpx(env, 14.0), dpx(env, 10.0));
    let mut gates: Vec<u32> = GATES
        .iter()
        .map(|g| icon + text_px(m, LABEL, " ") + text_px(m, LABEL, g))
        .collect();
    for t in ts {
        for (i, c) in t.cells.iter().enumerate() {
            gates[i] = gates[i].max(cell_px(m, icon, GATES[i], c));
        }
    }
    let agent = ts
        .iter()
        .map(|t| text_px(m, LABEL, t.agent.as_deref().unwrap_or("—")))
        .chain([text_px(m, LABEL, "Agent")])
        .max()
        .unwrap_or(0);
    let fixed = agent + gap + gap * gates.len() as u32;
    let title = ts
        .iter()
        .map(|t| text_px(m, LABEL, &format!("{}  ", t.label)) + text_px(m, TEXT, &t.title) + gap)
        .max()
        .unwrap_or(0)
        .min(env.width_px / 3)
        .max(dpx(env, TASK_MIN));
    let room = env.width_px.saturating_sub(fixed + title);
    if gates.iter().sum::<u32>() > room {
        // the highest level L with every gate cut to L (but not below its least) fitting ROOM, or the leasts
        let least = dpx(env, GATE_MIN);
        let at_level = |l: u32| -> u32 { gates.iter().map(|&g| g.min(l.max(least))).sum() };
        let (mut lo, mut hi) = (0, gates.iter().copied().max().unwrap_or(0));
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if at_level(mid) <= room {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        gates = gates.iter().map(|&g| g.min(lo.max(least))).collect();
    }
    let right = fixed + gates.iter().sum::<u32>();
    let task = env.width_px.saturating_sub(right).max(dpx(env, TASK_MIN));
    let mut at = vec![0, task];
    let mut x = task + agent + gap;
    for g in &gates {
        at.push(x);
        x += g + gap;
    }
    (at, gates)
}

/// C, a cell of GATE, with its text cut so the cell is at most W device px wide as [`draw_cell`] draws it (M
/// measuring, ICON the icons' size).
fn fit_cell(m: &dyn Measure, icon: u32, gate: &str, c: &Cell, w: u32) -> Cell {
    let px = cell_px(m, icon, gate, c);
    if px <= w || (c.chip == Chip::Wait && c.text == "—") {
        return c.clone();
    }
    let face = cell_face(c);
    let room = w.saturating_sub(px - text_px(m, face, &c.text));
    Cell {
        text: fit_px(m, face, &c.text, room),
        ..c.clone()
    }
}

/// V logical px in ENV's device px.
fn dpx(env: &ViewEnv, v: f32) -> u32 {
    (f64::from(v) * f64::from(env.scale) + 0.5 + 1e-9).floor() as u32
}

/// The icons one build of rows draws (each image once, for the patch), 14 logical px square.
struct Pics {
    px: u32,
    out: Vec<(ImageId, String)>,
}

impl Pics {
    fn new(env: &ViewEnv) -> Self {
        Pics {
            px: dpx(env, 14.0),
            out: Vec::new(),
        }
    }

    /// Icon NAME here (ALT on a terminal, or where the icon has no file).
    fn put(&mut self, b: &mut RowBuilder, name: &str, alt: &str) {
        match crate::view::icons::svg(name, self.px) {
            Some((id, svg)) => {
                if !self.out.iter().any(|(i, _)| *i == id) {
                    self.out.push((id, svg));
                }
                b.image(id, alt);
            }
            None => {
                b.push(alt, None);
            }
        }
    }
}

/// A chip here: ICON (none: text alone) and TEXT on FACE's tint, the icon in the chip's colour.
fn chip(b: &mut RowBuilder, pics: &mut Pics, icon: Option<(&str, &str)>, text: &str, face: &str) {
    let start = b.pos();
    b.push(" ", None);
    if let Some((name, alt)) = icon {
        pics.put(b, name, alt);
        b.push(" ", None);
    }
    b.push(text, None).push(" ", None);
    let end = b.pos();
    b.face(start, end, face);
}

/// The strip under the run's line, when it has anything to say: a chip per task a gate holds (why, its card's words,
/// carrying the task's id) with its jump key's badge (`g N`: the Nth held task), the push the line gate leaves to the
/// user once its tiers are green; at the window's right edge the run's cost (against its plan's budget) and each
/// machine's load.
fn strip_row(
    flow: &Flow,
    ts: &[Task],
    env: &ViewEnv,
    fonts: &dyn Measure,
    pics: &mut Pics,
) -> Option<Row> {
    let held: Vec<&Task> = ts.iter().filter(|t| t.held.is_some()).collect();
    let push_green = flow
        .push
        .as_ref()
        .is_some_and(|p| tally(p).0 == p.checks.len());
    if held.is_empty() && !push_green && flow.cost.is_none() && flow.machines.is_empty() {
        return None;
    }
    // the right part: the cost, then a chip per machine (" ", icon, " label u/n ")
    let cost = flow.cost.map(|(spent, limit)| match limit {
        Some(l) => format!("${spent:.2} / ${l:.0}"),
        None => format!("${spent:.2}"),
    });
    let machines: Vec<String> = flow
        .machines
        .iter()
        .map(|(label, used, total)| format!("{label} {used}/{total}"))
        .collect();
    let (sp, gap) = (text_px(fonts, LABEL, " "), dpx(env, 6.0));
    let (held_face, wait_face) = (Chip::Held.face(), Chip::Wait.face());
    // a chip's width as `chip' draws it in FACE: its spaces, its icon (its placeholder counted too) and its text
    let chip_px = |text: &str, icon: bool, face: &str| {
        let csp = text_px(fonts, face, " ");
        2 * csp + text_px(fonts, face, text) + if icon { 2 * csp + pics.px } else { 0 }
    };
    let mut width = cost
        .as_ref()
        .map_or(0, |c| chip_px(c, false, wait_face) + sp + gap)
        + machines
            .iter()
            .map(|m| chip_px(m, true, wait_face) + sp + gap)
            .sum::<u32>();
    // the left part fits before it: the push's words stay whole, the held tasks' reasons share what is left (each
    // keeps room for a word and its ellipsis); when even that does not fit, the right part gives way
    let push = push_green.then(|| format!("push job/{}? gate green", flow.job));
    let fixed = push
        .as_ref()
        .map_or(0, |p| chip_px(p, true, held_face) + 2 * sp)
        + held
            .iter()
            .enumerate()
            .map(|(i, t)| {
                chip_px(&format!("{} held: ", t.label), true, held_face)
                    + text_px(fonts, KEY, &format!(" g{} ", i + 1))
                    + 2 * sp
            })
            .sum::<u32>();
    let least = u32::try_from(held.len()).unwrap_or(0) * text_px(fonts, held_face, "word…");
    let room_with = |width: u32| {
        if width > 0 {
            env.width_px.saturating_sub(width + dpx(env, 4.0) + gap)
        } else {
            env.width_px
        }
    };
    if room_with(width) < fixed + least {
        width = 0;
    }
    let stop = env.width_px.saturating_sub(width + dpx(env, 4.0));
    let room = room_with(width);
    let each = room.saturating_sub(fixed) / u32::try_from(held.len().max(1)).unwrap_or(1);
    let mut b = RowBuilder::new("needs");
    for (i, t) in held.iter().enumerate() {
        if i > 0 {
            b.push("  ", None);
        }
        let start = b.pos();
        let why = t.held.as_deref().unwrap_or_default();
        let why = fit_px(fonts, held_face, why, each);
        chip(
            &mut b,
            pics,
            Some(("flag", "⚑")),
            &format!("{} held: {why}", t.label),
            Chip::Held.face(),
        );
        b.push(&format!(" g{} ", i + 1), Some(KEY));
        let end = b.pos();
        b.prop(start, end, "drgnx-work-id", json!(t.id));
    }
    if let Some(p) = &push {
        if !held.is_empty() {
            b.push("  ", None);
        }
        chip(&mut b, pics, Some(("flag", "⚑")), p, Chip::Held.face());
    }
    if width > 0 {
        b.stop(stop);
        if let Some(c) = &cost {
            chip(&mut b, pics, None, c, Chip::Wait.face());
            b.push(" ", None);
        }
        for m in &machines {
            chip(&mut b, pics, Some(("server", "▣")), m, Chip::Wait.face());
            b.push(" ", None);
        }
    }
    Some(b.finish())
}

/// A gate column's icon (Lucide, as the mockup's headings).
fn gate_icon(gate: &str) -> &'static str {
    match gate {
        "Brief" => "file-text",
        "Red first" => "flask-conical",
        "Build" => "pencil",
        "Author check" => "shield",
        "Merge batch" => "git-merge",
        _ => "eye",
    }
}

/// CELL drawn whole at the cursor of B (its column fits it: [`columns`]): a waiting cell with nothing to say is an
/// empty ring; a passed author check carries a check, a held cell a lock; a gate the pack lacks (or one that waits on
/// another) is its words in the label face.
fn draw_cell(b: &mut RowBuilder, pics: &mut Pics, gate: &str, c: &Cell) {
    let text = &c.text;
    match c.chip {
        Chip::Wait if c.text == "—" => {
            let start = b.pos();
            pics.put(b, "circle", "○");
            let end = b.pos();
            b.face(start, end, LABEL);
        }
        Chip::Na => {
            b.push(text, Some(LABEL));
        }
        Chip::Ok if gate == "Author check" => {
            chip(b, pics, Some(("check", "✓")), text, c.chip.face())
        }
        Chip::Held => chip(b, pics, Some(("lock", "!")), text, c.chip.face()),
        _ => chip(b, pics, None, text, c.chip.face()),
    }
}

/// The lens's rows for ENV and the icons they draw: the strip ([`strip_row`]: the needs-you chips, one per held task
/// carrying its id, the push, the cost and the machines), the run's line, the column headings with their icons, a row per task (its id, title, agent and a chip per gate, carrying
/// the task's id and its gate card), then the merge batch ([`batch_rows`]) and the line gate ([`line_rows`]).  FONTS
/// measure the columns ([`columns`]).  The rule pack is its own tile ([`rules_rows`]).
pub(crate) fn flow_rows(
    flow: &Flow,
    env: &ViewEnv,
    fonts: &dyn Measure,
) -> (Vec<Row>, Vec<(ImageId, String)>) {
    let mut pics = Pics::new(env);
    let ts = tasks(flow);
    let (at, widths) = columns(&ts, env, fonts);
    let (gap, icon) = (dpx(env, 10.0), dpx(env, 14.0));
    let done = ts.iter().filter(|t| t.cells[4].chip == Chip::Ok).count();
    let mut head = RowBuilder::new("head");
    pics.put(&mut head, "list-checks", "≡");
    head.push(" ", None)
        .push(&flow.title, Some(HEAD))
        .push(
            &format!(
                "  plan run · job/{} · rules {}",
                flow.job,
                flow.pack.as_ref().map_or_else(
                    || "none".to_owned(),
                    |p| format!("{} v{}", p.name, p.version)
                )
            ),
            Some(LABEL),
        )
        .push("  ", None);
    // the run's meta chips (the mockup): how many agents at once and its order, the tasks done, its base
    if let Some(n) = flow.agents {
        let mut words = if n == 1 {
            "one agent".to_owned()
        } else {
            format!("{n} agents")
        };
        if flow.ordered {
            words.push_str(" · in order");
        }
        chip(&mut head, &mut pics, None, &words, Chip::Wait.face());
        head.push(" ", None);
    }
    chip(
        &mut head,
        &mut pics,
        None,
        &format!("{done} / {} done", ts.len()),
        Chip::Wait.face(),
    );
    if let Some(base) = &flow.base {
        head.push(" ", None);
        chip(
            &mut head,
            &mut pics,
            None,
            &format!("base {}", &base[..base.len().min(7)]),
            Chip::Wait.face(),
        );
    }
    // the strip first, under the lens bar, then the run's line (the mockup)
    let mut rows: Vec<Row> = strip_row(flow, &ts, env, fonts, &mut pics)
        .into_iter()
        .collect();
    rows.push(head.finish());
    let mut cols = RowBuilder::new("cols");
    strut(&mut cols, env, 24.0);
    for (i, name) in ["Task", "Agent"].iter().chain(GATES.iter()).enumerate() {
        cols.stop(at[i]);
        if i >= 2 {
            let start = cols.pos();
            pics.put(&mut cols, gate_icon(name), " ");
            cols.push(" ", None);
            let end = cols.pos();
            cols.face(start, end, LABEL);
            let room = widths[i - 2].saturating_sub(icon + text_px(fonts, LABEL, " "));
            if text_px(fonts, LABEL, name) <= room {
                cols.push(name, Some(LABEL));
            } else {
                // no room for the word: the icon alone, the word its help-echo (never a stub like "B…")
                cols.prop(start, end, "help-echo", json!(name));
            }
        } else {
            cols.push(name, Some(LABEL));
        }
    }
    rule(&mut cols, "cols", env);
    rows.push(cols.finish());
    if ts.is_empty() {
        let mut b = RowBuilder::new("none");
        b.push("No tasks yet.", Some(LABEL));
        rows.push(b.finish());
    }
    for t in &ts {
        let mut b = RowBuilder::new(format!("task:{}", t.id));
        strut(&mut b, env, 30.0);
        let start = b.pos();
        let label = format!("{}  ", t.label);
        let room = at[1].saturating_sub(text_px(fonts, LABEL, &label) + gap);
        b.push(&label, Some(LABEL))
            .push(&fit_px(fonts, TEXT, &t.title, room), Some(TEXT));
        b.stop(at[1])
            .push(t.agent.as_deref().unwrap_or("—"), Some(LABEL));
        for (i, c) in t.cells.iter().enumerate() {
            b.stop(at[i + 2]);
            draw_cell(
                &mut b,
                &mut pics,
                GATES[i],
                &fit_cell(fonts, icon, GATES[i], c, widths[i]),
            );
        }
        let end = b.pos();
        b.prop(start, end, "drgnx-work-id", json!(t.id));
        b.prop(start, end, "mouse-face", json!(HOVER));
        if let Some(card) = t.card {
            b.prop(start, end, FaceId::WorkCard.name(), json!(card));
        }
        rule(&mut b, &format!("task:{}", t.id), env);
        rows.push(b.finish());
    }
    let mut blank = RowBuilder::new("gap");
    blank.push("", None);
    rows.push(blank.finish());
    rows.extend(card_rows(flow, env, fonts, &mut pics));
    (rows, pics.out)
}

/// B's row padded to LOGICAL px high (the mockup's rows): a strut first, a 1 px space that high; none on a terminal.
fn strut(b: &mut RowBuilder, env: &ViewEnv, logical: f32) {
    if env.display == Display::Gui {
        b.space(1, dpx(env, logical), TEXT);
    }
}

/// B's row, keyed KEY, as a rule block (`BLOCK`): a hairline under it across the table, which Glitnir draws.
fn rule(b: &mut RowBuilder, key: &str, env: &ViewEnv) {
    let end = b.pos();
    b.prop(0, end, BLOCK, json!(["rule", key, 0, env.width_px]));
}

/// RUNS' checks at their tree: (green, red).
fn tally(r: &Runs) -> (usize, usize) {
    let (mut green, mut red) = (0, 0);
    for c in &r.checks {
        match state(&r.evidence, &r.at, &selector_of(c)) {
            State::Green => green += 1,
            State::Red(_) => red += 1,
            State::Missing => {}
        }
    }
    (green, red)
}

/// The machine a run ran on (its platform's part after `/`).
fn machine(e: &Evidence) -> &str {
    e.facts
        .platform
        .rsplit('/')
        .next()
        .unwrap_or(&e.facts.platform)
}

/// One piece of a card's line.
enum Piece {
    /// Text in a face.
    Text(String, &'static str),
    /// An icon (name, alt) in a face.
    Icon(&'static str, &'static str, &'static str),
    /// A chip: its icon, text and face ([`chip`]).
    Chip(Option<(&'static str, &'static str)>, String, &'static str),
    /// The next piece starts this many px into the card's content.
    At(u32),
}

/// A line per machine that ran any of RUNS' checks at their tree: each check's newest run there, its name in the code
/// face, then a tick in the ok face when it passed, a cross in the error face when it failed.
fn machine_lines(r: &Runs) -> Vec<Vec<Piece>> {
    let mut machines: Vec<&str> = Vec::new();
    for e in r.evidence.iter().filter(|e| e.facts.tree_key == r.at) {
        if !machines.contains(&machine(e)) {
            machines.push(machine(e));
        }
    }
    let mut out = Vec::new();
    for m in machines {
        let mut line = vec![Piece::Text(format!("{m}:"), LABEL)];
        for c in &r.checks {
            let sel = selector_of(c);
            let Some(e) =
                r.evidence.iter().rev().find(|e| {
                    e.facts.tree_key == r.at && e.facts.selector == sel && machine(e) == m
                })
            else {
                continue;
            };
            let ok = failing(&e.rows).next().is_none();
            line.push(Piece::Text("  ".into(), LABEL));
            line.push(Piece::Text(c.name.clone(), CODE));
            line.push(Piece::Text(" ".into(), LABEL));
            line.push(if ok {
                Piece::Icon("check", "✓", Chip::Ok.face())
            } else {
                Piece::Icon("x", "✗", Chip::Err.face())
            });
        }
        out.push(line);
    }
    out
}

/// TREE short.
fn short(tree: &str) -> &str {
    &tree[..tree.len().min(7)]
}

/// A batch member's note: what the queue SAID to it, with the job's task ids named by their labels (NAMES, id to
/// label), and what the merge-notes check found on it (AUDITED).
pub fn note(
    said: Option<&str>,
    audited: Option<&str>,
    names: &[(String, String)],
) -> Option<String> {
    let said = said.map(|s| {
        let mut ids: Vec<&(String, String)> = names.iter().collect();
        // longest first, so an id never replaces the head of a longer one
        ids.sort_by_key(|(id, _)| std::cmp::Reverse(id.len()));
        let mut s = s.to_owned();
        for (id, label) in ids {
            s = s.replace(id.as_str(), label);
        }
        s
    });
    match (said, audited) {
        (Some(s), Some(a)) => Some(format!("{s} · {a}")),
        (s, a) => s.or_else(|| a.map(str::to_owned)),
    }
}

/// The merge batch card's lines, its content CW px wide (FONTS measure): its heading with the affected groups' chip
/// (green of listed at the combined tree), a line per member (its label and title, its tip in the code face, what the
/// queue said to it right-aligned at the content's edge), its groups' runs per machine, and what a red does.
fn batch_lines(flow: &Flow, cw: u32, fonts: &dyn Measure) -> Vec<Vec<Piece>> {
    let mut head = vec![
        Piece::Icon("git-merge", " ", LABEL),
        Piece::Text(format!(" Merge batch → job/{}", flow.job), HEAD),
    ];
    if flow.batch.is_empty() {
        head.push(Piece::Text("  empty".into(), LABEL));
    }
    if let Some(g) = &flow.groups {
        let (green, red) = tally(g);
        let face = if red > 0 {
            Chip::Err
        } else if green == g.checks.len() {
            Chip::Ok
        } else {
            Chip::Run
        };
        head.push(Piece::Text("  ".into(), LABEL));
        head.push(Piece::Chip(
            None,
            format!("affected groups {green}/{}", g.checks.len()),
            face.face(),
        ));
    }
    let mut out = vec![head];
    let (tip_at, said_at) = (cw * 2 / 5, cw * 3 / 5);
    let fit = |s: &str, px: u32| fit_px(fonts, LABEL, s, px);
    let tip_w = text_px(fonts, LABEL, "tip ")
        + text_px(fonts, CODE, "0000000")
        + text_px(fonts, LABEL, "  ");
    for m in &flow.batch {
        let label = format!("{}  ", m.label);
        let room = tip_at.saturating_sub(text_px(fonts, TEXT, &label) + 8);
        let mut line = vec![
            Piece::Text(label, TEXT),
            Piece::Text(fit(&m.title, room), LABEL),
            Piece::At(tip_at),
            Piece::Text("tip ".into(), LABEL),
            Piece::Text(m.tip.clone(), CODE),
        ];
        if let Some(said) = &m.said {
            let said = fit(said, cw.saturating_sub(said_at.max(tip_at + tip_w)));
            line.push(Piece::At(cw.saturating_sub(text_px(fonts, LABEL, &said))));
            line.push(Piece::Text(said, LABEL));
        }
        out.push(line);
    }
    if let Some(g) = &flow.groups {
        out.extend(machine_lines(g));
    }
    let footer = "On a red: each tip reruns alone, in parallel; red tips go back to their tasks, the rest merge.";
    out.push(vec![Piece::Text(fit(footer, cw), LABEL)]);
    out
}

/// The line gate card's lines (the pack's push gate), its content CW px wide: its heading with the tiers' chip at the
/// tree it judged (green, how many of the tiers, or red), the tiers' runs per machine and the note that the push
/// stays the user's; before any push was asked, the heading says so.
fn line_lines(flow: &Flow, cw: u32, fonts: &dyn Measure) -> Vec<Vec<Piece>> {
    let mut head = vec![
        Piece::Icon("git-branch", " ", LABEL),
        Piece::Text(format!(" Line gate · push job/{}", flow.job), HEAD),
    ];
    let Some(p) = &flow.push else {
        head.push(Piece::Text("  no push asked yet".into(), LABEL));
        return vec![head];
    };
    let (green, red) = tally(p);
    let n = p.checks.len();
    let (face, text) = if red > 0 {
        (Chip::Err, format!("{red} red at {}", short(&p.at)))
    } else if green == n {
        (Chip::Ok, format!("green on {}", short(&p.at)))
    } else {
        (Chip::Run, format!("{green}/{n} at {}", short(&p.at)))
    };
    head.push(Piece::Text("  ".into(), LABEL));
    head.push(Piece::Chip(None, text, face.face()));
    let mut out = vec![head];
    out.extend(machine_lines(p));
    let note = "Pushing needs you (push.ci, Ask): the gate only refuses an early push.";
    out.push(vec![Piece::Text(fit_px(fonts, LABEL, note, cw), LABEL)]);
    out
}

/// FACE on a card: the text faces have card twins that carry its fill (one face per span: a fill run under the text's
/// runs replaced their faces where the rows were inserted, so they never overlap); a chip keeps its own tint.
fn on_card(face: &'static str) -> &'static str {
    match face {
        TEXT => CARD_TEXT,
        LABEL => CARD_LABEL,
        CODE => CARD_CODE,
        HEAD => CARD_HEAD,
        f => f,
    }
}

/// B's next piece starts at PX, the space up to it in the card's fill.
fn card_gap(b: &mut RowBuilder, px: u32) {
    let s = b.pos();
    b.stop(px);
    let e = b.pos();
    b.face(s, e, CARD);
}

/// LINE of card ID drawn on B between X0 and X1 (device px), its content PAD in: the space before X0 bare, the card's
/// span filled up to X1 (its gaps in [`CARD`], its text in the faces' card twins: [`on_card`]) and marked as the ring
/// block ID (`BLOCK`: Glitnir draws the ring).
fn put_line(
    b: &mut RowBuilder,
    pics: &mut Pics,
    line: Vec<Piece>,
    id: &str,
    x0: u32,
    x1: u32,
    pad: u32,
) {
    if x0 > 0 {
        b.stop(x0);
    }
    let start = b.pos();
    card_gap(b, x0 + pad);
    for p in line {
        match p {
            Piece::Text(t, f) => {
                b.push(&t, Some(on_card(f)));
            }
            Piece::Icon(name, alt, f) => {
                let s = b.pos();
                pics.put(b, name, alt);
                let e = b.pos();
                b.face(s, e, on_card(f));
            }
            Piece::Chip(icon, t, f) => chip(b, pics, icon, &t, f),
            Piece::At(px) => card_gap(b, x0 + pad + px),
        }
    }
    card_gap(b, x1);
    let end = b.pos();
    b.prop(start, end, BLOCK, json!(["ring", id, x0, x1]));
}

/// The batch and line gate cards side by side under the tasks (the line gate only when the pack runs the push gate;
/// else the batch's card spans the table), a row per line, keyed `cards:N`.
fn card_rows(flow: &Flow, env: &ViewEnv, fonts: &dyn Measure, pics: &mut Pics) -> Vec<Row> {
    let (w, gap, pad, edge) = (env.width_px, dpx(env, 10.0), dpx(env, 10.0), dpx(env, 2.0));
    let line_on = flow.pack.as_ref().is_some_and(|p| p.on("push-gate"));
    let right_x1 = w.saturating_sub(edge);
    let (left_x1, right_x0) = if line_on {
        (w / 2 - gap / 2, w / 2 + gap / 2)
    } else {
        (right_x1, right_x1)
    };
    let cw = |x0: u32, x1: u32| x1.saturating_sub(x0 + 2 * pad);
    let mut left = batch_lines(flow, cw(0, left_x1), fonts).into_iter();
    let mut right = if line_on {
        line_lines(flow, cw(right_x0, right_x1), fonts)
    } else {
        Vec::new()
    }
    .into_iter();
    let mut rows = Vec::new();
    for i in 0.. {
        let (l, r) = (left.next(), right.next());
        if l.is_none() && r.is_none() {
            break;
        }
        let mut b = RowBuilder::new(format!("cards:{i}"));
        if let Some(l) = l {
            put_line(&mut b, pics, l, "batch", 0, left_x1, pad);
        }
        if let Some(r) = r {
            put_line(&mut b, pics, r, "line", right_x0, right_x1, pad);
        }
        rows.push(b.finish());
    }
    rows
}

/// How the hub holds rule ID (the Rules tile's third column).
fn how(id: &str) -> &'static str {
    match id {
        "red-first" => "checked at the merge over every commit in base..tip",
        "author-check" => "the task can't reach \"ready to merge\" without it",
        "affected-groups" => "groups from the base's affected.eld; per-tip reruns on red",
        "push-gate" => "push gate; results reused by tree key",
        "merge-notes" => "a notes record per hunk is required; its content is the agent's",
        "flake-hold" => "a test that failed then passed on the same facts holds the merge",
        "trailers" => "checked over base..tip; no waiver passes it",
        _ => "",
    }
}

/// The Rules tile's rows for ENV and their icons: its heading (with TASK, the selected task, its Evidence tab), the columns (Rule, Kind, How the hub holds it), a row
/// per rule with its kind as a chip (enforced with a lock, checked and routing in the accent).
pub(crate) fn rules_rows(
    flow: &Flow,
    task: Option<&str>,
    env: &ViewEnv,
    fonts: &dyn Measure,
) -> (Vec<Row>, Vec<(ImageId, String)>) {
    let mut pics = Pics::new(env);
    let (kind_at, how_at) = (env.width_px * 2 / 5, env.width_px * 2 / 5 + dpx(env, 100.0));
    let mut head = RowBuilder::new("rules-head");
    pics.put(&mut head, "shield", " ");
    head.push(" ", None);
    let Some(p) = &flow.pack else {
        head.push("Rules", Some(HEAD))
            .push("  this run has no rule pack", Some(LABEL));
        return (vec![head.finish()], pics.out);
    };
    head.push(&format!("Rules · {} v{}", p.name, p.version), Some(HEAD));
    // the tile's other tab: the selected task's evidence (`e')
    if let Some(t) = task.and_then(|id| tasks(flow).into_iter().find(|t| t.id == id)) {
        head.push("     ", None)
            .push(&format!("Evidence · {}", t.label), Some(LABEL));
    }
    let mut rows = vec![head.finish()];
    let mut cols = RowBuilder::new("rules-cols");
    cols.push("Rule", Some(LABEL))
        .stop(kind_at)
        .push("Kind", Some(LABEL))
        .stop(how_at)
        .push("How the hub holds it", Some(LABEL));
    rows.push(cols.finish());
    for r in &p.rules {
        let mut b = RowBuilder::new(format!("rule:{}", r.id));
        b.push(
            &fit_px(fonts, TEXT, &r.doc, kind_at.saturating_sub(8)),
            Some(TEXT),
        )
        .stop(kind_at);
        let lock = (r.kind == "enforced").then_some(("lock", "!"));
        let face = if r.kind == "enforced" {
            Chip::Ok.face()
        } else {
            Chip::Run.face()
        };
        chip(&mut b, &mut pics, lock, &r.kind, face);
        b.stop(how_at).push(
            &fit_px(
                fonts,
                LABEL,
                how(&r.id),
                env.width_px.saturating_sub(how_at),
            ),
            Some(LABEL),
        );
        rows.push(b.finish());
    }
    (rows, pics.out)
}

/// TEXT drawn in FACE in lines at most PX device px wide as FONTS measure them (less the fit's slack), broken at
/// spaces (a word longer than a line is cut).
fn wrap(fonts: &dyn Measure, face: Option<&str>, text: &str, px: u32) -> Vec<String> {
    let room = px as f32 - rodd::fit::SLACK;
    let wide = |s: &str| rodd::fit::width_in(fonts, face, s) > room;
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && wide(&format!("{line} {word}")) {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if wide(&line) {
            out.push(rodd::fit::fit_in(fonts, face, &line, px as f32));
            line.clear();
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// A button in B: the kit's (`Comp::Button`, its key a `KeyHint`); PRIMARY: the filled one.
fn button(b: &mut RowBuilder, env: &ViewEnv, label: &str, key: &str, primary: bool) {
    kit::expand(b, &kit_env(env), &kit_button(label, key, primary));
}

/// The registered command a detail button's KEY is bound to (the key profiles bind the same ids): a click runs it.
fn command_of(key: &str) -> Option<&'static str> {
    match key {
        "r" => Some("work-flow-run-red"),
        "s" => Some("work-flow-tell-agent"),
        "w" => Some("work-flow-waive"),
        "e" => Some("work-flow-evidence"),
        _ => None,
    }
}

fn kit_button(label: &str, key: &str, primary: bool) -> Comp {
    Comp::Button {
        label: label.to_owned(),
        style: if primary {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Secondary
        },
        size: Size::Sm,
        state: KitState::Rest,
        key: Some(key.to_owned()),
        action: command_of(key).map(|id| rodd::kit::Action {
            kind: "work-command".to_owned(),
            args: vec![json!(id)],
        }),
    }
}

/// [`button`]'s width in device px, as M measures what the kit expands it to: each stretch of text in its face, each
/// pad as wide as the kit made it.
fn button_px(m: &dyn Measure, env: &ViewEnv, label: &str, key: &str, primary: bool) -> u32 {
    let mut b = RowBuilder::new("measure");
    button(&mut b, env, label, key, primary);
    row_px(m, &b.finish())
}

/// ROW's width in device px: its pads their own width, the rest each run's text in its face (the last run over a
/// char wins, as an overlay does).
pub(crate) fn row_px(m: &dyn Measure, row: &rodd::Row) -> u32 {
    let mut total = 0.0f32;
    let mut piece = String::new();
    let mut face: Option<&str> = None;
    for (i, c) in row.text.chars().enumerate() {
        let i = i as u32;
        let pad = row.spaces.iter().find(|s| s.0 == i).map(|s| s.1);
        let f = row
            .runs
            .iter()
            .rev()
            .find(|r| r.0 <= i && i < r.1)
            .map(|r| r.2.as_str());
        if pad.is_some() || f != face {
            if !piece.is_empty() {
                total += rodd::fit::width_in(m, face, &piece);
                piece.clear();
            }
            face = f;
        }
        match pad {
            Some(w) => total += w as f32,
            None => piece.push(c),
        }
    }
    if !piece.is_empty() {
        total += rodd::fit::width_in(m, face, &piece);
    }
    total.ceil() as u32
}

/// The blank row between two rows of buttons (`ACT_GAP`; none on a terminal), keyed `d:gap` and what follows `d:` in KEY.
fn act_gap(key: &str, env: &ViewEnv) -> Row {
    let mut b = RowBuilder::new(format!("d:gap{}", key.trim_start_matches("d:")));
    strut(&mut b, env, ACT_GAP);
    b.finish()
}

/// The rows of buttons (label, key, primary) keyed KEY, KEY:2, …: side by side, a gap between, as many to a row as
/// ENV's width holds (a narrow tile drew two buttons 3 px past its edge), a gap row between rows.
fn buttons(key: &str, list: &[(&str, &str, bool)], env: &ViewEnv, fonts: &dyn Measure) -> Vec<Row> {
    let gap = text_px(fonts, LABEL, " ");
    let mut rows = Vec::new();
    let mut row: Option<(RowBuilder, u32)> = None;
    let mut made = 0;
    for &(label, k, primary) in list {
        let w = button_px(fonts, env, label, k, primary);
        match &mut row {
            // the slack a fit keeps: the sum may run a few px short of what the editor draws
            Some((b, x)) if *x + gap + w + rodd::fit::SLACK as u32 <= env.width_px => {
                b.push(" ", None);
                button(b, env, label, k, primary);
                *x += gap + w;
            }
            _ => {
                if let Some((b, _)) = row.take() {
                    rows.push(b.finish());
                    rows.push(act_gap(&format!("{key}:{made}"), env));
                }
                made += 1;
                let mut b = RowBuilder::new(if made == 1 {
                    key.to_owned()
                } else {
                    format!("{key}:{made}")
                });
                strut(&mut b, env, ACT_ROW);
                button(&mut b, env, label, k, primary);
                row = Some((b, w));
            }
        }
    }
    if let Some((b, _)) = row {
        rows.push(b.finish());
    }
    rows
}

/// What clears a hold of GATE (a column of [`GATES`]).
fn clears(gate: &str) -> &'static str {
    match gate {
        "Red first" => {
            "Any run of the task's tests on its test commit's tree where those rows fail. The agent's own run \
             counts; else Run the red starts one."
        }
        "Author check" => "The pack's author checks green on the tip's tree.",
        "Build" => "A green run on the tip's tree.",
        _ => "What the hold names, fixed on a new tip; then Check again.",
    }
}

/// One run's cell of the evidence table: its job, the machine it ran on and its rows' counts.
fn run_cell(e: &Evidence) -> String {
    let pass = e.rows.iter().filter(|r| r.verdict == Verdict::Pass).count();
    let fail = failing(&e.rows).count();
    let host = e.facts.platform.rsplit('/').next().unwrap_or_default();
    let mut s = format!("job {} · {host} · {pass} pass", e.job);
    if fail > 0 {
        s.push_str(&format!(" · {fail} failed"));
    }
    s
}

/// The commits block of task FACTS for a tile CHARS wide: its base .. tip and each commit (its number, short sha,
/// tests or code, subject), as the merge gate last checked them.
fn commits_lines(facts: &TaskFacts, px: u32, fonts: &dyn Measure) -> Vec<String> {
    let short = |s: &str| s.chars().take(7).collect::<String>();
    let Some(base) = &facts.base else {
        return Vec::new();
    };
    let Some(tip) = facts.commits.last() else {
        return vec![format!("base {}", short(base))];
    };
    let n = facts.commits.len();
    let mut out = vec![format!(
        "base {} .. tip {} · {n} commit{}",
        short(base),
        short(&tip.sha),
        if n == 1 { "" } else { "s" }
    )];
    for (i, c) in facts.commits.iter().enumerate() {
        let kind = if c.tests { "tests" } else { "code" };
        out.push(fit_px(
            fonts,
            LABEL,
            &format!("{} {} {kind} · {}", i + 1, short(&c.sha), c.subject),
            px,
        ));
    }
    out
}

/// The agent's avatar (hub-orchestration.html `.who`): a 16 logical px circle in COLOUR with INITIAL cut out of it,
/// so the tile's own colour shows through, as the mockup's letter in `--editor`.
fn avatar(env: &ViewEnv, initial: char, colour: &str) -> (ImageId, String) {
    let px = dpx(env, 16.0);
    let r = f64::from(px) / 2.0;
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{px}\" height=\"{px}\" viewBox=\"0 0 {px} {px}\">\
         <mask id=\"m\"><rect width=\"{px}\" height=\"{px}\" fill=\"white\"/>\
         <text x=\"{r}\" y=\"{r}\" dy=\"0.35em\" text-anchor=\"middle\" font-family=\"sans-serif\" \
         font-weight=\"700\" font-size=\"{fs}\" fill=\"black\">{initial}</text></mask>\
         <circle cx=\"{r}\" cy=\"{r}\" r=\"{r}\" fill=\"{colour}\" mask=\"url(#m)\"/></svg>",
        fs = dpx(env, 9.0)
    );
    (ImageId::of(svg.as_bytes(), env.epoch), svg)
}

/// The detail tile's title row: the panel icon and TEXT in the heading face (the tile's own; the dock draws none).
fn tile_title(env: &ViewEnv, text: &str) -> (Row, Vec<(ImageId, String)>) {
    let mut pics = Pics::new(env);
    let mut b = RowBuilder::new("d:title");
    pics.put(&mut b, "panel-right", " ");
    b.push(" ", None).push(text, Some(HEAD));
    (b.finish(), pics.out)
}

/// The detail tile of task TASK of FLOW for ENV, one line per row, and its images: its title ("Detail · T5"), its head
/// (the agent's avatar and name, the held chip; the task's id and its card's on it), the task under it, for a held
/// task why it is held, what clears it, then the evidence so far and the actions with their keys (the waiver the user's
/// alone).  A task FLOW does not have: the title and one row saying to select one.
pub(crate) fn detail_tile(
    flow: &Flow,
    task: &str,
    env: &ViewEnv,
    fonts: &dyn Measure,
) -> (Vec<Row>, Vec<(ImageId, String)>) {
    let Some((facts, t)) = flow
        .tasks
        .iter()
        .zip(tasks(flow))
        .find(|(f, _)| f.id == task)
    else {
        let (title, images) = tile_title(env, "Detail");
        let mut b = RowBuilder::new("d:none");
        b.push("Select a task in the Flow.", Some(LABEL));
        return (vec![title, b.finish()], images);
    };
    let mut rows = Vec::new();
    let mut line = |key: String, text: &str, face: Option<&str>| {
        for (i, l) in wrap(fonts, face, text, env.width_px).iter().enumerate() {
            let mut b = RowBuilder::new(if i == 0 {
                key.clone()
            } else {
                format!("{key}+{i}")
            });
            b.push(l, face);
            rows.push(b.finish());
        }
    };
    // the title, then the head: who works on it (avatar, name) and the held chip at the right; the task and where it
    // stands under it
    let (title, mut images) = tile_title(env, &format!("Detail · {}", t.label));
    let mut head = RowBuilder::new("d:head");
    let start = head.pos();
    let agent = t.agent.as_deref().unwrap_or("no agent");
    if let Some(name) = &t.agent {
        // the agent's colour: its place among the run's agents, as the map's
        let mut seen: Vec<&str> = Vec::new();
        for a in flow.tasks.iter().filter_map(|f| f.agent.as_deref()) {
            if !seen.contains(&a) {
                seen.push(a);
            }
        }
        let n = seen.iter().position(|a| a == name).unwrap_or(0) % 6 + 1;
        let role = format!("agent-{n}");
        let colour = env
            .palette
            .iter()
            .find(|(r, _)| *r == role)
            .map_or("currentColor", |(_, c)| c.as_str());
        let initial = name.chars().next().unwrap_or('?').to_ascii_uppercase();
        let (id, svg) = avatar(env, initial, colour);
        head.image(id, &initial.to_string());
        images.push((id, svg));
        head.push(" ", None);
    }
    let who = match &facts.session {
        Some(session) if t.agent.is_some() => format!("{agent} · {session}"),
        _ => agent.to_owned(),
    };
    head.push(
        &fit_px(
            fonts,
            AGENT,
            &who,
            env.width_px.saturating_sub(env.cell.0 * 10),
        ),
        Some(AGENT),
    );
    if t.held.is_some() {
        head.stop(env.width_px.saturating_sub(env.cell.0 * 7));
        head.push(" held ", Some(Chip::Held.face()));
    }
    let end = head.pos();
    head.prop(start, end, "drgnx-work-id", json!(t.id));
    if let Some(card) = t.card {
        head.prop(start, end, FaceId::WorkCard.name(), json!(card));
    }
    let mut out = vec![title, head.finish()];
    // under it the task and the agent's time, spend and context (the map's), else where the task stands
    let mut said: Vec<String> = Vec::new();
    if let Some(m) = facts.minutes {
        said.push(format!("{m} min"));
    }
    if let Some(s) = &facts.spend {
        said.push(format!("≈{s}"));
    }
    if let Some(c) = facts.context {
        said.push(format!("ctx {c}%"));
    }
    if said.is_empty() {
        said.push(facts.status.clone());
    }
    let mut sub = RowBuilder::new("d:sub");
    // the task's words give way first: the time, spend and context stay whole
    let said = format!(" · {}", said.join(" · "));
    let task = fit_px(
        fonts,
        LABEL,
        &format!("{} {}", t.label, t.title),
        env.width_px.saturating_sub(text_px(fonts, LABEL, &said)),
    );
    sub.push(
        &fit_px(fonts, LABEL, &format!("{task}{said}"), env.width_px),
        Some(LABEL),
    );
    out.push(sub.finish());
    let held_gates: Vec<(&str, &Cell)> = GATES
        .iter()
        .zip(&t.cells)
        .filter(|(_, c)| c.chip == Chip::Held)
        .map(|(g, c)| (*g, c))
        .collect();
    let commits = commits_lines(facts, env.width_px, fonts);
    if let Some(why) = &t.held {
        line("d:gap1".into(), " ", None);
        line("d:why-h".into(), "Why it is held", Some(SECTION));
        line("d:why".into(), why, Some(DTEXT));
        for (g, c) in &held_gates {
            line(
                format!("d:why:{g}"),
                &format!("{g}: {}", c.text),
                Some(DTEXT),
            );
        }
        // the commits the merge checks, under why (the mockup)
        for (i, l) in commits.iter().enumerate() {
            line(format!("d:commits:{i}"), l, Some(LABEL));
        }
        line("d:gap2".into(), " ", None);
        line("d:clear-h".into(), "What clears it", Some(SECTION));
        let gates: Vec<&str> = match held_gates
            .iter()
            .map(|(g, _)| *g)
            .find(|g| *g != "Merge batch")
        {
            Some(g) => vec![g],
            None => vec!["Merge batch"],
        };
        for g in gates {
            line(format!("d:clear:{g}"), clears(g), Some(DTEXT));
        }
    }
    if t.held.is_none() && !commits.is_empty() {
        line("d:gap-c".into(), " ", None);
        for (i, l) in commits.iter().enumerate() {
            line(format!("d:commits:{i}"), l, Some(LABEL));
        }
    }
    out.append(&mut rows);
    // the evidence table: a label column, then the newest of each (brief, tests, green, red); waivers after
    out.push(RowBuilder::new("d:gap3").finish());
    let mut h = RowBuilder::new("d:ev-h");
    h.push("Evidence so far", Some(SECTION));
    out.push(h.finish());
    let newest = |kind: &str| facts.evidence.iter().rev().find(|e| e.kind == kind);
    let runs = facts.evidence.iter().rev().find(|e| e.kind != "waiver");
    let pack = flow.pack.as_ref().map_or_else(
        || "none".to_owned(),
        |p| format!("{} v{}", p.name, p.version),
    );
    let none = || ("none recorded".to_owned(), Chip::Held.face());
    let table = [
        (
            "brief",
            (
                format!("{} · plan §{} · rules {pack}", t.label, t.label),
                DTEXT,
            ),
        ),
        (
            "tests",
            runs.map_or_else(none, |e| {
                let sel = e.facts.selector.lines().last().unwrap_or_default();
                (format!("{sel} · {} rows", e.rows.len()), DTEXT)
            }),
        ),
        (
            "green",
            newest("green").map_or_else(none, |e| {
                let face = if failing(&e.rows).next().is_some() {
                    Chip::Err.face()
                } else {
                    DTEXT
                };
                (run_cell(e), face)
            }),
        ),
        (
            "red",
            newest("red").map_or_else(none, |e| (run_cell(e), DTEXT)),
        ),
    ];
    let col = env.cell.0 * 7;
    for (label, (value, face)) in table {
        let mut b = RowBuilder::new(format!("d:ev:{label}"));
        b.push(label, Some(LABEL)).stop(col);
        b.push(
            &fit_px(fonts, face, &value, env.width_px.saturating_sub(col)),
            Some(face),
        );
        out.push(b.finish());
    }
    for (i, e) in facts
        .evidence
        .iter()
        .filter(|e| e.kind == "waiver")
        .enumerate()
    {
        let mut b = RowBuilder::new(format!("d:ev:waiver:{i}"));
        b.push("waiver", Some(LABEL)).stop(col);
        b.push(
            &fit_px(
                fonts,
                DTEXT,
                e.note.as_deref().unwrap_or(""),
                env.width_px.saturating_sub(col),
            ),
            Some(DTEXT),
        );
        out.push(b.finish());
    }
    // the actions, with their keys (the Flow's own map)
    out.push(RowBuilder::new("d:gap4").finish());
    if t.card.is_some() {
        let first = if held_gates.iter().any(|(g, _)| *g == "Red first") {
            "Run the red"
        } else {
            "Check again"
        };
        out.extend(buttons(
            "d:act",
            &[(first, "r", true), ("Tell the agent", "s", false)],
            env,
            fonts,
        ));
    }
    let waive: &[(&str, &str, bool)] = if t.card.is_some() {
        &[("Waive once", "w", false), ("Evidence", "e", false)]
    } else {
        &[("Evidence", "e", false)]
    };
    if t.card.is_some() {
        out.push(act_gap("d:act", env));
    }
    out.extend(buttons("d:act2", waive, env, fonts));
    if t.card.is_some() {
        out.push(act_gap("d:note", env));
        for (i, l) in wrap(
            fonts,
            Some(LABEL),
            "Waiving is yours only (a user-only rule); it is recorded on the task.",
            env.width_px,
        )
        .iter()
        .enumerate()
        {
            let mut b = RowBuilder::new(format!("d:waive:{i}"));
            b.push(l, Some(LABEL));
            out.push(b.finish());
        }
    }
    (out, images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vordr::facts::Facts;
    use vordr::pack::{Check, Rule};
    use vordr::rows::{Row as VRow, parse};

    fn ev(kind: &str, sel: &str, rows: Vec<VRow>) -> Evidence {
        Evidence {
            kind: kind.into(),
            task: "task:J#1".into(),
            job: "x".into(),
            facts: Facts {
                tree_key: "T".into(),
                env_stamp: "e".into(),
                platform: "linux-x86_64/local".into(),
                selector: sel.into(),
            },
            rows,
            truncated: false,
            at: 1.0,
            note: None,
        }
    }

    fn pack() -> Pack {
        let rule = |id: &str| Rule {
            id: id.into(),
            kind: "enforced".into(),
            doc: format!("{id} doc"),
        };
        Pack {
            name: "drgnx-org".into(),
            version: 4,
            rules: vec![rule("red-first"), rule("author-check"), rule("review")],
            author_check: vec![Check {
                name: "build".into(),
                dir: String::new(),
                run: vec!["bin/drgnx".into(), "build".into()],
            }],
            ..Pack::default()
        }
    }

    fn task(n: i64, status: &str) -> TaskFacts {
        TaskFacts {
            id: format!("task:J#{n}"),
            n,
            title: format!("Task {n}"),
            status: status.into(),
            agent: Some("Sonnet".into()),
            ..TaskFacts::default()
        }
    }

    fn chips(c: &[Cell; 6]) -> Vec<(Chip, &str)> {
        c.iter().map(|c| (c.chip, c.text.as_str())).collect()
    }

    /// C11: the merge chip reads the merge's own state, never the task's status: a done task with no landed merge is
    /// not "merged", a landed merge is, and a refused one says why it is held.
    #[test]
    fn the_merge_chip_reads_the_merge_state() {
        use norn::lifecycle::merge::{RefuseWhy, State};
        let merge_cell = |t: &TaskFacts| cells(t, Some(&pack()))[4].clone();
        let done = task(1, "done");
        assert_ne!(merge_cell(&done).text, "merged", "done without a merge");
        let landed = TaskFacts {
            merge: Some(State::Landed {
                sha: "s".into(),
                at: 1.0,
            }),
            ..task(2, "in-review")
        };
        assert_eq!(
            (merge_cell(&landed).chip, merge_cell(&landed).text.as_str()),
            (Chip::Ok, "merged")
        );
        let gating = TaskFacts {
            merge: Some(State::Gating {
                head: "h".into(),
                run: "r".into(),
                since: 1.0,
            }),
            ..task(3, "in-review")
        };
        assert_eq!(merge_cell(&gating).text, "checking");
        let queued = TaskFacts {
            merge: Some(State::Queued { head: "h".into() }),
            ..task(4, "in-review")
        };
        assert_eq!(merge_cell(&queued).text, "queued");
        let refused = TaskFacts {
            merge: Some(State::Refused {
                why: RefuseWhy::Timeout,
            }),
            ..task(5, "in-review")
        };
        assert_eq!(merge_cell(&refused).chip, Chip::Held);
    }

    /// [D] A task's cells: queued waits; a red run is red first's evidence; the build is the newest run; the author
    /// check counts its checks green at their newest runs; a held task says why; a pack without a gate shows `—`.
    #[test]
    fn a_tasks_cells_read_its_evidence_under_the_pack() {
        let p = pack();
        let q = task(0, "open");
        assert_eq!(
            chips(&cells(&q, Some(&p))),
            [
                (Chip::Wait, "queued"),
                (Chip::Wait, "—"),
                (Chip::Wait, "—"),
                (Chip::Wait, "—"),
                (Chip::Wait, "—"),
                (Chip::Wait, "at plan end")
            ]
        );
        // a review the pack routes (not gating) still happens at the plan's end; advice shows none
        for (kind, want) in [("routing", "at plan end"), ("advice", "—")] {
            let mut r = pack();
            r.rules
                .iter_mut()
                .filter(|x| x.id == "review")
                .for_each(|x| x.kind = kind.into());
            assert_eq!(cells(&q, Some(&r))[5].text, want, "{kind}");
        }
        let build = selector_of(&p.author_check[0]);
        let mut t = task(1, "in-review");
        t.evidence = vec![
            ev(
                "red",
                "s",
                parse("test a::x ... FAILED\ntest a::y ... FAILED\n"),
            ),
            ev("green", &build, parse("test b::build ... ok\n")),
            ev(
                "green",
                "s",
                parse("test a::x ... ok\ntest a::y ... ok\ntest a::z ... ok\n"),
            ),
        ];
        t.queue = Queue::Batch;
        assert_eq!(
            chips(&cells(&t, Some(&p))),
            [
                (Chip::Ok, "sent"),
                (Chip::Ok, "2 failed · base"),
                (Chip::Ok, "3 pass"),
                (Chip::Ok, "1/1"),
                (Chip::Run, "checking"),
                (Chip::Wait, "at plan end")
            ]
        );
        // no red at review: red first holds; a gate card's words go in the merge column
        let mut h = task(5, "in-review");
        h.held = Some("no red for its test commit".into());
        let c = cells(&h, Some(&p));
        assert_eq!(
            (c[1].chip, c[1].text.as_str()),
            (Chip::Held, "no red · held")
        );
        // the author check waits for the red; the merge column says held (why is the needs-you chip's and the tile's)
        assert_eq!((c[3].chip, c[3].text.as_str()), (Chip::Na, "waits red"));
        assert_eq!((c[4].chip, c[4].text.as_str()), (Chip::Held, "held"));
        // no pack: no gates
        let none = cells(&t, None);
        assert_eq!(
            (none[1].chip, none[3].chip, none[5].chip),
            (Chip::Na, Chip::Na, Chip::Na)
        );
        assert_eq!(
            cells(&task(2, "done"), Some(&p))[4],
            cell(Chip::Ok, "merged")
        );
    }

    fn flow() -> Flow {
        let mut held = task(5, "in-review");
        held.held = Some("no red".into());
        held.card = Some(42);
        Flow {
            job: "J".into(),
            title: "Search view".into(),
            pack: Some(pack()),
            tasks: vec![task(1, "running"), held, task(8, "open")],
            batch: vec![Member {
                label: "T2".into(),
                title: "Open buffers".into(),
                tip: "7d21c0e".into(),
                said: Some("trial merge clean".into()),
            }],
            groups: None,
            push: None,
            machines: vec![],
            cost: None,
            agents: None,
            ordered: false,
            base: None,
        }
    }

    /// [D] The run's line carries its meta chips: how many agents it runs at once, "in order" when the user set one,
    /// then the tasks done and its base (short); before any task started, neither agents nor base.
    #[test]
    fn the_runs_line_says_its_agents_order_and_base() {
        let head = |f: &Flow| {
            let (rows, _) = flow_rows(f, &env(1.0), &fonts());
            rows.into_iter()
                .find(|r| r.key == "head")
                .expect("head")
                .text
        };
        let t = head(&Flow {
            agents: Some(1),
            ordered: true,
            base: Some("4fe72a5aa1".into()),
            ..flow()
        });
        assert!(t.contains("one agent · in order"), "{t}");
        assert!(t.contains("base 4fe72a5") && !t.contains("4fe72a5a"), "{t}");
        assert!(
            t.find("in order") < t.find("done") && t.find("done") < t.find("base"),
            "{t}"
        );
        let t = head(&Flow {
            agents: Some(3),
            ..flow()
        });
        assert!(
            t.contains("3 agents") && !t.contains("in order") && !t.contains("base"),
            "{t}"
        );
        let t = head(&flow());
        assert!(!t.contains("agent"), "{t}");
    }

    fn fonts() -> rodd::fit::FontSet {
        let mut f = rodd::fit::FontSet::new();
        f.set_role(rodd::fit::UI, None, 7.0);
        f
    }

    fn check(name: &str) -> Check {
        Check {
            name: name.into(),
            dir: String::new(),
            run: vec!["bin/drgnx".into(), "test".into(), name.into()],
        }
    }

    /// A run of CHECK at TREE on MACHINE, its rows passing or not.
    fn run_of(c: &Check, tree: &str, machine: &str, ok: bool) -> Evidence {
        let mut e = ev(
            if ok { "green" } else { "red" },
            &selector_of(c),
            parse(if ok {
                "test g::a ... ok\n"
            } else {
                "test g::a ... FAILED\n"
            }),
        );
        e.facts.tree_key = tree.into();
        e.facts.platform = format!("linux-x86_64/{machine}");
        e
    }

    /// [D] The table's rows have the mockup's padding: a task row is 30 logical px high, the column heads 24, by a
    /// strut (a 1 px space that high) first on the row, at the window's scale; a terminal has none.
    #[test]
    fn the_tables_rows_are_padded_to_the_mockups_heights() {
        for scale in [1.0, 2.0] {
            let (rows, _) = flow_rows(&flow(), &env(scale), &fonts());
            let strut = |key: &str| {
                let r = rows.iter().find(|r| r.key == key).expect(key);
                r.spaces.first().copied()
            };
            let px = |v: f32| (v * scale).round() as u32;
            assert_eq!(
                strut("task:task:J#1"),
                Some((0, 1, px(30.0))),
                "scale {scale}"
            );
            assert_eq!(strut("cols"), Some((0, 1, px(24.0))), "scale {scale}");
        }
        let mut tty = env(1.0);
        tty.display = Display::Tty;
        let (rows, _) = flow_rows(&flow(), &tty, &fonts());
        assert!(rows.iter().all(|r| r.spaces.is_empty()));
    }

    /// [D] The columns fit the window: in a window that holds the cells and a third for the titles, each gate column is
    /// as wide as its widest cell (whole), the agent's as its widest agent, and the task column takes the rest, a title
    /// longer than that cut to it.
    #[test]
    fn the_columns_fit_the_window_and_the_task_column_gives_way() {
        let mut f = flow();
        f.tasks[0].title =
            "A task with a title far too long for a narrow window's task column".into();
        f.tasks[0].evidence = vec![ev("red", "s", parse("test a::x ... FAILED\n"))];
        for scale in [1.0, 2.0] {
            let mut e = env(scale);
            // the env's fonts are its scale's (device px)
            let mut m = rodd::fit::FontSet::new();
            m.set_role(rodd::fit::UI, None, 7.0 * scale);
            let mut wide = e.clone();
            wide.width_px = 100_000;
            let natural = 100_000 - columns(&tasks(&f), &wide, &m).0[1];
            e.width_px = natural * 3 / 2 + 3;
            let (rows, _) = flow_rows(&f, &e, &m);
            let t1 = &rows[3];
            let stops: Vec<u32> = t1.stops.iter().map(|s| s.1).collect();
            assert!(stops.windows(2).all(|w| w[0] < w[1]), "{stops:?}");
            // the last column's widest cell ends inside the window
            let review = rodd::fit::width(&m, rodd::fit::UI, " at plan end ") as u32;
            assert!(
                stops[6] + review <= e.width_px,
                "scale {scale}: {stops:?} + {review} > {}",
                e.width_px
            );
            // the cells are whole; the title gave way
            assert!(t1.text.contains("1 failed · base"), "{}", t1.text);
            assert!(
                t1.text.contains("A task") && t1.text.contains('…'),
                "scale {scale}: {}",
                t1.text
            );
            assert!(!rows[4].text.contains("no red · h…"), "{}", rows[4].text);
        }
    }

    /// [D] The gate columns give way to the titles before the titles give way (as in the mockup): in a window too
    /// narrow for both, a title of a usual length stays whole and the widest cells are cut instead, each within its
    /// column; a title longer than its column's share is still cut, and in a very narrow window the title gives way
    /// too, down to the least the task column keeps.
    #[test]
    fn the_columns_give_way_to_the_titles_before_the_titles_do() {
        let mut f = flow();
        f.tasks[0].title = "Open buffers in the model".into();
        f.tasks[0].evidence = vec![ev("red", "s", parse("test a::x ... FAILED\n"))];
        f.tasks[1].title =
            "A task with a title far too long for any task column's share of a window".into();
        for scale in [1.0, 2.0] {
            let mut e = env(scale);
            let mut m = rodd::fit::FontSet::new();
            m.set_role(rodd::fit::UI, None, 7.0 * scale);
            // the natural cells and the whole title don't both fit here
            let title = rodd::fit::width(&m, rodd::fit::UI, "T1  Open buffers in the model") as u32;
            let natural = {
                let mut wide = e.clone();
                wide.width_px = 100_000;
                let (at, _) = columns(&tasks(&f), &wide, &m);
                100_000 - at[1]
            };
            e.width_px = natural + title / 2;
            let (rows, _) = flow_rows(&f, &e, &m);
            let (t1, t5) = (&rows[3], &rows[4]);
            assert!(
                t1.text.contains("Open buffers in the model"),
                "scale {scale}: {}",
                t1.text
            );
            assert!(
                t5.text.contains("A task") && t5.text.contains('…'),
                "scale {scale}: {}",
                t5.text
            );
            let stops: Vec<u32> = t1.stops.iter().map(|s| s.1).collect();
            assert!(stops.windows(2).all(|w| w[0] < w[1]), "{stops:?}");
            // each cell ends before the next column starts, the last inside the window
            for row in [t1, t5] {
                let mut ends = row.stops.iter().map(|s| s.1).skip(1).chain([e.width_px]);
                for (i, s) in row.stops.iter().enumerate() {
                    let next = ends.next().unwrap();
                    let from = s.0 as usize + 1;
                    let upto = row
                        .stops
                        .get(i + 1)
                        .map_or(row.text.chars().count(), |n| n.0 as usize);
                    let cell: String = row
                        .text
                        .chars()
                        .skip(from)
                        .take(upto.saturating_sub(from))
                        .collect();
                    let w = rodd::fit::width(&m, rodd::fit::UI, cell.trim_end()) as u32;
                    assert!(
                        s.1 + w <= next,
                        "scale {scale}: {cell:?} at {} + {w} > {next}",
                        s.1
                    );
                }
            }
            // very narrow: the title gives way too, the task column keeps its least
            e.width_px = natural / 2;
            let (rows, _) = flow_rows(&f, &e, &m);
            assert!(
                rows[3].stops[0].1 >= dpx(&e, TASK_MIN),
                "{:?}",
                rows[3].stops
            );
        }
    }

    /// [D] A member's note names the job's tasks by their labels, and adds what the merge-notes check found.
    #[test]
    fn a_members_note_names_tasks_by_label_and_adds_the_audit() {
        let names = [("j#1", "T1"), ("j#10", "T10")].map(|(a, b)| (a.to_string(), b.to_string()));
        assert_eq!(
            note(Some("j#10 merges first"), None, &names).as_deref(),
            Some("T10 merges first")
        );
        assert_eq!(
            note(Some("waits for the batch ahead (j#1, j#10)"), None, &names).as_deref(),
            Some("waits for the batch ahead (T1, T10)")
        );
        assert_eq!(
            note(
                Some("trial merge clean"),
                Some("1 hunk by intent · notes"),
                &names
            )
            .as_deref(),
            Some("trial merge clean · 1 hunk by intent · notes")
        );
        assert_eq!(note(None, None, &names), None);
    }

    /// [D] The batch and the line gate: the batch's heading with its affected groups' chip (green of listed at the
    /// combined tree), a row per member (its tip, title and what the queue said to it), a row per machine with each
    /// group's tick; the line gate's heading with its tiers' chip at the line's head, a row per machine, and a note
    /// that the push stays the user's.  A pack without a push gate has no line gate.
    #[test]
    fn the_batch_and_the_line_gate_show_their_runs_per_machine() {
        let mut f = flow();
        let (unit, gui) = (check("unit"), check("gui"));
        f.pack.as_mut().unwrap().rules.push(Rule {
            id: "push-gate".into(),
            kind: "enforced".into(),
            doc: "One full run before a push".into(),
        });
        f.pack.as_mut().unwrap().push_tiers = vec![unit.clone(), gui.clone()];
        f.groups = Some(Runs {
            at: "B".into(),
            checks: vec![unit.clone(), gui.clone()],
            evidence: vec![
                run_of(&unit, "B", "desktop", true),
                run_of(&gui, "B", "mac-mini", false),
            ],
        });
        f.push = Some(Runs {
            at: "L".into(),
            checks: vec![unit.clone(), gui.clone()],
            evidence: vec![
                run_of(&unit, "L", "desktop", true),
                run_of(&gui, "L", "desktop", true),
            ],
        });
        let e = env(1.0);
        let (rows, _) = flow_rows(&f, &e, &fonts());
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        let tail: Vec<&str> = keys[keys.iter().position(|k| *k == "gap").unwrap() + 1..].to_vec();
        // the two cards side by side: the batch's 5 lines (heading, a member, 2 machines, what a red does), the line
        // gate's 3
        assert_eq!(
            tail,
            ["cards:0", "cards:1", "cards:2", "cards:3", "cards:4"]
        );
        let row = |k: &str| rows.iter().find(|r| r.key == k).unwrap();
        let text: Vec<&str> = tail.iter().map(|k| row(k).text.as_str()).collect();
        assert!(text[0].contains("Merge batch") && text[0].contains("affected groups 1/2"));
        assert!(
            text[0].contains("Line gate") && text[0].contains("green on L"),
            "{}",
            text[0]
        );
        assert!(row("cards:0").runs.iter().any(|r| r.2 == Chip::Err.face()));
        assert!(row("cards:0").runs.iter().any(|r| r.2 == Chip::Ok.face()));
        assert!(
            text[1].contains("T2")
                && text[1].contains("7d21c0e")
                && text[1].contains("trial merge clean")
        );
        assert!(
            text[1].contains("desktop") && text[1].contains("unit"),
            "{}",
            text[1]
        );
        // the batch's machines on its lines 3 and 4 (the line gate's note beside the first)
        assert!(
            text[2].contains("desktop:") && text[2].contains("Pushing needs you"),
            "{}",
            text[2]
        );
        assert!(
            text[3].contains("mac-mini") && text[3].contains("gui"),
            "{}",
            text[3]
        );
        assert!(text.iter().any(|t| t.contains("Pushing needs you")));
        // each card is a ring block on every one of its rows (Glitnir's `glitnir-blocks`), the batch on the left
        // half and the line gate on the right, its rows filled to its edge in the card's face
        let blocks = |r: &Row| -> Vec<Value> {
            r.props
                .iter()
                .filter(|p| p.2 == BLOCK)
                .map(|p| p.3.clone())
                .collect()
        };
        let half = e.width_px / 2;
        for k in &tail[..3] {
            let b = blocks(row(k));
            assert!(
                b.iter().any(|v| v[0] == "ring"
                    && v[1] == "batch"
                    && v[2] == 0
                    && v[3].as_u64().unwrap() < u64::from(half)),
                "{k}: {b:?}"
            );
            assert!(
                b.iter().any(|v| v[0] == "ring"
                    && v[1] == "line"
                    && v[2].as_u64().unwrap() > u64::from(half)),
                "{k}: {b:?}"
            );
            assert!(row(k).runs.iter().any(|r| r.2 == CARD), "{k}");
            // one face per span: a fill under text would replace its face where the rows are inserted
            let mut runs = row(k).runs.clone();
            runs.sort();
            assert!(runs.windows(2).all(|w| w[0].1 <= w[1].0), "{k}: {runs:?}");
            assert!(
                row(k)
                    .runs
                    .iter()
                    .any(|r| r.2 == CARD_TEXT || r.2 == CARD_HEAD || r.2 == CARD_CODE)
            );
        }
        // the batch's 4th and 5th lines: the line gate has none there, so only the batch's ring
        assert_eq!(blocks(row("cards:3")).len(), 1);
        assert!(row("cards:4").text.contains("On a red"));
        // the headings and every task row carry a rule (a hairline under the row, across the table)
        for k in ["cols", "task:task:J#1", "task:task:J#5", "task:task:J#8"] {
            let b = blocks(row(k));
            assert!(
                b.iter().any(|v| v[0] == "rule" && v[1] == k && v[2] == 0),
                "{k}: {b:?}"
            );
        }
        // no push gate in the pack: no line gate, the batch's card across the table
        let mut g = f.clone();
        g.pack
            .as_mut()
            .unwrap()
            .rules
            .retain(|r| r.id != "push-gate");
        let (rows, _) = flow_rows(&g, &e, &fonts());
        assert!(!rows.iter().any(|r| r.text.contains("Line gate")));
        let c0 = rows.iter().find(|r| r.key == "cards:0").unwrap();
        assert!(
            blocks(c0)
                .iter()
                .any(|v| v[1] == "batch" && v[3].as_u64().unwrap() > u64::from(half))
        );
        // a push gate with no push asked yet says so
        let mut h = f.clone();
        h.push = None;
        let (rows, _) = flow_rows(&h, &e, &fonts());
        assert!(
            rows.iter()
                .any(|r| r.key == "cards:0" && r.text.contains("no push asked"))
        );
    }

    /// [D] The model: a task node per task, the `flow` form's links up and down, its gates' chips as fields; the held
    /// tasks are the list `held` (the needs-you chips).
    #[test]
    fn the_flow_model_links_tasks_and_lists_the_held() {
        let d = flow_doc(&flow());
        assert_eq!(d.lists["tasks"], ["task:J#1", "task:J#5", "task:J#8"]);
        assert_eq!(d.lists["held"], ["task:J#5"]);
        let nav = |id: &str, n: &str| d.nodes[id]["navs"]["flow"][n].as_str().map(str::to_owned);
        assert_eq!(nav("task:J#1", "down").as_deref(), Some("task:J#5"));
        assert_eq!(nav("task:J#5", "up").as_deref(), Some("task:J#1"));
        assert_eq!(nav("task:J#1", "up"), None);
        let fields = &d.nodes["task:J#5"]["fields"];
        assert!(
            fields
                .as_array()
                .unwrap()
                .contains(&json!(["Red first", "held"])),
            "{fields}"
        );
        assert!(
            fields
                .as_array()
                .unwrap()
                .contains(&json!(["held", "no red"])),
            "{fields}"
        );
    }

    fn env(scale: f32) -> ViewEnv {
        ViewEnv {
            view: "f".into(),
            class: "c".into(),
            epoch: 1,
            display: Display::Gui,
            scale,
            fonts: vec![],
            cell: (8, 16),
            width_px: (1280.0 * scale) as u32,
            tail: None,
            badge: None,
            palette: vec![],
            tty_widths: vec![],
            tz: String::new(),
            reduced_motion: false,
            hc: false,
            glyphs: Vec::new(),
            ascii: false,
            density: Default::default(),
            attach: false,
            rows_in_sja: false,
            headless: false,
        }
    }

    /// [D] A heading that does not fit its column is never cut to a stub ("B…", "R…"): the column shows its icon alone (its
    /// name in the icon's `help-echo`); one that fits is written whole.  The work-flow scene's widths lint found the stubs.
    #[test]
    fn a_heading_that_does_not_fit_its_column_shows_its_icon_alone() {
        for scale in [1.0, 2.0] {
            let mut tile = env(scale);
            tile.width_px = (420.0 * scale) as u32;
            let (rows, _) = flow_rows(&flow(), &tile, &fonts());
            let cols = rows.iter().find(|r| r.key == "cols").expect("cols");
            assert!(!cols.text.contains('…'), "scale {scale}: {}", cols.text);
            assert_eq!(cols.images.len(), 6, "scale {scale}");
            let named: Vec<&str> = GATES
                .iter()
                .copied()
                .filter(|g| cols.text.contains(g))
                .collect();
            let echoed = cols.props.iter().filter(|p| p.2 == "help-echo").count();
            assert_eq!(named.len() + echoed, 6, "{named:?} {echoed}: {}", cols.text);
            assert!(
                echoed > 0,
                "a 420 px tile fits no six headings: {}",
                cols.text
            );
            let wide = flow_rows(&flow(), &env(scale), &fonts()).0;
            let wide = wide.iter().find(|r| r.key == "cols").expect("cols");
            assert!(GATES.iter().all(|g| wide.text.contains(g)), "{}", wide.text);
            assert!(wide.props.iter().all(|p| p.2 != "help-echo"));
        }
    }

    /// [D] The rows: the run's line, the headings (an icon each), a row per task with a chip per gate in its state's
    /// face at the column's stop (device px: the scale's), the task's id on the row; then the batch.  Icons are drawn
    /// at 14 logical px, each image once; an empty cell is a ring, a held one carries a lock.
    #[test]
    fn the_flow_rows_put_a_chip_per_gate_at_its_column() {
        for scale in [1.0, 2.0] {
            let (rows, images) = flow_rows(&flow(), &env(scale), &fonts());
            let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
            assert_eq!(
                keys,
                [
                    "needs",
                    "head",
                    "cols",
                    "task:task:J#1",
                    "task:task:J#5",
                    "task:task:J#8",
                    "gap",
                    "cards:0",
                    "cards:1",
                    "cards:2",
                ]
            );
            assert!(
                rows[1].text.contains("Search view") && rows[1].text.contains("rules drgnx-org v4")
            );
            let px = |v: f32| (v * scale).round() as u32;
            // every image a row names is in the build's images, once, at 14 logical px
            let named: Vec<ImageId> = rows
                .iter()
                .flat_map(|r| r.images.iter().map(|i| i.1))
                .collect();
            assert!(named.iter().all(|id| images.iter().any(|(i, _)| i == id)));
            let mut ids: Vec<ImageId> = images.iter().map(|(i, _)| *i).collect();
            ids.dedup();
            assert_eq!(ids.len(), images.len());
            assert!(
                images[0].1.contains(&format!("width=\"{}\"", px(14.0))),
                "{}",
                images[0].1
            );
            // six column icons on the headings
            assert_eq!(rows[2].images.len(), 6);
            // the needs-you chips: one per held task, in the held face, carrying the task's id
            let needs = &rows[0];
            assert!(needs.text.contains("T5 held: no red"), "{}", needs.text);
            assert!(needs.runs.iter().any(|r| r.2 == Chip::Held.face()));
            assert!(
                needs
                    .props
                    .iter()
                    .any(|p| p.2 == "drgnx-work-id" && p.3 == json!("task:J#5"))
            );
            let held = &rows[4];
            // the held task's row carries its card, for the actions
            assert!(
                held.props
                    .iter()
                    .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
            );
            let stops: Vec<u32> = held.stops.iter().map(|s| s.1).collect();
            assert_eq!(stops.len(), 7);
            // at 1280 logical px the task column keeps the mockup's 220 px at least
            assert!(stops[0] >= px(220.0), "scale {scale}: {stops:?}");
            let faces: Vec<&str> = held.runs.iter().map(|r| r.2.as_str()).collect();
            assert!(faces.contains(&Chip::Held.face()), "{faces:?}");
            assert!(faces.contains(&TEXT) && faces.contains(&LABEL), "{faces:?}");
            // the held red-first cell carries a lock; the queued task's empty cells are rings
            assert!(!held.images.is_empty());
            assert!(rows[5].images.len() >= 4, "{:?}", rows[5].images);
            assert!(
                held.props
                    .iter()
                    .any(|p| p.2 == "drgnx-work-id" && p.3 == json!("task:J#5"))
            );
            assert!(rows[2].text.contains("Red first") && rows[2].text.contains("Merge batch"));
        }
        let empty = Flow {
            tasks: vec![],
            ..flow()
        };
        // no held task: no needs-you row
        assert_eq!(flow_rows(&empty, &env(1.0), &fonts()).0[2].key, "none");
    }

    /// [D] The strip under the run's line: a chip per held task with its jump key's badge (`g 1` …), the push the line
    /// gate leaves to the user once it is green, and at the window's right edge the run's cost against its budget and
    /// each machine's load, with a server icon.
    #[test]
    fn the_strip_says_what_needs_you_and_the_machines_load() {
        let unit = check("unit");
        for scale in [1.0, 2.0] {
            let f = Flow {
                push: Some(Runs {
                    at: "9c41e07a".into(),
                    checks: vec![unit.clone()],
                    evidence: vec![run_of(&unit, "9c41e07a", "desktop", true)],
                }),
                machines: vec![("desk".into(), 4, 6), ("mac-mini".into(), 1, 2)],
                cost: Some((6.2, Some(18.0))),
                ..flow()
            };
            let e = env(scale);
            let (rows, _) = flow_rows(&f, &e, &fonts());
            let strip = &rows[0];
            assert_eq!(strip.key, "needs");
            assert!(strip.text.contains("T5 held: no red"), "{}", strip.text);
            assert!(
                strip.text.contains("push job/J? gate green"),
                "{}",
                strip.text
            );
            assert!(strip.text.contains("$6.20 / $18"), "{}", strip.text);
            assert!(strip.text.contains("desk 4/6") && strip.text.contains("mac-mini 1/2"));
            // the held chip's key badge in the key face
            let g1 = strip.text[..strip.text.find("g1").expect("g1")]
                .chars()
                .count() as u32;
            assert!(
                strip
                    .runs
                    .iter()
                    .any(|r| r.0 <= g1 && g1 < r.1 && r.2 == KEY),
                "{:?}",
                strip.runs
            );
            // a server icon per machine, and the right part starts past the window's middle, ending inside it
            // two flags (the held task, the push) and two servers
            assert!(strip.images.len() >= 4, "{:?}", strip.images);
            let stop = strip.stops.last().expect("a stop").1;
            assert!(stop > e.width_px / 2 && stop < e.width_px, "{stop}");
        }
        // a narrow window: the held reasons give way (ellipsis), the push's words stay whole, and the left part ends
        // before the right part's stop
        let mut f = Flow {
            push: Some(Runs {
                at: "9c41e07a".into(),
                checks: vec![unit.clone()],
                evidence: vec![run_of(&unit, "9c41e07a", "desktop", true)],
            }),
            machines: vec![("desk".into(), 4, 6), ("mac-mini".into(), 1, 2)],
            cost: Some((6.2, Some(18.0))),
            ..flow()
        };
        f.tasks[1].held =
            Some("the gates hold the merge: no red for its test commit, so it waits".into());
        let mut e = env(1.0);
        e.width_px = 900;
        let fs = fonts();
        let (rows, _) = flow_rows(&f, &e, &fs);
        let strip = &rows[0];
        assert!(
            strip.text.contains("push job/J? gate green"),
            "{}",
            strip.text
        );
        assert!(strip.text.contains('…'), "{}", strip.text);
        let (at, stop) = *strip.stops.last().expect("a stop");
        let left: String = strip.text.chars().take(at as usize).collect();
        let icons = strip.images.iter().filter(|i| i.0 < at).count() as u32;
        let px = text_px(&fs, LABEL, &left) + icons * dpx(&e, 14.0);
        assert!(px <= stop, "{px} > {stop}: {left}");
        // narrower still: the cost and the machines give way to what needs you
        e.width_px = 400;
        let (rows, _) = flow_rows(&f, &e, &fs);
        let strip = &rows[0];
        assert!(
            strip.stops.is_empty() && !strip.text.contains("desk 4/6"),
            "{}",
            strip.text
        );
        assert!(
            strip.text.contains("push job/J? gate green"),
            "{}",
            strip.text
        );
        // a push gate not green yet: no push chip; no budget: the cost alone
        let f = Flow {
            cost: Some((1.5, None)),
            ..flow()
        };
        let strip = &flow_rows(&f, &env(1.0), &fonts()).0[0];
        assert!(!strip.text.contains("push job/"));
        assert!(strip.text.contains("$1.50") && !strip.text.contains(" / $"));
    }

    /// [D] The Rules tile: its heading, the columns, a row per rule (its words, its kind as a chip, how the hub holds
    /// it); an enforced rule's chip carries a lock in the ok face, the others are in the accent; no pack says so.
    #[test]
    fn the_rules_tile_lists_the_pack() {
        let mut f = flow();
        f.pack.as_mut().unwrap().rules[2].kind = "routing".into();
        let (rows, images) = rules_rows(&f, None, &env(1.0), &fonts());
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "rules-head",
                "rules-cols",
                "rule:red-first",
                "rule:author-check",
                "rule:review"
            ]
        );
        assert!(rows[0].text.contains("Rules · drgnx-org v4"));
        assert!(!rows[0].text.contains("Evidence"));
        assert!(rows[1].text.contains("How the hub holds it"));
        // the tile's tabs as the mockup's: the Rules tab, then the selected task's Evidence, muted
        let (rows, _) = rules_rows(&f, Some("task:J#5"), &env(1.0), &fonts());
        assert!(rows[0].text.ends_with("Evidence · T5"), "{}", rows[0].text);
        assert!(
            rows[0].runs.iter().any(|r| r.2 == LABEL),
            "{:?}",
            rows[0].runs
        );
        let red = &rows[2];
        assert!(red.text.contains("red-first doc") && red.text.contains("enforced"));
        assert!(red.text.contains("checked at the merge"));
        assert!(red.runs.iter().any(|r| r.2 == Chip::Ok.face()));
        assert_eq!(red.images.len(), 1);
        assert!(rows[4].runs.iter().any(|r| r.2 == Chip::Run.face()));
        assert!(rows[4].images.is_empty());
        assert!(!images.is_empty());
        let none = Flow {
            pack: None,
            ..flow()
        };
        let (rows, _) = rules_rows(&none, None, &env(1.0), &fonts());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].text.contains("no rule pack"));
    }

    /// [D] The Rules and Detail tiles cut their words by what the fonts measure, not by the cell: in a font narrower
    /// than the cell (7 px for 8) a cut text fills its room, short of it by at most the fit's slack, a glyph and the
    /// ellipsis (a scene's check: "rows cut with … whose full text fits").
    #[test]
    fn the_rules_and_detail_rows_are_cut_by_measure() {
        let fs = fonts();
        let drawn = |text: &str| {
            let cut: String = text.chars().take_while(|c| *c != '…').collect();
            assert!(text.contains('…'), "not cut: {text}");
            text_px(&fs, LABEL, &cut) + 7
        };
        let mut f = flow();
        f.pack.as_mut().unwrap().rules[0].doc = "word ".repeat(80);
        let e = env(1.0);
        let (rows, _) = rules_rows(&f, None, &e, &fs);
        let room = e.width_px * 2 / 5 - 8;
        let px = drawn(&rows[2].text);
        assert!(px + 10 + 7 >= room && px <= room, "{px} of {room}");
        f.tasks[1].base = Some("4fe72a5aa1".into());
        f.tasks[1].commits = vec![CommitFact {
            sha: "a90e3f1aa".into(),
            subject: "search: scope tests ".repeat(10),
            tests: true,
        }];
        let mut tile = env(1.0);
        tile.width_px = 400;
        let rows = detail_tile(&f, "task:J#5", &tile, &fs).0;
        let line = rows
            .iter()
            .find(|r| r.key == "d:commits:1")
            .expect("the commit's row");
        let px = drawn(&line.text);
        assert!(
            px + 10 + 7 >= 400 && px <= 400,
            "{px} of 400: {}",
            line.text
        );
    }

    /// [D] The detail tile of a held task: its head (id and card on it), why it is held (the card's words and the
    /// held gates), what clears it, the evidence so far, and the actions with their keys, the waiver the user's
    /// alone; a task the gates don't hold has no hold sections and only the evidence action; an unknown task says so.
    /// [D] The detail tile's commits block (base .. tip, each commit with its sha, tests-only ones marked) and its
    /// evidence table: a label column (brief, tests, green, red) at a stop, the value after it; no red says "none
    /// recorded" in the attention (held) face.
    #[test]
    fn the_detail_tile_has_the_commits_and_an_evidence_table() {
        let mut f = flow();
        f.tasks[1].base = Some("4fe72a5aa1".into());
        f.tasks[1].commits = vec![
            CommitFact {
                sha: "a90e3f1aa".into(),
                subject: "search: scope tests".into(),
                tests: true,
            },
            CommitFact {
                sha: "7d21c0eaa".into(),
                subject: "search: git scopes".into(),
                tests: false,
            },
        ];
        let mut green = ev(
            "green",
            "cargo test -p s",
            parse("test a::x ... ok\ntest a::y ... ok\n"),
        );
        green.facts.platform = "linux-x86_64/desktop".into();
        f.tasks[1].evidence = vec![green];
        let mut tile = env(1.0);
        tile.width_px = 400;
        let rows = detail_tile(&f, "task:J#5", &tile, &fonts()).0;
        let all: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        let all = all.join("\n");
        assert!(
            all.contains("base 4fe72a5 .. tip 7d21c0e · 2 commits"),
            "{all}"
        );
        assert!(
            all.contains("1 a90e3f1 tests") && all.contains("2 7d21c0e code"),
            "{all}"
        );
        let row = |label: &str| {
            rows.iter()
                .find(|r| r.key == format!("d:ev:{label}"))
                .unwrap_or_else(|| panic!("no {label} row in\n{all}"))
        };
        for label in ["brief", "tests", "green", "red"] {
            let r = row(label);
            assert!(r.text.starts_with(label), "{}", r.text);
            assert_eq!(r.stops.len(), 1, "{label}: a stop before the value");
        }
        assert!(
            row("brief").text.contains("T5") && row("brief").text.contains("rules drgnx-org v4")
        );
        assert!(
            row("tests").text.contains("cargo test -p s") && row("tests").text.contains("2 rows")
        );
        assert!(row("green").text.contains("desktop") && row("green").text.contains("2 pass"));
        let red = row("red");
        assert!(red.text.contains("none recorded"), "{}", red.text);
        assert!(
            red.runs.iter().any(|r| r.2 == Chip::Held.face()),
            "{:?}",
            red.runs
        );
    }

    #[test]
    fn the_detail_tile_says_why_a_task_is_held_and_what_clears_it() {
        let mut f = flow();
        f.tasks[1].evidence = vec![ev("green", "s", parse("test a::x ... ok\n"))];
        // the tile's width: 50 cells
        let mut tile = env(1.0);
        tile.width_px = 400;
        let rows = detail_tile(&f, "task:J#5", &tile, &fonts()).0;
        let text: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        let all = text.join("\n");
        assert!(
            text[2].starts_with("T5") && text[2].contains("Task 5"),
            "{all}"
        );
        assert!(
            rows[1]
                .props
                .iter()
                .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
        );
        for want in [
            "Why it is held",
            "no red",
            "Red first: no red",
            "What clears it",
            "test commit",
            "Evidence so far",
            "green",
            "1 pass",
            "Run the red  r",
            "Tell the agent  s",
            "Waive once  w",
            "Evidence  e",
            "yours only",
        ] {
            assert!(all.contains(want), "no {want:?} in\n{all}");
        }
        // each button's key is the kit's key hint (its cap face) inside the button
        for button in [
            "Run the red  r",
            "Tell the agent  s",
            "Waive once  w",
            "Evidence  e",
        ] {
            let row = rows
                .iter()
                .find(|r| r.text.contains(button))
                .expect("a button row");
            let at = row.text[..row.text.find(button).expect("button")]
                .chars()
                .count()
                + button.chars().count()
                - 1;
            let at = at as u32;
            assert!(
                row.runs
                    .iter()
                    .any(|r| r.0 <= at && at < r.1 && r.2 == FaceId::KitKeyHintCap.name()),
                "{button}: {:?}",
                row.runs
            );
        }
        // the lines fit the tile: none wider than it, as the fonts measure them
        assert!(
            text.iter()
                .all(|t| text_px(&fonts(), LABEL, t) <= tile.width_px),
            "{all}"
        );
        let free = detail_tile(&f, "task:J#1", &tile, &fonts()).0;
        let free_all: Vec<&str> = free.iter().map(|r| r.text.as_str()).collect();
        let free_all = free_all.join("\n");
        assert!(
            !free_all.contains("Why it is held") && !free_all.contains("Waive"),
            "{free_all}"
        );
        assert!(free_all.contains("Evidence  e") && free_all.contains("none recorded"));
        let none = detail_tile(&f, "task:J#99", &tile, &fonts()).0;
        assert_eq!(none.len(), 2);
        assert!(none[1].text.contains("Select a task"));
    }

    /// [D] A tile too narrow for two buttons side by side puts the second on a row of its own (a 212 px tile drew
    /// "Run the red" and "Tell the agent" 3 px past its edge); wide enough, they share one.
    #[test]
    fn the_detail_tile_s_buttons_wrap_to_its_width() {
        let f = flow();
        let m = fonts();
        let one = button_px(&m, &env(1.0), "Run the red", "r", true);
        let two = button_px(&m, &env(1.0), "Tell the agent", "s", false);
        let gap = text_px(&m, LABEL, " ");
        let keys = |w: u32| {
            let mut tile = env(1.0);
            tile.width_px = w;
            detail_tile(&f, "task:J#5", &tile, &m)
                .0
                .into_iter()
                .filter(|r| r.key.starts_with("d:act"))
                .map(|r| r.key)
                .collect::<Vec<_>>()
        };
        let roomy = one + gap + two + rodd::fit::SLACK as u32;
        assert_eq!(keys(roomy).first().map(String::as_str), Some("d:act"));
        assert!(
            !keys(roomy).contains(&"d:act:2".to_owned()),
            "{:?}",
            keys(roomy)
        );
        let tight = keys(roomy - 3);
        assert!(
            tight.starts_with(&["d:act".to_owned(), "d:act:2".to_owned()]),
            "{tight:?}"
        );
    }

    /// [D] hub-orchestration.html's detail head: "Sonnet · search-quick" (the model, then the agent's session), and
    /// under it the task with the agent's time, spend and context; without them, the task's status.
    #[test]
    fn the_detail_head_names_the_session_and_the_sub_line_its_time_spend_and_context() {
        let mut f = flow();
        f.tasks[1].agent = Some("Sonnet".into());
        f.tasks[1].session = Some("search-quick".into());
        f.tasks[1].minutes = Some(41);
        f.tasks[1].spend = Some("$0.90".into());
        f.tasks[1].context = Some(88);
        let (rows, _) = detail_tile(&f, "task:J#5", &env(1.0), &fonts());
        assert!(
            rows[1].text.contains("Sonnet · search-quick"),
            "{}",
            rows[1].text
        );
        assert!(
            rows[2].text.ends_with("· 41 min · ≈$0.90 · ctx 88%"),
            "{}",
            rows[2].text
        );
        let (rows, _) = detail_tile(&flow(), "task:J#5", &env(1.0), &fonts());
        assert!(rows[2].text.ends_with("· in-review"), "{}", rows[2].text);
        // a title too long for the tile is cut, never the time, spend and context after it
        f.tasks[1].title = "Git scopes and changed lines ".repeat(8);
        let (rows, _) = detail_tile(&f, "task:J#5", &env(1.0), &fonts());
        assert!(
            rows[2].text.ends_with("· 41 min · ≈$0.90 · ctx 88%"),
            "{}",
            rows[2].text
        );
    }

    /// [D] The tile is titled as the mockup's (hub-orchestration.html `.tile-h`): the panel icon and "Detail · T5", the
    /// task's id, in the heading face; with no task selected, "Detail" alone.
    #[test]
    fn the_detail_tile_is_titled_with_its_task() {
        let (rows, images) = detail_tile(&flow(), "task:J#5", &env(2.0), &fonts());
        let title = &rows[0];
        assert_eq!(title.key, "d:title");
        assert!(title.text.ends_with("Detail · T5"), "{}", title.text);
        assert_eq!(title.images.len(), 1);
        assert!(images.iter().any(|(id, _)| *id == title.images[0].1));
        assert!(title.runs.iter().any(|r| r.2 == HEAD), "{:?}", title.runs);
        let (rows, _) = detail_tile(&flow(), "task:nope", &env(1.0), &fonts());
        assert!(rows[0].text.ends_with("Detail"), "{}", rows[0].text);
    }

    /// [D] The detail's action rows are the mockup's (`.detail .acts`: buttons 6 px apart): each as tall as the kit's
    /// small button (22 logical px, a strut first on the row; its box fills the row, so a taller row drew a taller button),
    /// with a 6 px row of its own between two rows of buttons (the boxes abutted); a terminal has none.
    #[test]
    fn the_detail_s_action_rows_are_as_tall_as_the_buttons_with_a_gap_between() {
        for scale in [1.0, 2.0] {
            let (rows, _) = detail_tile(&flow(), "task:J#5", &env(scale), &fonts());
            for key in ["d:act", "d:act2"] {
                let r = rows.iter().find(|r| r.key == key).expect(key);
                assert_eq!(
                    r.spaces.first().copied(),
                    Some((0, 1, (22.0 * scale).round() as u32)),
                    "{key} at scale {scale}"
                );
            }
            let at = |key: &str| rows.iter().position(|r| r.key == key).expect(key);
            let gap = &rows[at("d:act") + 1];
            assert_eq!(gap.key, "d:gapact", "scale {scale}");
            assert_eq!(
                gap.spaces.first().copied(),
                Some((0, 1, (6.0 * scale).round() as u32)),
                "scale {scale}"
            );
            assert_eq!(at("d:act2"), at("d:act") + 2, "scale {scale}");
        }
        let mut tty = env(1.0);
        tty.display = Display::Tty;
        let (rows, _) = detail_tile(&flow(), "task:J#5", &tty, &fonts());
        assert!(
            rows.iter()
                .filter(|r| r.key.starts_with("d:act"))
                .all(|r| r.spaces.is_empty())
        );
    }

    /// [D] The detail's buttons are clickable and small: each carries its command as the kit's action (kind `work-command`,
    /// the registry id as its argument), so the kit adds its 4 px hit pads, and the note under them (`Waiving is yours`)
    /// has a 6 px row above it.
    #[test]
    fn the_detail_s_buttons_carry_their_command_and_the_note_has_room_above() {
        let scale = 2.0;
        let (rows, _) = detail_tile(&flow(), "task:J#5", &env(scale), &fonts());
        let want = [
            ("d:act", "Run the red", "work-flow-run-red"),
            ("d:act", "Tell the agent", "work-flow-tell-agent"),
            ("d:act2", "Waive once", "work-flow-waive"),
            ("d:act2", "Evidence", "work-flow-evidence"),
        ];
        for (key, label, command) in want {
            let row = rows.iter().find(|r| r.key == key).expect(key);
            assert!(
                row.props.iter().any(|p| p.2 == "drgnx-action"
                    && p.3 == json!(["work-command", command])
                    && row.text.contains(label)),
                "{label}: {:?}",
                row.props
            );
        }
        let first = rows.iter().find(|r| r.key == "d:act").expect("d:act");
        assert!(
            first.spaces.iter().any(|s| s.1 == (4.0 * scale) as u32),
            "the hit pad: {:?}",
            first.spaces
        );
        let at = |key: &str| rows.iter().position(|r| r.key == key).expect(key);
        let gap = &rows[at("d:waive:0") - 1];
        assert_eq!(gap.key, "d:gapnote");
        assert_eq!(
            gap.spaces.first().copied(),
            Some((0, 1, (6.0 * scale) as u32))
        );
    }

    #[test]
    fn the_detail_s_actions_are_buttons_the_first_one_primary() {
        // hub-orchestration.html `.acts`: `.btn.pri` Run the red, then `.btn`s: the kit's buttons, the key of each its
        // key hint, their pads the kit's spaces
        let (rows, _) = detail_tile(&flow(), "task:J#5", &env(1.0), &fonts());
        let has = |key: &str, face: &str| {
            let r = rows.iter().find(|r| r.key == key).expect(key);
            r.runs.iter().any(|r| r.2 == face)
        };
        assert!(has("d:act", FaceId::KitButtonPrimary.name()));
        assert!(has("d:act", FaceId::KitButtonSecondary.name()));
        assert!(has("d:act", FaceId::KitKeyHintCap.name()));
        assert!(has("d:act2", FaceId::KitButtonSecondary.name()));
        assert!(!has("d:act2", FaceId::KitButtonPrimary.name()));
        let row = rows.iter().find(|r| r.key == "d:act").expect("d:act");
        assert!(row.text.contains("Run the red  r"), "{}", row.text);
        assert!(!row.spaces.is_empty(), "the kit's pads are spaces");
    }

    /// [D] The detail tile as the mockup (hub-orchestration.html `.detail`): the head is the agent's avatar (a 16 px
    /// circle in its colour, its initial cut out) and name, with the held chip; the task under it in the muted face;
    /// the section heads (`h5`) muted and semibold, the text in the detail's own face (12.5 px, not the table's 12).
    #[test]
    fn the_detail_tile_opens_with_the_agent_s_avatar_and_muted_section_heads() {
        let mut tile = env(2.0);
        tile.width_px = 800;
        tile.palette = vec![("agent-1".into(), "rebeccapurple".into())];
        let (rows, images) = detail_tile(&flow(), "task:J#5", &tile, &fonts());
        let all: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        let all = all.join("\n");
        let head = &rows[1];
        assert_eq!(head.images.len(), 1, "{all}");
        assert!(
            head.text.contains("Sonnet") && head.text.contains("held"),
            "{all}"
        );
        assert!(head.runs.iter().any(|r| r.2 == AGENT), "{:?}", head.runs);
        assert!(
            head.props
                .iter()
                .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
        );
        let (_, svg) = images
            .iter()
            .find(|(id, _)| *id == head.images[0].1)
            .expect("the avatar's image");
        assert!(
            svg.contains("<circle") && svg.contains("rebeccapurple") && svg.contains(">S<"),
            "{svg}"
        );
        assert!(
            svg.contains("width=\"32\""),
            "16 logical px at scale 2: {svg}"
        );
        let sub = &rows[2];
        assert!(
            sub.text.starts_with("T5") && sub.text.contains("Task 5"),
            "{all}"
        );
        assert!(sub.runs.iter().all(|r| r.2 == LABEL), "{:?}", sub.runs);
        for key in ["d:why-h", "d:clear-h", "d:ev-h"] {
            let r = rows
                .iter()
                .find(|r| r.key == key)
                .unwrap_or_else(|| panic!("no {key} in\n{all}"));
            assert!(r.runs.iter().all(|x| x.2 == SECTION), "{key}: {:?}", r.runs);
        }
        let why = rows.iter().find(|r| r.key == "d:why").expect("why");
        assert!(why.runs.iter().all(|x| x.2 == DTEXT), "{:?}", why.runs);
    }

    /// [D] The cards' lines as the mockup's `.bcard`: a machine's checks read "name ✓" (the name in the code face,
    /// the tick after it); a member's tip is in the code face and its note right-aligned at the card's content edge;
    /// the batch ends with what a red does.
    #[test]
    fn the_cards_name_their_checks_before_the_tick_and_right_align_the_notes() {
        let mut f = flow();
        let unit = check("unit");
        f.groups = Some(Runs {
            at: "B".into(),
            checks: vec![unit.clone()],
            evidence: vec![run_of(&unit, "B", "desktop", true)],
        });
        let m = machine_lines(f.groups.as_ref().unwrap());
        let kinds: Vec<String> = m[0]
            .iter()
            .map(|p| match p {
                Piece::Text(t, face) => format!("text {} {face}", t.trim()),
                Piece::Icon(n, _, _) => format!("icon {n}"),
                Piece::Chip(..) => "chip".into(),
                Piece::At(_) => "at".into(),
            })
            .filter(|k| k != &format!("text  {LABEL}"))
            .collect();
        assert_eq!(
            kinds,
            [
                format!("text desktop: {LABEL}"),
                format!("text unit {CODE}"),
                "icon check".into()
            ]
        );
        let cw = 600;
        let lines = batch_lines(&f, cw, &fonts());
        let member = &lines[1];
        assert!(
            member
                .iter()
                .any(|p| matches!(p, Piece::Text(t, CODE) if t.contains("7d21c0e")))
        );
        let (at, said) = match &member[member.len() - 2..] {
            [Piece::At(x), Piece::Text(t, LABEL)] => (*x, t.clone()),
            _ => panic!("the note last, at a stop"),
        };
        assert_eq!(
            at + text_px(&fonts(), LABEL, &said),
            cw,
            "right-aligned: {said}"
        );
        let last = lines.last().expect("a footer");
        assert!(
            last.iter()
                .any(|p| matches!(p, Piece::Text(t, LABEL) if t.starts_with("On a red")))
        );
    }

    /// [D] A task's row lights under the pointer (the mockup's `.row:hover`, `--hover`): `mouse-face` over its span.
    #[test]
    fn a_task_row_lights_under_the_pointer() {
        let (rows, _) = flow_rows(&flow(), &env(1.0), &fonts());
        let row = rows
            .iter()
            .find(|r| r.key == "task:task:J#5")
            .expect("T5's row");
        assert!(
            row.props
                .iter()
                .any(|p| p.2 == "mouse-face" && p.3 == json!(HOVER)),
            "{:?}",
            row.props
        );
    }
}
