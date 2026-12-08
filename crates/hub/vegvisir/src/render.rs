//! The Work map's rows, built in the hub (`docs/develop/work-space.md`, "Rows"): from a [`Layout`], the items and
//! edges it shows, a view's env and a [`Measure`], the rows the editor only inserts (`rodd`). Card lines with
//! their segments fitted to the card's width, the layer labels, stops at the cards' columns, the rows' heights; on a
//! terminal, or a layout that does not fit, the outline.
//!
//! No I/O and no clock (the job chips' time comes in as [`Scene::now`]): the hub measures with the class's fonts,
//! tests with a fixed advance. What a row holds of the selection (its face, the dimming, the search) is the editor's:
//! each card's text carries `drgnx-work-id`, and the inserter puts the selection over it as its last step.
//!
//! Row keys: `row:LAYER:BLOCK-LINE:SUB:LINE` (one row per text line of a layout row), `band:LAYER:BLOCK-LINE:SUB`
//! (the band above that row), `outline:ID:LINE`, `outline-none` and `notice`.

use std::collections::{BTreeMap, BTreeSet};

use rodd::fit::{self, Measure};
use rodd::fit_tty;
use rodd::svg::{Palette, Svg};
use rodd::{ImageId, Row, RowBuilder};
use serde_json::Value;

use crate::layout::{Form, Layout};
use crate::model::{Fields, JobFact, State};
use crate::{Edge, EdgeKind, Item, ItemId, Kind};
use rodd::faces::FaceId;
use rodd::kit::{self, ChipFill, Comp, Tone};

/// The layer labels' margin, logical px.
pub const MARGIN: u32 = 84;
/// The eight layers' labels, sentence case.
pub const LAYER_NAMES: [&str; 8] = [
    "You asked",
    "Specs",
    "Plans",
    "Tasks",
    "Agents",
    "Branches",
    "Files",
    "Runs on",
];
/// The face that gives a card's text (and the strip's chips) its font, under the pieces' own faces: each is measured
/// in the font the editor says its face draws in (work-space-dark.html `.acardm`, the caption size).
const CARD_FONT: &str = FaceId::WorkCard.name();

/// Whether the map is drawn as an outline: by the layout (a terminal, or a layout that does not fit), or the user's
/// `O` either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outline {
    #[default]
    Auto,
    On,
    Off,
}

/// What a (view, display class) looks like, from its `view/env`.
#[derive(Clone, Debug)]
pub struct Env<'a> {
    /// The editor's env epoch: image ids carry it.
    pub epoch: u64,
    pub scale: f32,
    pub tty: bool,
    /// The character cell, px.
    pub cell: (u32, u32),
    /// The narrowest window's body width, px.
    pub width_px: u32,
    pub palette: &'a Palette,
    pub tty_widths: &'a [(u32, u32, u8)],
    /// A card line's text height in px and the share of it above the baseline, percent (a lane image matches it).
    pub line: (u32, u32),
    /// The editor's theme is a high-contrast one (`view/env`'s `hc`): a Timeline segment writes its kind's letter, a
    /// bar's tail is an outline.
    pub hc: bool,
}

/// What the map shows.
#[derive(Clone, Copy, Debug)]
pub struct Scene<'a> {
    pub items: &'a BTreeMap<ItemId, Item>,
    pub edges: &'a [Edge],
    pub layout: &'a Layout,
    /// Items with a new conclusion (the `new` chip).
    pub new: &'a BTreeSet<ItemId>,
    /// The edges on the selection's chain (drawn in the accent).
    pub chain: &'a [Edge],
    pub outline: Outline,
    /// The selected item: its card is drawn in the ring faces.
    pub selected: Option<&'a ItemId>,
    /// Seconds since the epoch, for the job chips' elapsed time.
    pub now: u64,
}

/// The rows and the images they name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawn {
    pub rows: Vec<Row>,
    pub images: Vec<(ImageId, String)>,
}

/// A layout's rows in draw order with the items of each, left to right, and the layers' counts: made once per
/// layout (every sort is here), read by each row.
#[derive(Clone, Debug, Default)]
pub struct Index {
    /// Layout row index → its items by their x.
    items: Vec<Vec<ItemId>>,
    /// The keys in y order: (a band?, the layout row's index); each band above its row.
    order: Vec<(bool, usize)>,
    /// Per layer (1–6), its first row's index in draw order.
    first: [Option<usize>; 9],
    /// Per layer, how many items it holds.
    count: [usize; 9],
    /// Each placed item's first row (a port's chip sits in the band above it).
    first_row: BTreeMap<ItemId, usize>,
}

impl Index {
    pub fn of(s: &Scene) -> Index {
        let l = s.layout;
        let mut items: Vec<Vec<(u32, ItemId)>> = vec![Vec::new(); l.rows.len()];
        let mut count = [0; 9];
        for (id, it) in s.items {
            let layer = it.kind.layer();
            count[usize::from(layer)] += 1;
            let rect = l.at.get(id);
            for (i, r) in l.rows.iter().enumerate() {
                let inside = match rect {
                    Some(rc) => rc.y >= r.y && rc.y < r.y + r.height_units,
                    None => r.collapsed,
                };
                if r.layer == layer && inside {
                    items[i].push((rect.map_or(0, |rc| rc.x), id.clone()));
                }
            }
        }
        let mut first_row = BTreeMap::new();
        for (i, v) in items.iter().enumerate() {
            for (_, id) in v {
                first_row.entry(id.clone()).or_insert(i);
            }
        }
        let items = items
            .into_iter()
            .map(|mut v| {
                v.sort_by_key(|(x, _)| *x);
                v.into_iter().map(|(_, id)| id).collect()
            })
            .collect();
        let mut by_y: Vec<usize> = (0..l.rows.len()).collect();
        by_y.sort_by_key(|&i| l.rows[i].y);
        let mut order = Vec::new();
        let mut first = [None; 9];
        for i in by_y {
            if l.bands.iter().any(|b| b.row as usize == i) {
                order.push((true, i));
            }
            first[usize::from(l.rows[i].layer)].get_or_insert(i);
            order.push((false, i));
        }
        Index {
            items,
            order,
            first,
            count,
            first_row,
        }
    }
}

/// The map's rows: the cards' (or, on a terminal or a layout that does not fit, the outline's).
pub fn rows(s: &Scene, index: &Index, env: &Env, m: &dyn Measure) -> Drawn {
    let outline = match s.outline {
        Outline::On => true,
        Outline::Off => false,
        Outline::Auto => env.tty || !s.layout.fits,
    };
    if outline {
        return Drawn {
            rows: outline_rows(s, env, m),
            images: Vec::new(),
        };
    }
    let g = Geo::new(env);
    let e = Edges::new(s, env, &g);
    let mut images = BTreeMap::new();
    let mut rows = Vec::new();
    for &(band, i) in &index.order {
        if band {
            rows.push(band_row(s, index, i, &g, &e, &mut images));
        } else {
            rows.extend(card_rows(s, index, i, &g, m, &e, &mut images));
        }
    }
    Drawn {
        rows,
        images: images.into_iter().collect(),
    }
}

/// The scale of an env: its display scale, the zooms already folded in by the hub.
pub(crate) fn scale_of(scale: f32) -> kvardi::Scale {
    kvardi::Scale {
        output: scale,
        ..kvardi::Scale::default()
    }
}

/// LP logical pixels as whole device pixels (kvardi's one rounding rule).
pub(crate) fn rounded(lp: f32, scale: &kvardi::Scale) -> u32 {
    u32::try_from(kvardi::Lp(lp).to_px(scale).0).unwrap_or(0)
}

/// LP logical pixels as a device length that may lie between pixels (a stroke, a dash).
pub(crate) fn len(lp: f32, scale: &kvardi::Scale) -> f32 {
    kvardi::Lp(lp).to_px_f32(scale)
}

/// Units and px at one scale.
struct Geo {
    scale: kvardi::Scale,
    margin: u32,
}

impl Geo {
    fn new(env: &Env) -> Geo {
        let scale = scale_of(if env.scale > 0.0 { env.scale } else { 1.0 });
        Geo {
            scale,
            margin: rounded(MARGIN as f32, &scale),
        }
    }

