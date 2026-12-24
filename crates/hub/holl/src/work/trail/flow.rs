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
mod tests;