    /// UNITS (4 logical px each) in device px.
    fn px(&self, units: u32) -> u32 {
        rounded(units as f32 * 4.0, &self.scale)
    }
}

fn row_key(s: &Scene, i: usize) -> String {
    let r = &s.layout.rows[i];
    format!("{}:{}:{}", r.layer, r.block_line, r.sub)
}

/// The band above layout row I, as high as the band: each tile a curve or a port crosses, an image at its column,
/// else blank.
fn band_row(
    s: &Scene,
    index: &Index,
    i: usize,
    g: &Geo,
    e: &Edges,
    images: &mut BTreeMap<ImageId, String>,
) -> Row {
    let units = s
        .layout
        .bands
        .iter()
        .find(|b| b.row as usize == i)
        .map_or(1, |b| b.height_units);
    let mut b = RowBuilder::new(format!("band:{}", row_key(s, i)));
    let tiles = e.tiles(index, i, g);
    if tiles.is_empty() {
        b.push(" ", Some(FaceId::WorkBand.name()));
    }
    for (t, svg, alt) in tiles {
        let id = e.id(&svg);
        images.entry(id).or_insert(svg);
        let start = b.pos();
        b.stop(t * e.tile).image(id, &alt);
        let end = b.pos();
        b.face(start, end, FaceId::WorkBand.name());
    }
    b.height(1, g.px(units).saturating_sub(1));
    b.finish()
}

/// How many task cards of one plan a row shows before the rest collapse into one "+N" chip (flow-day-v2).
pub const TASKS_SHOWN: usize = 6;

/// CARDS of a row with a plan's tasks past [`TASKS_SHOWN`] collapsed: the first six, left to right, stay; the next card shows
/// "+N" (N the tasks left out) in its place and the others are not drawn. A task an agent works on never collapses.
fn collapse_tasks<'a>(
    s: &Scene,
    cards: Vec<(&'a ItemId, Vec<Line>)>,
) -> Vec<(&'a ItemId, Vec<Line>)> {
    let worked = |id: &ItemId| {
        s.edges.iter().any(|e| {
            e.kind == EdgeKind::CameFrom
                && &e.from == id
                && s.items.get(&e.to).is_some_and(|a| a.kind == Kind::Agent)
        })
    };
    // a plan's task chips may wrap over several rows: they count across them, in reading order (row, then column)
    // (row, column) of each task chip, by the plan it belongs to
    type Reading<'a> = Vec<((u32, u32), &'a ItemId)>;
    let mut by_plan: BTreeMap<Option<&ItemId>, Reading> = BTreeMap::new();
    for (id, it) in s.items.iter().filter(|(_, it)| it.kind == Kind::Task) {
        if let Some(r) = s.layout.at.get(id).filter(|_| !worked(id)) {
            by_plan
                .entry(it.block.as_ref())
                .or_default()
                .push(((r.y, r.x), id));
        }
    }
    let mut hidden: BTreeSet<&ItemId> = BTreeSet::new();
    let mut more: BTreeMap<&ItemId, usize> = BTreeMap::new();
    for (_, mut tasks) in by_plan {
        tasks.sort();
        if tasks.len() > TASKS_SHOWN {
            let rest = &tasks[TASKS_SHOWN..];
            more.insert(rest[0].1, rest.len());
            hidden.extend(rest.iter().map(|t| t.1));
        }
    }
    cards
        .into_iter()
        .filter_map(|(id, lines)| match more.get(id) {
            Some(n) => Some((id, vec![Line::plain(format!("+{n}"))])),
            None if hidden.contains(id) => None,
            None => Some((id, lines)),
        })
        .collect()
}

/// How many text lines layout row R holds: five for a rich agent row, two for a compact one, else one.
fn row_lines(r: &crate::layout::Row) -> u32 {
    match (r.layer, r.height_units) {
        (5, h) if h >= 20 => 5,
        (5, _) => 2,
        _ => 1,
    }
}

/// The lines of layout row I, one row each: its cards and the lanes that pass through it, by their columns.
fn card_rows(
    s: &Scene,
    index: &Index,
    i: usize,
    g: &Geo,
    m: &dyn Measure,
    e: &Edges,
    images: &mut BTreeMap<ImageId, String>,
) -> Vec<Row> {
    let r = &s.layout.rows[i];
    let n = row_lines(r);
    let line_px = g.px(r.height_units) / n;
    let label = layer_label(s, index, i);
    let ids = &index.items[i];
    let cards: Vec<(&ItemId, Vec<Line>)> = ids
        .iter()
        .filter_map(|id| s.items.get(id).map(|it| (id, card_lines(s, it))))
        .collect();
    let cards = collapse_tasks(s, cards);
    let lanes: Vec<(u32, ImageId, String)> = e
        .lanes(i, g)
        .into_iter()
        .map(|(col, svg, alt)| {
            let id = e.id(&svg);
            images.entry(id).or_insert(svg);
            (col, id, alt)
        })
        .collect();
    // the cards then the lanes, by column (a stable sort: a card before a lane at its column)
    let mut parts: Vec<(u32, Part)> = cards
        .iter()
        .enumerate()
        .map(|(k, (id, _))| {
            let x = s.layout.at.get(*id).map_or(0, |r| r.x);
            (g.margin + g.px(x), Part::Card(k))
        })
        .chain(lanes.iter().enumerate().map(|(k, l)| (l.0, Part::Lane(k))))
        .collect();
    parts.sort_by_key(|p| p.0);
    (0..n)
        .map(|line| {
            let mut b = RowBuilder::new(format!("row:{}:{line}", row_key(s, i)));
            if line == 0 && !label.is_empty() {
                let text = fit_px(
                    m,
                    Some(FaceId::WorkLabel.name()),
                    &label,
                    g.margin.saturating_sub(8),
                );
                b.push(&text, Some(FaceId::WorkLabel.name()));
            }
            for (_, part) in &parts {
                match *part {
                    Part::Card(k) => {
                        let (id, lines) = &cards[k];
                        segment(&mut b, s, id, lines, line as usize, g, m, e, images);
                    }
                    Part::Lane(k) => {
                        let (col, id, alt) = &lanes[k];
                        b.stop(*col).image(*id, alt);
                    }
                }
            }
            b.height(1, line_px.saturating_sub(1));
            b.finish()
        })
        .collect()
}

/// What a card row's line holds at a column: a card or a lane (by its index).
#[derive(Clone, Copy)]
enum Part {
    Card(usize),
    Lane(usize),
}

/// The label of layout row I's first line: the layer's name on its first row, a collapsed layer's with its count.
fn layer_label(s: &Scene, index: &Index, i: usize) -> String {
    let r = &s.layout.rows[i];
    let name = LAYER_NAMES[usize::from(r.layer.clamp(1, 8)) - 1];
    if r.collapsed {
        format!("{name} · {}", index.count[usize::from(r.layer)])
    } else if index.first[usize::from(r.layer)] == Some(i) {
        name.to_owned()
    } else {
        String::new()
    }
}

/// TEXT drawn in FACE cut with an ellipsis to at most PX wide (the editor's `drgnx-view-fit`: no slack of its own).
fn fit_px(m: &dyn Measure, face: Option<&str>, text: &str, px: u32) -> String {
    fit::fit_in(m, face, text, px as f32 + fit::SLACK)
}

/// One text line of a card: pieces, each in a face or none.
#[derive(Clone, Debug, Default, PartialEq)]
struct Line(
    Vec<(String, Option<&'static str>)>,
    /// A Lucide icon (its name, and the glyph a terminal shows) before the text.
    Option<(&'static str, &'static str)>,
);

impl Line {
    fn push(&mut self, text: impl Into<String>, face: Option<&'static str>) -> &mut Self {
        self.0.push((text.into(), face));
        self
    }

    fn plain(text: impl Into<String>) -> Line {
        let mut l = Line::default();
        l.push(text, None);
        l
    }

    fn text(&self) -> String {
        self.0.iter().map(|(t, _)| t.as_str()).collect()
    }

    /// Pushed into B cut to the FIT text's first chars (the ellipsis after them has no face).
    fn push_fitted(&self, b: &mut RowBuilder, fitted: &str) {
        let whole = self.text();
        if fitted == whole {
            for (t, f) in &self.0 {
                b.push(t, *f);
            }
            return;
        }
        let mut keep = fitted.chars().count().saturating_sub(1);
        for (t, f) in &self.0 {
            if keep == 0 {
                break;
            }
            let n = t.chars().count();
            if n <= keep {
                b.push(t, *f);
                keep -= n;
            } else {
                let cut: String = t.chars().take(keep).collect();
                b.push(&cut, *f);
                keep = 0;
            }
        }
        b.push(&fit::ELLIPSIS.to_string(), None);
    }
}

/// Line LINE of ID's card at its x, fitted to its width: a stop at its left, its text (the card's face under the
/// text's own), a stop at its right; nothing when the card has fewer lines or no place.
#[allow(clippy::too_many_arguments)] // a card line's row, its geometry, its fonts and the image table: one place, no struct for one caller
fn segment(
    b: &mut RowBuilder,
    s: &Scene,
    id: &ItemId,
    lines: &[Line],
    line: usize,
    g: &Geo,
    m: &dyn Measure,
    e: &Edges,
    images: &mut BTreeMap<ImageId, String>,
) {
    let (Some(rect), Some(l)) = (s.layout.at.get(id), lines.get(line)) else {
        return;
    };
    let left = g.margin + g.px(rect.x);
    let right = g.margin + g.px(rect.x + rect.w);
    let icon_px = rounded(ICON_PX as f32, &g.scale);
    let icon = l.1.filter(|(name, _)| !name.is_empty());
    // the text sits inside the card: 10 px from the border of an agent's, 8 px of a chip's
    let pad = rounded(if lines.len() > 1 { 10.0 } else { 8.0 }, &g.scale);
    let room = (right - left).saturating_sub(10 + pad);
    // a `new` mark at the end of the line keeps its place: the text before it is what gets cut
    let tail =
        l.0.last()
            .filter(|(_, f)| *f == Some(FaceId::WorkNew.name()))
            .cloned();
    let body = match &tail {
        Some(_) => Line(l.0[..l.0.len() - 1].to_vec(), l.1),
        None => l.clone(),
    };
    let tail_px = tail.as_ref().map_or(0, |(t, f)| {
        fit::width_in(m, Some(f.unwrap_or(CARD_FONT)), t).ceil() as u32
    });
    let fitted = fit_px(
        m,
        Some(CARD_FONT),
        &body.text(),
        room.saturating_sub(if icon.is_some() { icon_px } else { 0 } + tail_px),
    );
    b.stop(left);
    let start = b.pos();
    b.stop(left + pad);
    if let Some((name, alt)) = icon {
        match e.icon(name, icon_px) {
            Some((id, svg)) => {
                images.entry(id).or_insert(svg);
                b.image(id, alt);
            }
            None => {
                b.push(alt, None);
            }
        }
    } else if let Some((_, alt)) = l.1 {
        b.push(alt, None);
    }
    let body_at = b.pos();
    body.push_fitted(b, &fitted);
    // a machine's job chips link to the agents that started them (`drgnx-work-link`); a line that is cut links the part of
    // a chip it still shows (a window too narrow for every chip leaves them reachable)
    if let Some(it) = s.items.get(id) {
        let text = body.text();
        let shown = fitted.chars().count() - usize::from(fitted != text);
        for j in &it.chips {
            let (Some(agent), Some(off)) = (&j.links_to, text.find(&job_chip_text(j))) else {
                continue;
            };
            let first = text[..off].chars().count();
            let last = (first + job_chip_text(j).chars().count()).min(shown);
            if last > first {
                b.prop(
                    body_at + first as u32,
                    body_at + last as u32,
                    "drgnx-work-link",
                    Value::String(agent.0.clone()),
                );
            }
        }
    }
    if let Some((t, f)) = &tail {
        b.push(t, *f);
    }
    b.stop(right);
    let end = b.pos();
    b.face(
        start,
        end,
        card_face(lines.len(), line, s.selected == Some(id)),
    );
    // with a selection, what is off its chain is muted (the mockup's dimmed rest), under the text's own faces
    if off_chain(s, id) {
        b.face(start, end, FaceId::WorkDim.name());
    }
    b.face(start, end, FaceId::WorkCard.name());
    b.prop(start, end, "drgnx-work-id", Value::String(id.0.clone()));
}

/// Whether ID is off the selection's chain: there is a selection, and ID is neither it nor an end of an edge on its
/// chain.
fn off_chain(s: &Scene, id: &ItemId) -> bool {
    s.selected
        .is_some_and(|sel| sel != id && !s.chain.iter().any(|e| &e.from == id || &e.to == id))
}

/// The decoration face of line I of a card of N lines; the selected card's is the ring's (`drgnx-card-sel-*`).
fn card_face(n: usize, i: usize, selected: bool) -> &'static str {
    match (selected, n, i) {
        (false, 1, _) => FaceId::CardSingle.name(),
        (false, _, 0) => FaceId::CardTop.name(),
        (false, n, i) if i + 1 == n => FaceId::CardBottom.name(),
        (false, _, _) => FaceId::CardMid.name(),
        (true, 1, _) => FaceId::CardSelSingle.name(),
        (true, _, 0) => FaceId::CardSelTop.name(),
        (true, n, i) if i + 1 == n => FaceId::CardSelBottom.name(),
        (true, _, _) => FaceId::CardSelMid.name(),
    }
}

/// The text lines of IT's card, by its form: five (a rich agent), two (a compact agent or a subagent) or one.
fn card_lines(s: &Scene, it: &Item) -> Vec<Line> {
    match it.kind {
        Kind::Agent if s.layout.form.get(&it.id) == Some(&Form::Rich) => rich_lines(s, it),
        Kind::Agent | Kind::Subagent => compact_lines(s, it),
        _ => vec![chip_line(it)],
    }
}

fn state_name(st: State) -> &'static str {
    match st {
        State::Queued => "queued",
        State::Running => "running",
        State::Waiting => "waiting",
        State::NeedsYou => "needs-you",
        State::Review => "review",
        State::Paused => "paused",
        State::Stalled => "stalled",
        State::Finished => "finished",
    }
}

/// The words of a state: "needs you", or its name.
fn state_word(f: &Fields) -> String {
    match f.state {
        Some(State::NeedsYou) => "needs you".into(),
        Some(st) => state_name(st).into(),
        None => String::new(),
    }
}

/// What an agent is doing, in words: a step class as its participle (`test` is `testing`), a finished run waiting
/// for you as `done · ready`, else the class as it is, else the state's words.  The step class is what a running agent
/// does; once its turn ends (waiting, needs you, paused…) the card says the state, never its last step (UX audit W4:
/// "thinking · 0 min" stayed after the turn).
pub fn activity(f: &Fields) -> String {
    if f.state == Some(State::Review) {
        return "done · ready".into();
    }
    let running = matches!(f.state, None | Some(State::Running));
    match f.activity.as_deref().filter(|_| running) {
        Some(c) => match c {
            "test" => "testing".into(),
            "edit" => "editing".into(),
            "think" => "thinking".into(),
            "read" => "reading".into(),
            "search" => "searching".into(),
            "write" => "writing".into(),
            other => other.to_owned(),
        },
        None => state_word(f),
    }
}

/// The dot of IT's state in its face; a runner's follows the runner's own state.
fn dot(it: &Item) -> (&'static str, &'static str) {
    if let Some(r) = &it.fields.runner {
        let face = match r.look {
            crate::model::RunnerLook::Ready if r.jobs > 0 => FaceId::RunnersRunning.name(),
            crate::model::RunnerLook::Ready => FaceId::RunnersReady.name(),
            crate::model::RunnerLook::Out => FaceId::RunnersOut.name(),
            crate::model::RunnerLook::Attention => FaceId::RunnersAttention.name(),
            crate::model::RunnerLook::Error => FaceId::RunnersError.name(),
            crate::model::RunnerLook::Subtle => FaceId::RunnersSubtle.name(),
        };
        return ("●", face);
    }
    let face = match it.fields.state {
        Some(State::Running) => FaceId::WorkChain.name(),
        Some(State::NeedsYou) => FaceId::WorkNeedsYou.name(),
        Some(State::Review | State::Stalled) => FaceId::WorkOverlap.name(),
        _ => FaceId::WorkDim.name(),
    };
    ("●", face)
}

/// The agent colour number (1–6) of IT.
pub fn agent_number(it: &Item) -> u8 {
    let order = i64::try_from(it.order.max(1)).unwrap_or(1);
    u8::try_from((order - 1).rem_euclid(6) + 1).unwrap_or(1)
}

/// The filled circle behind an agent's initial, by its number (work-space-dark.html `.who`).
const WHO_FACES: [&str; 6] = [
    FaceId::WorkWho1.name(),
    FaceId::WorkWho2.name(),
    FaceId::WorkWho3.name(),
    FaceId::WorkWho4.name(),
    FaceId::WorkWho5.name(),
    FaceId::WorkWho6.name(),
];

/// The agent badge: the model's initial in the agent's colour.
fn badge(it: &Item) -> (String, &'static str) {
    let initial = it
        .fields
        .model
        .as_deref()
        .and_then(|m| m.chars().next())
        .map_or("?".to_owned(), |c| c.to_uppercase().collect());
    (
        format!(" {initial} "),
        WHO_FACES[usize::from(agent_number(it)) - 1],
    )
}

/// The name of the file both agents edit (their branches' changed files), if there is one: the first by name.
pub fn shared_file(
    edges: &[Edge],
    items: &BTreeMap<ItemId, Item>,
    a: &ItemId,
    b: &ItemId,
) -> Option<String> {
    let edited = |agent: &ItemId| -> BTreeSet<ItemId> {
        let branches: Vec<&ItemId> = edges
            .iter()
            .filter(|e| e.kind == EdgeKind::CameFrom && e.from == *agent)
            .map(|e| &e.to)
            .collect();
        edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Edits && branches.contains(&&e.from))
            .map(|e| e.to.clone())
            .collect()
    };
    let (mine, theirs) = (edited(a), edited(b));
    mine.intersection(&theirs)
        .filter_map(|id| items.get(id))
        .map(|f| f.label.rsplit('/').next().unwrap_or(&f.label).to_owned())
        .min()
}

/// The item an overlap edge joins ID to, as "model · label".
fn partner(s: &Scene, id: &ItemId) -> Option<String> {
    let e = s
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::Overlap && (e.from == *id || e.to == *id))?;
    let other = if e.from == *id { &e.to } else { &e.from };
    let it = s.items.get(other)?;
    Some(match &it.fields.model {
        Some(m) => format!("{m} · {}", it.label),
        None => it.label.clone(),
    })
}

/// The agent card's job chip: "job · NAME · M:SS/Nm" at NOW, or "job · NAME · waiting".
fn job_chip(job: &JobFact, now: u64) -> String {
    if job.state == "waiting" {
        return format!("job · {} · waiting", job.name);
    }
    let secs = now.saturating_sub(job.started);
    let limit = job.limit_min.map_or(String::new(), |l| format!("/{l}m"));
    format!(
        "job · {} · {}:{:02}{limit}",
        job.runner.as_deref().unwrap_or(&job.name),
        secs / 60,
        secs % 60
    )
}

fn new_chip(s: &Scene, it: &Item, l: &mut Line) {
    if s.new.contains(&it.id) {
        l.push(" new ", Some(FaceId::WorkNew.name()));
    }
}

/// The five lines of a rich agent card: who, its task, how it is going, its latest conclusion, the flag
/// (work-space-dark.html `.acardm`: the going line in the UI font with its numbers in the code font).
fn rich_lines(s: &Scene, it: &Item) -> Vec<Line> {
    let f = &it.fields;
    let (d, dface) = dot(it);
    let (bdg, bface) = badge(it);
    let mut who = Line::default();
    who.push(d, Some(dface))
        .push(" ", None)
        .push(bdg, Some(bface))
        .push(" ", None);
    if let Some(m) = f.model.as_ref().filter(|m| !names_model(&it.label, m)) {
        who.push(format!("{m} · "), Some(FaceId::WorkTitle.name()));
    }
    who.push(it.label.clone(), Some(FaceId::WorkTitle.name()));
    // the going line: the activity, then each number (minutes, spend, progress) in the code font
    let mut going = Line::default();
    going.push(activity(f), Some(FaceId::TextMuted.name()));
    let numbers: Vec<String> = f
        .minutes
        .map(|m| format!("{m} min"))
        .into_iter()
        .chain(f.spend.clone())
        .chain(f.progress.map(|(a, b)| format!("{a}/{b}")))
        .collect();
    for n in numbers {
        going
            .push(" · ", Some(FaceId::TextMuted.name()))
            .push(n, Some(FaceId::WorkMeta.name()));
    }
    if let Some(c) = f.context.filter(|c| *c > 80) {
        going
            .push(" · ", Some(FaceId::TextMuted.name()))
            .push(format!("ctx {c} %"), Some(FaceId::WorkMeta.name()));
    }
    if let Some(j) = &f.job {
        going
            .push(" · ", Some(FaceId::TextMuted.name()))
            .push(job_chip(j, s.now), Some(FaceId::TextMuted.name()));
    }
    let mut concl = Line::default();
    if let Some(c) = &f.conclusion {
        concl.push(format!("→ {c}"), Some(FaceId::TextMuted.name()));
        new_chip(s, it, &mut concl);
    }
    let flag = if it.warn {
        let mut l = Line::default();
        let other = s
            .edges
            .iter()
            .find(|e| e.kind == EdgeKind::Overlap && (e.from == it.id || e.to == it.id))
            .map(|e| if e.from == it.id { &e.to } else { &e.from });
        let text = match other.and_then(|o| s.items.get(o).map(|oi| (o, oi))) {
            Some((o, oi)) => {
                let name = oi.label.rsplit(" · ").next().unwrap_or(&oi.label);
                match shared_file(s.edges, s.items, &it.id, o) {
                    Some(file) => format!("⚠ {file} with {name}"),
                    None => format!("⚠ shares files with {name}"),
                }
            }
            None => "⚠ overlap".into(),
        };
        l.push(text, Some(FaceId::WorkOverlap.name()));
        l
    } else {
        let mut bits = Vec::new();
        bits.extend(f.reads.map(|r| format!("reads {r}")));
        bits.extend(f.edits.map(|(n, p, m)| format!("edits {n} (+{p} −{m})")));
        let mut l = Line::default();
        l.push(bits.join(" · "), Some(FaceId::TextSubtle.name()));
        l
    };
    vec![
        who,
        Line::plain(f.task.clone().unwrap_or_default()),
        going,
        concl,
        flag,
    ]
}

/// The two lines of a compact agent card or a subagent: who, and how it is going (with the overlap mark).
fn compact_lines(s: &Scene, it: &Item) -> Vec<Line> {
    let f = &it.fields;
    let (d, dface) = dot(it);
    let (bdg, bface) = badge(it);
    let mut who = Line::default();
    who.push(d, Some(dface))
        .push(" ", None)
        .push(bdg, Some(bface))
        .push(" ", None);
    if let (Some(m), Kind::Agent) = (
        f.model.as_ref().filter(|m| !names_model(&it.label, m)),
        it.kind,
    ) {
        who.push(format!("{m} · "), Some(FaceId::WorkTitle.name()));
    }
    who.push(it.label.clone(), Some(FaceId::WorkTitle.name()));
    new_chip(s, it, &mut who);
    let mut bits = vec![activity(f)];
    bits.extend(f.minutes.map(|m| format!("{m}m")));
    bits.extend(f.job.as_ref().map(|j| job_chip(j, s.now)));
    let mut going = Line::plain(bits.join(" "));
    if it.warn {
        going.push(" ⚠", Some(FaceId::WorkOverlap.name()));
    }
    vec![who, going]
}

/// A machine's name on a chip: "desk" for "desktop" (work-space-dark.html), else its own.
fn short_machine(label: &str) -> &str {
    if label == "desktop" { "desk" } else { label }
}

/// Whether LABEL already begins with MODEL and its separator (the model's own label for a session with a model).
fn names_model(label: &str, model: &str) -> bool {
    label
        .strip_prefix(model)
        .is_some_and(|r| r.starts_with(" · "))
}

/// A runner's icon by its kind (the default glyphs of `drgnx-face-glyphs`).
fn icon(name: &str) -> &'static str {
    match name {
        "monitor" | "laptop" => "▭",
        "cloud" => "☁",
        _ => "☰",
    }
}

/// A job's chip text: its name and state, in the chip's own room.
fn job_chip_text(j: &crate::model::JobChip) -> String {
    format!(" {} · {} ", j.name, j.state)
}

/// The one line of a chip item: ask, spec, plan, branch, file or machine.
fn chip_line(it: &Item) -> Line {
    let f = &it.fields;
    let mut l = Line::default();
    if it.needs_you {
        l.push("⚑ ", Some(FaceId::WorkNeedsYou.name()));
    }
    let runner = f.runner.as_ref().filter(|_| it.kind == Kind::Machine);
    if let Some(r) = runner {
        let (d, dface) = dot(it);
        l.push(d, Some(dface))
            .push(format!(" {}", icon(&r.icon)), None);
    } else {
        // a Lucide icon in an image of its own (its glyph on a terminal): `segment` puts it first on the line
        let (name, alt) = match it.kind {
            Kind::Ask => ("message-square", "❝"),
            Kind::Spec => ("file-text", "◫"),
            Kind::Plan => ("list-checks", "☰"),
            Kind::Task => ("flag", "⚑"),
            Kind::Branch => ("git-branch", "⑂"),
            Kind::File => ("file-code", "▭"),
            Kind::Machine if it.label == "laptop" => ("laptop", "▭"),
            Kind::Machine => ("monitor", "▣"),
            _ => ("", "·"),
        };
        l.1 = Some((name, alt));
    }
    let extra: Vec<String> = match it.kind {
        Kind::Task => f
            .task_state
            .map(|s| format!("{} {}", s.glyph(), s.word()))
            .into_iter()
            .collect(),
        Kind::Plan => f
            .progress
            .map(|(a, b)| format!("{a}/{b}"))
            .into_iter()
            .collect(),
        // a branch whose agent runs somewhere shows that as its tag (a chip of its own), else its edits
        Kind::Branch if f.tag.is_some() => Vec::new(),
        Kind::Branch => f
            .edits
            .map(|e| format!("edits {}", e.0))
            .into_iter()
            .collect(),
        Kind::File => f
            .change
            .map(|(p, m)| format!("+{p} −{m}"))
            .into_iter()
            .collect(),
        Kind::Machine => f
            .slots
            .map(|(u, t)| format!("{u}/{t}"))
            .into_iter()
            .chain(runner.and_then(|r| r.cost.clone()))
            .collect(),
        _ => Vec::new(),
    };
    // a file by its name (the path is its label's), a machine by its own name (only the strip abbreviates)
    let name = if it.kind == Kind::File {
        it.label.rsplit('/').next().unwrap_or(&it.label).to_owned()
    } else if it.kind == Kind::Ask {
        format!("“{}”", it.label)
    } else {
        it.label.clone()
    };
    l.push(format!(" {name}"), None);
    if let (Kind::Branch, Some(tag)) = (it.kind, f.tag.as_ref()) {
        l.push(" ", None)
            .push(format!(" {tag} "), Some(FaceId::WorkChip.name()));
    }
    if runner.is_some_and(|r| r.mac) {
        l.push(" macOS", Some(FaceId::RunnersOs.name()));
    }
    match (it.kind, f.change) {
        // a file's change: the added and the removed in their own colours (`session.rs +40 −3`)
        (Kind::File, Some((p, m))) => {
            l.push(" ", None)
                .push(format!("+{p}"), Some(FaceId::WorkPlus.name()))
                .push(" ", None)
                .push(format!("−{m}"), Some(FaceId::WorkMinus.name()));
        }
        // a plan's progress is a chip of its own, a machine's slots follow its name
        (Kind::Plan, _) if !extra.is_empty() => {
            l.push(" ", None).push(
                format!(" {} ", extra.join(" · ")),
                Some(FaceId::WorkChip.name()),
            );
        }
        // a task card: the kit's status dot (its glyph in the state's face) and its word, never colour alone
        (Kind::Task, _) if f.task_state.is_some() => {
            let s = f.task_state.unwrap_or(crate::TaskState::NotStarted);
            l.push(" · ", None)
                .push(s.glyph(), Some(task_dot(s)))
                .push(format!(" {}", s.word()), None);
        }
        (Kind::Machine, _) if !extra.is_empty() => {
            l.push(format!(" {}", extra.join(" · ")), None);
        }
        _ if !extra.is_empty() => {
            l.push(format!(" · {}", extra.join(" · ")), None);
        }
        _ => {}
    }
    // a machine's jobs, one chip each (the chip links to the agent that started it: `segment` puts the link on it)
    if it.kind == Kind::Machine {
        for j in &it.chips {
            l.push(" ", None)
                .push(job_chip_text(j), Some(FaceId::WorkChip.name()));
        }
    }
    if it.warn {
        l.push(" ⚠", Some(FaceId::WorkOverlap.name()));
    }
    l
}

/// The kit's status-dot face of a task's state.
fn task_dot(s: crate::TaskState) -> &'static str {
    match s {
        crate::TaskState::Done => FaceId::KitStatusDotDone,
        crate::TaskState::Running => FaceId::KitStatusDotRunning,
        crate::TaskState::NeedsYou => FaceId::KitStatusDotNeedsYou,
        crate::TaskState::NotStarted => FaceId::KitStatusDotIdle,
    }
    .name()
}

// ---- the edges: band tiles and lanes -----------------------------------------------------------------------------

/// The width of an edge tile, logical px: any width from 128 to 256 costs the same to raster, so it is a layout
/// choice.
pub const TILE: u32 = 192;

/// An edge on the selection's chain: drawn in the accent, or (an edit) in its agent's colour, one px wider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Accent,
    Agent(u8),
}

/// What the edges are drawn from: the chain's marks, each agent's colour number, the labels.
struct Edges<'a> {
    s: &'a Scene<'a>,
    chain: BTreeMap<(&'a ItemId, &'a ItemId, EdgeKind), Mark>,
    palette: &'a Palette,
    epoch: u64,
    /// A card line's text height and ascent percent.
    line: (u32, u32),
    tile: u32,
}

/// An edge kind's look off the chain: (palette role, width, dash), logical px. Every kind differs from every other
/// in width or dash, so colour is never the only difference; `agent` is the agent's own colour.
fn stroke(kind: EdgeKind) -> (&'static str, f32, &'static [f32]) {
    match kind {
        EdgeKind::Edits => ("edit", 2.0, &[]),
        EdgeKind::Reads => ("agent", 1.5, &[1.5, 4.0]),
        EdgeKind::RunsOn => ("edge", 1.0, &[6.0, 3.0, 1.0, 3.0]),
        EdgeKind::BasedOn => ("edge", 1.0, &[4.0, 2.0]),
        EdgeKind::Overlap => ("warn", 2.0, &[6.0, 4.0]),
        EdgeKind::ReadVsEdit => ("warn", 1.0, &[2.0, 2.0]),
        EdgeKind::CameFrom | EdgeKind::Manages => ("edge", 1.0, &[]),
    }
}

/// An edge kind in words, for an image's alternative text.
fn kind_words(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::CameFrom => "came from",
        EdgeKind::Edits => "edits",
        EdgeKind::Reads => "reads",
        EdgeKind::RunsOn => "runs on",
        EdgeKind::BasedOn => "based on",
        EdgeKind::Overlap => "overlaps",
        EdgeKind::ReadVsEdit => "reads what another edits",
        EdgeKind::Manages => "manages",
    }
}

const AGENT_ROLES: [&str; 6] = [
    "agent-1", "agent-2", "agent-3", "agent-4", "agent-5", "agent-6",
];

impl<'a> Edges<'a> {
    fn new(s: &'a Scene<'a>, env: &'a Env, g: &Geo) -> Self {
        let mut chain = BTreeMap::new();
        for e in s.chain {
            let owner = (e.kind == EdgeKind::Edits)
                .then(|| {
                    s.edges
                        .iter()
                        .find(|c| c.kind == EdgeKind::CameFrom && c.to == e.from)
                        .and_then(|c| s.items.get(&c.from))
                        .filter(|it| matches!(it.kind, Kind::Agent | Kind::Subagent))
                        .map(agent_number)
                })
                .flatten();
            chain.insert(
                (&e.from, &e.to, e.kind),
                owner.map_or(Mark::Accent, Mark::Agent),
            );
        }
        Edges {
            s,
            chain,
            palette: env.palette,
            epoch: env.epoch,
            line: env.line,
            tile: rounded(TILE as f32, &g.scale),
        }
    }

    fn label(&self, id: &ItemId) -> String {
        self.s
            .items
            .get(id)
            .map_or_else(|| id.0.clone(), |it| it.label.clone())
    }

    /// An edge's stroke: (palette role, width, dash) in logical px; on the chain the accent (an edit: its agent's
    /// colour), one px wider.
    fn look(
        &self,
        from: &ItemId,
        to: &ItemId,
        kind: EdgeKind,
    ) -> (&'static str, f32, &'static [f32]) {
        let (role, width, dash) = stroke(kind);
        let mark = self.chain.get(&(from, to, kind)).copied();
        let agent = match mark {
            Some(Mark::Agent(n)) => Some(n),
            _ => self
                .s
                .items
                .get(from)
                .filter(|it| matches!(it.kind, Kind::Agent | Kind::Subagent))
                .map(agent_number),
        };
        let role = match mark {
            Some(Mark::Agent(n)) => AGENT_ROLES[usize::from(n) - 1],
            Some(Mark::Accent) => "accent",
            None if role == "agent" => agent.map_or("edit", |n| AGENT_ROLES[usize::from(n) - 1]),
            None => role,
        };
        (role, width + if mark.is_some() { 1.0 } else { 0.0 }, dash)
    }

    fn on_chain(&self, seg: &crate::layout::Seg) -> bool {
        self.chain.contains_key(&(&seg.from, &seg.to, seg.kind))
    }

    /// The band above layout row I's tiles: (tile index, svg, alt) for each tile a curve or a port crosses.
    fn tiles(&self, index: &Index, i: usize, g: &Geo) -> Vec<(u32, String, String)> {
        let l = self.s.layout;
        let Some(band) = l.bands.iter().find(|b| b.row as usize == i) else {
            return Vec::new();
        };
        // the ports whose target sits in this row: (centre units, parents)
        let ports: Vec<(u32, usize)> = l
            .ports
            .iter()
            .filter(|p| index.first_row.get(&p.target) == Some(&i))
            .filter_map(|p| {
                l.at.get(&p.target)
                    .map(|r| (r.x + r.w / 2, p.parents.len()))
            })
            .collect();
        let w = i64::from(self.tile);
        let edge_px = |u: u32| i64::from(g.margin + g.px(u));
        let chip_w = i64::from(rounded(30.0, &g.scale));
        let seg_in = |s: &crate::layout::Seg, t: i64| {
            let (a, b) = (edge_px(s.x0), edge_px(s.x1));
            a.min(b) < (t + 1) * w + 2 && a.max(b) > t * w - 2
        };
        let port_in = |c: u32, t: i64| {
            let c = edge_px(c);
            c - chip_w / 2 < (t + 1) * w && c + chip_w / 2 > t * w
        };
        let far = band
            .segs
            .iter()
            .flat_map(|s| [edge_px(s.x0), edge_px(s.x1)])
            .chain(ports.iter().map(|(c, _)| edge_px(*c) + chip_w / 2))
            .max()
            .unwrap_or(0);
        let height = g.px(band.height_units);
        let mut out = Vec::new();
        for t in 0..=(far / w) {
            let segs: Vec<&crate::layout::Seg> =
                band.segs.iter().filter(|s| seg_in(s, t)).collect();
            let here: Vec<(u32, usize)> = ports
                .iter()
                .copied()
                .filter(|(c, _)| port_in(*c, t))
                .collect();
            if segs.is_empty() && here.is_empty() {
                continue;
            }
            let mut svg = Svg::new(self.palette, self.tile, height);
            // the chain's curves last: they draw on top
            let (on, off): (Vec<&crate::layout::Seg>, Vec<&crate::layout::Seg>) =
                segs.iter().copied().partition(|s| self.on_chain(s));
            for s in off.iter().chain(on.iter()) {
                let x0 = edge_px(s.x0) - t * w;
                let x1 = edge_px(s.x1) - t * w;
                let h = i64::from(height);
                let d = if s.arc {
                    let c = (0.4 * height as f32).round() as i64;
                    format!("M{x0} {h}C{x0} {c} {x1} {c} {x1} {h}")
                } else {
                    let m = (height as f32 / 2.0).round() as i64;
                    format!("M{x0} 0C{x0} {m} {x1} {m} {x1} {h}")
                };
                let (role, width, dash) = self.look(&s.from, &s.to, s.kind);
                let dash: Vec<f32> = dash.iter().map(|d| len(*d, &g.scale)).collect();
                svg.path_dashed(&d, len(width, &g.scale), role, &dash);
            }
            for (c, n) in &here {
                let cw = chip_w;
                let ch = i64::from(height.min(rounded(12.0, &g.scale)));
                let cx = edge_px(*c) - t * w;
                let h = i64::from(height);
                svg.rect(
                    (cx - cw / 2) as f32,
                    (h - ch) as f32,
                    cw as f32,
                    ch as f32,
                    (ch / 2) as f32,
                    "chip-bg",
                );
                svg.label(
                    cx as f32,
                    (h - (ch as f32 * 0.22).round() as i64) as f32,
                    (ch as f32 * 0.75).round().max(6.0),
                    "chip-fg",
                    &format!("↑ {n}"),
                );
            }
            let words: Vec<String> = segs
                .iter()
                .map(|s| {
                    format!(
                        "{} → {} ({})",
                        self.label(&s.from),
                        self.label(&s.to),
                        kind_words(s.kind)
                    )
                })
                .chain(
                    here.iter()
                        .map(|(_, n)| format!("{n} more arrive by a port")),
                )
                .collect();
            out.push((
                u32::try_from(t).unwrap_or(0),
                svg.finish(),
                format!("Edges: {}", words.join(", ")),
            ));
        }
        out
    }

    /// The lanes of layout row I: (column px, svg, alt), one image per column: the widest stroke's (the chain's,
    /// when one is on it), its words naming every lane there.
    fn lanes(&self, i: usize, g: &Geo) -> Vec<(u32, String, String)> {
        let mut by_x: Vec<(u32, Vec<&crate::layout::Lane>)> = Vec::new();
        for lane in self.s.layout.lanes.iter().filter(|l| l.row as usize == i) {
            match by_x.iter_mut().find(|(x, _)| *x == lane.x) {
                Some((_, v)) => v.push(lane),
                None => by_x.push((lane.x, vec![lane])),
            }
        }
        let (height, _) = self.line;
        by_x.into_iter()
            .map(|(x, at)| {
                let width = |l: &crate::layout::Lane| self.look(&l.from, &l.to, l.kind).1;
                let lane =
                    at.iter().skip(1).fold(
                        at[0],
                        |best, l| if width(l) > width(best) { l } else { best },
                    );
                let (role, w, dash) = self.look(&lane.from, &lane.to, lane.kind);
                let px = rounded(w.max(2.0), &g.scale);
                let mut svg = Svg::new(self.palette, px, height);
                let dash: Vec<f32> = dash.iter().map(|d| len(*d, &g.scale)).collect();
                svg.path_dashed(
                    &format!("M{} 0V{height}", px as f32 / 2.0),
                    len(w, &g.scale),
                    role,
                    &dash,
                );
                let alt = at
                    .iter()
                    .map(|l| {
                        format!(
                            "Edge {} → {} ({})",
                            self.label(&l.from),
                            self.label(&l.to),
                            kind_words(l.kind)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                (
                    (g.margin + g.px(x)).saturating_sub(px / 2),
                    svg.finish(),
                    alt,
                )
            })
            .collect()
    }

    /// Icon NAME at PX, stroked in the palette's chip text colour: its id and its SVG.
    fn icon(&self, name: &str, px: u32) -> Option<(ImageId, String)> {
        let svg = crate::icons::svg(name, self.palette.colour("chip-fg"), px)?;
        Some((self.id(&svg), svg))
    }

    fn id(&self, svg: &str) -> ImageId {
        ImageId::of(svg.as_bytes(), self.epoch)
    }
}

// ---- the strip ---------------------------------------------------------------------------------------------------

/// A chip's icon, logical px.
const ICON_PX: u32 = 16;

/// What a needs-you chip takes besides its text, logical px: its own padding and its key hint.
const CHIP_OVERHEAD: f32 = 64.0;
/// The room a kit chip's own pads take beyond its text, logical px (both sides).
const EXTRA_CHIP_PAD: f32 = 16.0;

/// A gap of PX logical px in B: the kit's pad (exactly its device px), one space on a terminal.
fn gap(b: &mut RowBuilder, kit: &kit::KitEnv, px: u32) {
    if kit.tty {
        b.push(" ", None);
    } else {
        b.pad(
            (f64::from(px) * f64::from(kit.scale) + 0.5).floor() as u32,
            None,
        );
    }
}

/// The needs-you strip (the header line), one row `strip`: a chip with its jump key for each of the first nine
/// entries (`nav::strip_entries`: the cards, the agents that need you with no card, the open huddles), +N for the
/// rest, and the MACHINES' load at the right edge of the view's width.
pub fn strip(
    s: &Scene,
    needs: &[crate::NeedsYou],
    machines: &[Item],
    extra: &[String],
    env: &Env,
    m: &dyn Measure,
    kit: &rodd::kit::KitEnv,
) -> (Row, Vec<(ImageId, String)>) {
    let entries: Vec<String> = crate::nav::strip_entries(needs, s.items)
        .into_iter()
        .map(|e| e.text)
        .collect();
    // a chip: its text and, for a machine, its Lucide icon (a monitor; a laptop for "laptop") before the text
    let sc = scale_of(env.scale);
    let icon_px = rounded(ICON_PX as f32, &sc);
    let chips: Vec<(String, Option<&str>)> = extra
        .iter()
        .map(|c| (format!(" {c} "), None))
        .chain(
            machines
                .iter()
                .filter(|it| it.kind == Kind::Machine)
                .map(|it| {
                    let (used, total) = it.fields.slots.unwrap_or((0, 0));
                    let cost = it
                        .fields
                        .runner
                        .as_ref()
                        .and_then(|r| r.cost.as_ref())
                        .map_or(String::new(), |c| format!(" · cloud {c}"));
                    let icon = if it.label == "laptop" {
                        "laptop"
                    } else {
                        "monitor"
                    };
                    (
                        format!(" {} {used}/{total}{cost} ", short_machine(&it.label)),
                        Some(icon),
                    )
                }),
        )
        .collect();
    let w: f32 = chips
        .iter()
        .map(|(c, i)| {
            fit::width_in(m, Some(CARD_FONT), c) + if i.is_some() { icon_px as f32 } else { 0.0 }
        })
        .sum::<f32>()
        + fit::width_in(m, Some(CARD_FONT), " ") * chips.len().saturating_sub(1) as f32
        // the pace and budget chips are the kit's, with their own pads
        + len(EXTRA_CHIP_PAD, &sc) * extra.len() as f32;
    // the needs-you chips share what the right-hand chips leave, each cut to its share (no chip runs under them): the
    // chip's own padding and its key hint come off the share
    let shown = entries.len().clamp(1, 9);
    let spare = (env.width_px as f32 - w - len(44.0, &sc)) / shown as f32;
    let room = (spare - len(CHIP_OVERHEAD, &sc))
        .max(len(40.0, &sc))
        .round() as u32;
    let mut b = RowBuilder::new("strip");
    for (i, e) in entries.iter().take(9).enumerate() {
        if i > 0 {
            gap(&mut b, kit, 6);
        }
        let full = e.clone();
        let e = fit_px(m, Some(FaceId::KitChipWarnSoft.name()), e, room);
        let start = b.pos();
        // a needs-you chip: the kit's warn chip, then its jump key as the kit's key hint
        kit::expand(
            &mut b,
            kit,
            &Comp::Chip {
                label: e,
                tone: Tone::Warn,
                fill: ChipFill::Soft,
                icon: None,
                state: kit::State::Rest,
                action: None,
            },
        );
        gap(&mut b, kit, 4);
        kit::expand(
            &mut b,
            kit,
            &Comp::KeyHint {
                keys: format!("g{}", i + 1),
                variant: kit::KeyHintVariant::Cap,
                state: kit::State::Rest,
            },
        );
        let end = b.pos();
        b.prop(start, end, "help-echo", Value::String(full));
    }
    if entries.len() > 9 {
        b.push(
            &format!(" +{} ", entries.len() - 9),
            Some(FaceId::WorkNeedsYou.name()),
        );
    }
    // 20 px short of the edge: the window's fringe and its truncation glyph are not drawn on
    b.stop(
        env.width_px
            .saturating_sub(w.ceil() as u32 + len(20.0, &sc) as u32),
    );
    let mut images = BTreeMap::new();
    for (i, (c, icon)) in chips.iter().enumerate() {
        if i > 0 {
            b.push(" ", None);
        }
        let start = b.pos();
        if i < extra.len() {
            // a pace or plan-budget chip: the kit's, warn-toned when the week runs out or the budget is nearing
            let warn = ["runs out", "nearing", "reached"]
                .iter()
                .any(|w| c.contains(w));
            kit::expand(
                &mut b,
                kit,
                &Comp::Chip {
                    label: c.trim().to_owned(),
                    tone: if warn { Tone::Warn } else { Tone::Neutral },
                    fill: ChipFill::Soft,
                    icon: None,
                    state: kit::State::Rest,
                    action: None,
                },
            );
            continue;
        }
        let drawn = icon.and_then(|n| {
            let svg = crate::icons::svg(n, env.palette.colour("chip-fg"), icon_px)?;
            Some((ImageId::of(svg.as_bytes(), env.epoch), svg))
        });
        match drawn {
            Some((id, svg)) => {
                b.push(" ", Some(FaceId::WorkChip.name()));
                b.image(id, "▣");
                images.insert(id, svg);
                b.push(c.trim_start_matches(' '), Some(FaceId::WorkChip.name()));
                // the leading room is the chip's own: the image replaces the first space's width
            }
            None => {
                b.push(c, Some(FaceId::WorkChip.name()));
            }
        }
        let end = b.pos();
        b.face(start, end, FaceId::Chip.name());
    }
    let end = b.pos();
    b.face(0, end, FaceId::WorkCard.name());
    b.height(1, rounded(30.0, &sc));
    (b.finish(), images.into_iter().collect())
}

// ---- the outline -------------------------------------------------------------------------------------------------

/// The outline's rows: a notice when the layout did not fit, then a block per agent in plan order (or one line when
/// none works), each line at most the view's columns wide.
fn outline_rows(s: &Scene, env: &Env, m: &dyn Measure) -> Vec<Row> {
    let cols = (env.width_px / env.cell.0.max(1)).max(if env.tty { 1 } else { 40 }) as usize;
    let fit = |l: &Line| -> String {
        if env.tty {
            fit_tty::fit(&l.text(), cols, env.tty_widths)
        } else {
            fit_px(
                m,
                None,
                &l.text(),
                u32::try_from(cols).unwrap_or(u32::MAX) * env.cell.0.max(1),
            )
        }
    };
    let mut out = Vec::new();
    if !s.layout.fits {
        let mut b = RowBuilder::new("notice");
        b.push(
            "Too many to draw at this width · O back to the map, at a wider tile",
            None,
        );
        out.push(b.finish());
    }
    let ids = outline_ids(s);
    if ids.is_empty() {
        let mut b = RowBuilder::new("outline-none");
        b.push("No agents are working.", None);
        out.push(b.finish());
    }
    for id in ids {
        for (n, l) in outline_block(s, id, cols, env).iter().enumerate() {
            let mut b = RowBuilder::new(format!("outline:{}:{n}", id.0));
            l.push_fitted(&mut b, &fit(l));
            out.push(b.finish());
        }
    }
    out
}

/// The agents the outline shows: by their plan's rank (no plan last), then start order, then id.
fn outline_ids<'a>(s: &Scene<'a>) -> Vec<&'a ItemId> {
    let rank = |it: &Item| {
        it.block
            .as_ref()
            .map_or(u64::MAX, |b| s.items.get(b).map_or(0, |p| p.order))
    };
    let mut v: Vec<&Item> = s
        .items
        .values()
        .filter(|it| it.kind == Kind::Agent)
        .collect();
    v.sort_by(|a, b| (rank(a), a.order, &a.id).cmp(&(rank(b), b.order, &b.id)));
    v.into_iter().map(|it| &it.id).collect()
}

/// The item ID came from: the first came-from edge into it, by id.
fn parent<'a>(s: &Scene<'a>, id: &ItemId) -> Option<&'a ItemId> {
    s.edges
        .iter()
        .filter(|e| e.kind == EdgeKind::CameFrom && e.to == *id)
        .map(|e| &e.from)
        .min()
}

/// ID's why-chain: you: "ask" › spec › plan › task.
fn why(s: &Scene, id: &ItemId) -> String {
    let mut chain = Vec::new();
    let mut cur = parent(s, id);
    for _ in 0..7 {
        let Some(c) = cur else { break };
        if let Some(it) = s.items.get(c) {
            chain.push(if it.kind == Kind::Ask {
                format!("you: \"{}\"", it.label)
            } else {
                it.label.clone()
            });
        }
        cur = parent(s, c);
    }
    chain.reverse();
    if let Some(t) = s.items.get(id).and_then(|it| it.fields.task.clone())
        && !chain.contains(&t)
    {
        chain.push(t);
    }
    chain.join(" › ")
}

/// ID's touches: its branch, machine, edits and reads.
fn touches(s: &Scene, id: &ItemId) -> String {
    let mut out = Vec::new();
    for e in s.edges.iter().filter(|e| e.from == *id) {
        let Some(to) = s.items.get(&e.to) else {
            continue;
        };
        match e.kind {
            EdgeKind::CameFrom if to.kind == Kind::Branch => out.push(to.label.clone()),
            EdgeKind::RunsOn => out.push(format!("{} slot", to.label)),
            _ => {}
        }
    }
    if let Some(it) = s.items.get(id) {
        out.extend(
            it.fields
                .edits
                .map(|(n, p, m)| format!("edits {n} (+{p} −{m})")),
        );
        out.extend(it.fields.reads.map(|r| format!("reads {r}")));
    }
    out.join(" · ")
}

/// Agent ID's outline block: its line, why, touches and conclusion.
fn outline_block(s: &Scene, id: &ItemId, cols: usize, env: &Env) -> Vec<Line> {
    let Some(it) = s.items.get(id) else {
        return Vec::new();
    };
    let f = &it.fields;
    let (d, dface) = dot(it);
    let mut head = Line::default();
    head.push(d, Some(dface)).push(" ", None);
    if let Some(m) = f.model.as_ref().filter(|m| !names_model(&it.label, m)) {
        head.push(format!("{m} · "), None);
    }
    let mut bits = vec![activity(f)];
    bits.extend(f.minutes.map(|m| format!("{m}m")));
    bits.extend(f.spend.clone());
    bits.extend(f.progress.map(|(a, b)| format!("{a}/{b}")));
    head.push(format!("{}  {}", it.label, bits.join(" ")), None);
    if it.warn {
        let flag = match partner(s, id) {
            Some(p) => format!("⚠ shares files with {p}"),
            None => "⚠ overlap".into(),
        };
        let hw = fit_tty::width(&head.text(), env.tty_widths);
        let fw = fit_tty::width(&flag, env.tty_widths);
        if hw + 2 + fw <= cols {
            head.push(" ".repeat(cols - hw - fw), None)
                .push(flag, Some(FaceId::WorkOverlap.name()));
        }
    }
    let mut lines = vec![
        head,
        Line::plain(format!("   why:      {}", why(s, id))),
        Line::plain(format!("   touches:  {}", touches(s, id))),
    ];
    if let Some(c) = &f.conclusion {
        lines.push(Line::plain(format!("   → {c}")));
    }
    lines
}

/// A budget as plain text: "$31/$40", or "$12 · no limit" when no limit counts here; a unit that is no money follows
/// the numbers ("30/50 limit-share").
pub fn meter_text(m: &crate::model::ItemBudget) -> String {
    let money = matches!(m.unit.as_str(), "usd" | "usd-est");
    let sym = if money { "$" } else { "" };
    let n = |v: f64| {
        if v.fract() == 0.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.2}")
        }
    };
    let unit = if money {
        String::new()
    } else {
        format!(" {}", m.unit)
    };
    match m.limit {
        Some(l) => format!("{sym}{}/{sym}{}{unit}", n(m.spent.0), n(l.0)),
        None => format!("{sym}{}{unit} · no limit", n(m.spent.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Fields;
    use crate::{Item, ItemId, Kind, RunnerFact};

    fn machine(state: &str, mac: bool) -> Item {
        // the look the hub sets from its typed state: these two words are the ones the tests use
        let look = match state {
            "sleeping" => crate::RunnerLook::Subtle,
            "unreachable" => crate::RunnerLook::Error,
            _ => crate::RunnerLook::Ready,
        };
        Item {
            id: ItemId("machine:mini".into()),
            kind: Kind::Machine,
            label: "mini".into(),
            live: true,
            block: None,
            parent: None,
            order: 0,
            warn: false,
            needs_you: false,
            shared: false,
            done: false,
            ready: false,
            touched: 0,
            fields: Fields {
                slots: Some((1, 2)),
                runner: Some(RunnerFact {
                    trust: "mine".into(),
                    state: state.into(),
                    look,
                    jobs: 1,
                    icon: "monitor".into(),
                    cost: None,
                    mac,
                }),
                ..Fields::default()
            },
            chips: Vec::new(),
        }
    }

    /// [D] `work-graph/tasks-layer…` (Task 21): a task's card in the graph carries the kit's status dot (its glyph in the state's
    /// kit face) and its word, "not started" for the idle state: colour is never the only sign.
    #[test]
    fn a_task_card_has_the_kits_status_dot_and_its_word() {
        use crate::TaskState;
        for (state, face, word) in [
            (
                TaskState::NotStarted,
                FaceId::KitStatusDotIdle,
                "not started",
            ),
            (TaskState::Running, FaceId::KitStatusDotRunning, "running"),
            (
                TaskState::NeedsYou,
                FaceId::KitStatusDotNeedsYou,
                "needs you",
            ),
            (TaskState::Done, FaceId::KitStatusDotDone, "done"),
        ] {
            let mut it = machine("ready", false);
            it.kind = Kind::Task;
            it.label = "Footer cut off".into();
            it.fields = Fields {
                task_state: Some(state),
                ..Fields::default()
            };
            let l = chip_line(&it);
            assert!(l.text().contains(word), "{word}: {:?}", l.text());
            assert!(
                l.0.iter()
                    .any(|(t, f)| t == state.glyph() && *f == Some(face.name())),
                "{word}: {:?}",
                l.0
            );
        }
    }

    /// [D] A Mac runner's chip: the `macOS` chip in the code face after its name, then its load; a Mac that went quiet
    /// on battery (`sleeping`) has the subtle dot, not the error one. Other machines have no chip.
    #[test]
    fn a_mac_runner_has_the_macos_chip_and_a_sleeping_dot() {
        let l = chip_line(&machine("ready", true));
        assert!(l.text().ends_with(" mini macOS 1/2"), "{:?}", l.text());
        assert!(l.0.contains(&(" macOS".to_string(), Some(FaceId::RunnersOs.name()))));
        assert!(!chip_line(&machine("ready", false)).text().contains("macOS"));
        assert_eq!(
            dot(&machine("sleeping", true)).1,
            FaceId::RunnersSubtle.name()
        );
        assert_eq!(
            dot(&machine("unreachable", true)).1,
            FaceId::RunnersError.name()
        );
    }

    /// [D] UX audit W4: the last step's class is the card's words only while the agent runs; a turn that ended says
    /// the state ("waiting"), never "thinking".
    #[test]
    fn the_activity_is_the_step_only_while_running() {
        let at = |state| Fields {
            state,
            activity: Some("think".into()),
            ..Fields::default()
        };
        assert_eq!(activity(&at(Some(State::Running))), "thinking");
        assert_eq!(activity(&at(None)), "thinking");
        assert_eq!(activity(&at(Some(State::Waiting))), "waiting");
        assert_eq!(activity(&at(Some(State::NeedsYou))), "needs you");
        assert_eq!(activity(&at(Some(State::Review))), "done · ready");
    }
}
