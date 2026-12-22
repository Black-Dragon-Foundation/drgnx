//! The Work map (docs/develop/hub.md, "The Work map"): the hub feeds `vegvisir` from its sources and sends each map
//! view, per (connection, view), its model and rows (`work/map/subscribe`, `work/map/set`, `work/map/close`; the
//! events `view-model` and `view-patch`, to that connection only).
//!
//! [`Coalescer`] is the pure part (design §11.3 step 5): per view, field changes go out at most once per
//! [`FIELDS_EVERY`]; a live arrival takes a free place and fades in, a departure fades out and leaves its place empty,
//! and nothing else moves; the accumulated structure reflows after a quiet second ([`QUIET`]: no change and no map key)
//! unless the reflow would move the selection's chain, which waits for the user; the user's own change relayouts at
//! once. It reads the hub's clock only as the [`CoIn::Now`] it is given. The rest of the file is the shell.

use crate::dispatch::Caller;
use crate::front::Front;
use rodd::fit::Measure;
use rodd::svg::Palette;
use rodd::{ImageId, Row};
use runstav::methods::agents::{SessionStatus, Snapshot};
use runstav::methods::timeline::StepClass;
use runstav::methods::view::{Display, ViewEnv};
use runstav::methods::work::{
    Machine, MapClose, MapDensity, MapFilters, MapRows, MapSet, MapShow, MapSubscribe, MapVersion,
    PresenceMode, Workspace,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use vegvisir::layout::{self, Layout};
use vegvisir::render;
use vegvisir::{
    CardFact, CardKind, Core, Delta, Density, Effect, Event, Filters, GraphFact, ItemId, JobFact,
    Kind, MachineFact, Mode, PresenceEntry, PresenceFact, RefFact, RunnerFact, SessionFact, State,
    StepFact, ViewId, ViewOp, ViewState,
};

/// At most one delta per view this often (ms).
pub const FIELDS_EVERY: u64 = 100;
/// A quiet second: no change and no map key for this long (ms) reflows what accumulated.
pub const QUIET: u64 = 1000;

/// What one view's coalescing is told.
#[derive(Clone, Debug, PartialEq)]
pub enum CoIn {
    /// The hub's clock reads this many ms (a wake it asked for, or before any other input).
    Now(u64),
    /// The map core's delta for the view.
    Delta(Delta),
    /// The user changed the view (a filter, a collapse, the width, shown again).
    User,
    /// A map key (the selection moved).
    Key,
    /// The shell found that the quiet reflow would move the selection's chain: it waits for the user.
    Held,
}

/// What it asks the shell to do.
#[derive(Clone, Debug, PartialEq)]
pub enum CoOut {
    /// Send the gathered delta: its new items take a free place and fade in, its removed ones fade out.
    Send { delta: Delta },
    /// Lay the view out and draw it anew: the user's own change (`user`), or the quiet reflow, which the shell
    /// answers with [`CoIn::Held`] instead when it would move the selection's chain.
    Reflow { user: bool },
    /// Give me [`CoIn::Now`] at this time.
    Wake(u64),
}

/// An agent on the map that works on a task ([`Map::task_agents_of`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskAgent {
    pub task: String,
    pub label: String,
    pub model: Option<String>,
    pub minutes: Option<u64>,
    pub spend: Option<String>,
    pub context: Option<u8>,
}

impl TaskAgent {
    /// Its model and its session, as the Flow names it: the map's label is "MODEL · SESSION" when it has a model;
    /// without one the label is the agent's name and there is no session.
    pub fn names(&self) -> (String, Option<String>) {
        match &self.model {
            Some(m) if *m != self.label => {
                let session = self
                    .label
                    .strip_prefix(m.as_str())
                    .and_then(|r| r.strip_prefix(" · "))
                    .unwrap_or(&self.label);
                (m.clone(), Some(session.to_owned()))
            }
            _ => (self.label.clone(), None),
        }
    }
}

/// One view's coalescing (see the module).
#[derive(Clone, Debug, Default)]
pub struct Coalescer {
    now: u64,
    pending: Option<Delta>,
    /// When the pending delta goes.
    due: Option<u64>,
    /// Structure changed since the last layout.
    reflow: bool,
    /// When the quiet reflow is due.
    quiet: Option<u64>,
    /// The quiet reflow would move the chain: wait for a key or the user.
    held: bool,
}

/// B merged into A: later wins for an item changed and removed.
fn merge(a: &mut Delta, b: Delta) {
    for id in b.changed {
        a.removed.retain(|r| *r != id);
        if !a.changed.contains(&id) {
            a.changed.push(id);
        }
    }
    for id in b.removed {
        a.changed.retain(|c| *c != id);
        if !a.removed.contains(&id) {
            a.removed.push(id);
        }
    }
    a.changed.sort();
    a.removed.sort();
    a.edges |= b.edges;
    a.structural |= b.structural;
    a.needs_you |= b.needs_you;
}

impl Coalescer {
    pub fn step(&mut self, ev: CoIn) -> Vec<CoOut> {
        let mut out = Vec::new();
        match ev {
            CoIn::Now(t) => {
                self.now = self.now.max(t);
                if self.due.is_some_and(|d| d <= self.now)
                    && let Some(delta) = self.pending.take()
                {
                    self.due = None;
                    out.push(CoOut::Send { delta });
                }
                if self.reflow && !self.held && self.quiet.is_some_and(|q| q <= self.now) {
                    self.quiet = None;
                    self.reflow = false;
                    out.push(CoOut::Reflow { user: false });
                }
            }
            CoIn::Delta(d) => {
                if d.structural {
                    self.reflow = true;
                }
                match &mut self.pending {
                    Some(p) => merge(p, d),
                    None => {
                        self.pending = Some(d);
                        let due = self.now + FIELDS_EVERY;
                        self.due = Some(due);
                        out.push(CoOut::Wake(due));
                    }
                }
                self.activity(&mut out);
            }
            CoIn::Key => {
                self.held = false;
                self.activity(&mut out);
            }
            CoIn::User => {
                self.pending = None;
                self.due = None;
                self.reflow = false;
                self.quiet = None;
                self.held = false;
                out.push(CoOut::Reflow { user: true });
            }
            CoIn::Held => {
                self.held = true;
                self.reflow = true;
            }
        }
        out
    }

    /// A change or a key: the quiet second starts again.
    fn activity(&mut self, out: &mut Vec<CoOut>) {
        if self.reflow && !self.held {
            let q = self.now + QUIET;
            self.quiet = Some(q);
            out.push(CoOut::Wake(q));
        }
    }
}

// ---- the shell ----

/// Where a session works, read from its folder's `.git` at first sight: the repository (named by its main tree's
/// folder), the tree the session is in, the branch checked out there.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    repo: String,
    repo_root: PathBuf,
    top: PathBuf,
    /// The session's folder, canonical, and as it was given.
    cwd: PathBuf,
    given: PathBuf,
    branch: Option<String>,
}

/// The place of a session in CWD; none outside git.
fn place_of(given: &Path) -> Option<Place> {
    let cwd = std::fs::canonicalize(given).unwrap_or_else(|_| given.to_path_buf());
    let mut dir = cwd.as_path();
    loop {
        let dot = dir.join(".git");
        let (gitdir, common) = if dot.is_dir() {
            (dot.clone(), dot)
        } else if dot.is_file() {
            // a linked worktree: `gitdir: <main>/.git/worktrees/<name>`, whose `commondir` is the main `.git`
            let text = eitri::fs::read_to_string(&dot).ok()?;
            let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
            let common = eitri::fs::read_to_string(gitdir.join("commondir"))
                .map(|c| gitdir.join(c.trim()))
                .unwrap_or_else(|_| gitdir.clone());
            (gitdir, std::fs::canonicalize(&common).unwrap_or(common))
        } else {
            dir = dir.parent()?;
            continue;
        };
        let repo_root = match common.file_name() {
            Some(n) if n == ".git" => common.parent().unwrap_or(dir).to_path_buf(),
            _ => dir.to_path_buf(),
        };
        let branch = eitri::fs::read_to_string(gitdir.join("HEAD"))
            .ok()
            .and_then(|h| {
                h.trim()
                    .strip_prefix("ref: refs/heads/")
                    .map(str::to_string)
            });
        return Some(Place {
            repo: name_of(&repo_root),
            repo_root,
            top: dir.to_path_buf(),
            cwd: cwd.clone(),
            given: given.to_path_buf(),
            branch,
        });
    }
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| "/".to_string(), |n| n.to_string_lossy().into_owned())
}

/// A file's map key, `REPO/PATH`: inside the session's tree against its repository, else inside one of ROOTS against
/// the root's name; none outside both.
fn file_key(abs: &str, place: Option<&Place>, roots: &[PathBuf]) -> Option<String> {
    let p = Path::new(abs);
    let join = |repo: &str, rel: &Path| format!("{repo}/{}", rel.to_string_lossy());
    if let Some(pl) = place {
        if let Ok(rel) = p.strip_prefix(&pl.top) {
            return Some(join(&pl.repo, rel));
        }
        if let Ok(rel) = p.strip_prefix(&pl.given) {
            let sub = pl.cwd.strip_prefix(&pl.top).unwrap_or(Path::new(""));
            return Some(join(&pl.repo, &sub.join(rel)));
        }
    }
    roots
        .iter()
        .find_map(|r| p.strip_prefix(r).ok().map(|rel| join(&name_of(r), rel)))
}

/// What the map keeps of a session.
struct Sess {
    snap: Snapshot,
    kids: Vec<crate::work::subagents::Child>,
    place: Option<Place>,
    seq: u64,
    state: State,
    since: u64,
    /// The job it started that runs or waits now (`Map::jobs`).
    job: Option<JobFact>,
}

impl Sess {
    /// Whether it works under one of ROOTS.
    fn under(&self, roots: &[PathBuf]) -> bool {
        let given = self.snap.cwd.as_deref().map(PathBuf::from);
        roots.iter().any(|r| {
            given.as_ref().is_some_and(|g| g.starts_with(r))
                || self
                    .place
                    .as_ref()
                    .is_some_and(|p| p.repo_root.starts_with(r) || p.cwd.starts_with(r))
        })
    }

    fn facts(&self) -> Vec<Event> {
        let s = &self.snap;
        let branch = self
            .place
            .as_ref()
            .and_then(|p| p.branch.as_ref().map(|b| format!("{}/{b}", p.repo)));
        let worktree = self
            .place
            .as_ref()
            .map(|p| p.top.to_string_lossy().into_owned());
        let usage = s.usage.as_ref();
        let context = usage
            .and_then(|u| Some((u.used?, u.size?)))
            .filter(|(_, size)| *size > 0.0)
            .map(|(used, size)| (used / size * 100.0).clamp(0.0, 100.0) as u8);
        // the cost is a number, or an object with an `amount` (what the agent's usage update carries)
        let spend = usage
            .and_then(|u| u.cost.as_ref())
            .and_then(crate::budget::cost_amount)
            .map(|c| format!("${c:.2}"));
        let mut out = vec![Event::Session(SessionFact {
            id: s.id.clone(),
            name: s.name.clone().unwrap_or_else(|| s.id.clone()),
            model: s.profile.clone().unwrap_or_default(),
            state: self.state,
            since: self.since,
            age: None,
            seq: self.seq * 1000,
            task: s.task.clone(),
            manager: s.parent.clone(),
            branch,
            worktree,
            base: None,
            machine: self.job.as_ref().and_then(|j| j.runner.clone()),
            slot: None,
            spend,
            context,
            progress: None,
            job: self.job.clone(),
        })];
        // a subagent shares its parent's tree and branch (the core takes them from the parent) and its state
        for (i, k) in self.kids.iter().enumerate() {
            out.push(Event::Session(SessionFact {
                id: format!("{}/{}", s.id, k.parent_tool),
                name: k.name.clone(),
                model: String::new(),
                state: self.state,
                since: self.since,
                age: None,
                seq: self.seq * 1000 + i as u64 + 1,
                task: None,
                slot: None,
                manager: None,
                branch: None,
                worktree: None,
                base: None,
                machine: None,
                spend: None,
                context: None,
                progress: None,
                job: None,
            }));
        }
        out
    }
}

/// A snapshot's state on the map.
pub(crate) fn state_of(s: &Snapshot) -> State {
    if !s.permissions.is_empty() {
        return State::NeedsYou;
    }
    if s.paused == Some(true) {
        return State::Paused;
    }
    match s.status {
        Some(SessionStatus::Starting) | None => State::Queued,
        Some(SessionStatus::Busy) => State::Running,
        Some(SessionStatus::Idle | SessionStatus::Waiting) => State::Waiting,
        Some(SessionStatus::Exited) => State::Finished,
    }
}

/// One workspace's model: the views of every connection that shows it share it.
struct Space {
    roots: Vec<PathBuf>,
    core: Core,
    /// The bus store `work/<workspace id>`: the one owner of the model's version. `feed` is its one writer: it publishes
    /// the model on each change the core reports ([`Core::take_changed`]).
    store: straumr::Volatile,
    /// `REPO/PATH` → the absolute files it stands for (a tree and its linked worktrees) → who is in each now.
    files: BTreeMap<String, BTreeMap<String, Vec<PresenceEntry>>>,
}

/// One view of one connection.
struct View {
    space: String,
    state: ViewState,
    shown: bool,
    selected: Option<ItemId>,
    version: u64,
    layout: Option<Layout>,
    /// The items the view shows.
    sent: BTreeSet<ItemId>,
    co: Coalescer,
    /// The form the user asked for (`work/map/set {outline}`): the outline, the cards, or the outline where they do
    /// not fit.
    outline: render::Outline,
    /// The cards with a new conclusion, and when (the hub's clock).
    marks: NewMarks,
    /// When the wake that takes the oldest mark off fires (ms of the hub's clock), while one is asked.
    new_wake: Option<u64>,
}

/// How long a new conclusion is marked on its card, in ms of the hub's clock.
const NEW_MS: u64 = 4_000;

/// A view's new conclusions: the conclusion each item it shows had when last drawn, and since when one that changed
/// is marked.
#[derive(Default)]
pub(crate) struct NewMarks {
    seen: BTreeMap<ItemId, Option<String>>,
    at: BTreeMap<ItemId, u64>,
    /// A test hub's scene marks these always.
    #[cfg(feature = "test-hooks")]
    pinned: BTreeSet<ItemId>,
}

impl NewMarks {
    /// The view's items' CONCLUSIONS at NOW (ms): an item whose conclusion changed since it was last seen (not one
    /// seen for the first time, nor one that lost its conclusion) is marked; marks older than [`NEW_MS`] leave.  The
    /// ms until the oldest mark leaves, while there is one.
    pub(crate) fn note(
        &mut self,
        conclusions: BTreeMap<ItemId, Option<String>>,
        now: u64,
    ) -> Option<u64> {
        for (id, c) in &conclusions {
            if c.is_some() && self.seen.get(id).is_some_and(|old| old != c) {
                self.at.insert(id.clone(), now);
            }
        }
        self.seen = conclusions;
        self.at
            .retain(|id, t| now < t.saturating_add(NEW_MS) && self.seen.contains_key(id));
        self.at
            .values()
            .map(|t| t.saturating_add(NEW_MS) - now)
            .min()
    }

    /// The items marked now.
    pub(crate) fn ids(&self) -> BTreeSet<ItemId> {
        #[allow(unused_mut)]
        let mut ids: BTreeSet<ItemId> = self.at.keys().cloned().collect();
        #[cfg(feature = "test-hooks")]
        ids.extend(self.pinned.iter().cloned());
        ids
    }
}

/// The form a `work/map/set {outline}` word asks for, or none for a word it does not know.
fn outline_of(word: &str) -> Option<render::Outline> {
    match word {
        "on" => Some(render::Outline::On),
        "off" => Some(render::Outline::Off),
        "auto" => Some(render::Outline::Auto),
        _ => None,
    }
}

/// The `outline` param WORD of `work/map/set` or `work/map/subscribe` (none: not given), refused at the field when it
/// is not a word [`outline_of`] knows.
fn outline_param(word: Option<&str>) -> Result<Option<render::Outline>, Error> {
    word.map(|w| {
        outline_of(w).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidParams,
                format!("outline is on, off or auto, not {w:?}"),
            )
            .with_path("outline")
        })
    })
    .transpose()
}

/// The open (OPEN) or ended huddle ID about CLASH between the sessions PARTICIPANTS, as the map's needs-you card:
/// `huddle: CLASH` (its id when it names no clash), about the two agents.
pub(crate) fn huddle_card(
    id: &str,
    clash: Option<&str>,
    participants: &[String],
    open: bool,
) -> CardFact {
    CardFact {
        id: format!("huddle:{id}"),
        kind: CardKind::Huddle,
        about: participants.iter().map(|p| format!("agent:{p}")).collect(),
        text: format!("huddle: {}", clash.unwrap_or(id)),
        open,
    }
}

#[derive(Default)]
struct Inner {
    spaces: BTreeMap<String, Space>,
    views: BTreeMap<ViewId, View>,
    sessions: BTreeMap<String, Sess>,
    next_seq: u64,
    /// The cards open at the last read (a card gone from the list is settled).
    open_cards: BTreeSet<String>,
    /// The open huddles' cards, by huddle id: a view opened later is seeded with them.
    huddles: BTreeMap<String, CardFact>,
    /// The sessions a test hub's scene seeds (`orch::scene`), each with its minutes in its state: every map opened
    /// shows them.
    #[cfg(feature = "test-hooks")]
    scene: Vec<(Snapshot, u64)>,
    /// The facts a test hub's map scene seeds (`orch::scene::map_events`): every map opened is fed them.
    #[cfg(feature = "test-hooks")]
    scene_graph: Vec<Event>,
    /// The items a test hub's scene shows with a new conclusion (the mark never leaves).
    #[cfg(feature = "test-hooks")]
    scene_new: BTreeSet<ItemId>,
}

/// The hub's Work map (see the module).
#[derive(Default)]
pub struct Map {
    inner: Mutex<Inner>,
    /// Whether any view is open (read on every session snapshot).
    open: AtomicBool,
    /// The chips a test hub's scene puts left of the machines' on the strip (`orch::scene`): the forecast and the cost.
    #[cfg(feature = "test-hooks")]
    strip: Mutex<Vec<String>>,
    /// The front, for a session a step or presence names before its first snapshot reached the map.
    front: OnceLock<Weak<Front>>,
    origin: OnceLock<stund::Instant>,
    /// What Detail reads of the plans' forecasts: the forecast of each plan's newest job, filled in the background (a read of the
    /// job store and the history), so the editor never waits for it.
    forecasts: Mutex<budget_detail::ForecastCache>,
    /// The plans whose forecast was asked for.
    forecast_asked: Mutex<BTreeSet<String>>,
    /// What went out, in order (`model`, `rows`): tests read it.
    #[cfg(test)]
    log: Mutex<Vec<&'static str>>,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    saman::lock(m)
}

fn minute() -> u64 {
    (crate::clock::wall_secs() / 60.0) as u64
}

fn no_view(view: &str) -> Error {
    Error::new(
        ErrorCode::InvalidParams,
        format!("no map view {view:?} on this connection"),
    )
    .with_path("view")
}

fn density(d: MapDensity) -> Density {
    match d {
        MapDensity::Compact => Density::Compact,
        MapDensity::Comfortable => Density::Comfortable,
        MapDensity::Roomy => Density::Roomy,
    }
}

fn mode_of(m: runstav::methods::work::MapMode) -> vegvisir::MapMode {
    match m {
        runstav::methods::work::MapMode::List => vegvisir::MapMode::List,
        runstav::methods::work::MapMode::Graph => vegvisir::MapMode::Graph,
    }
}

fn filters(f: &MapFilters) -> Filters {
    Filters {
        focus: f.focus.clone().map(ItemId),
        overlaps: f.overlaps,
        show: match f.show {
            MapShow::Active => vegvisir::Show::Active,
            MapShow::Completed => vegvisir::Show::Completed,
            MapShow::All => vegvisir::Show::All,
        },
        recent_days: f.recent_days,
    }
}

fn mode(m: PresenceMode) -> Mode {
    match m {
        PresenceMode::Listed => Mode::Listed,
        PresenceMode::Read => Mode::Read,
        // an edit about to land changed nothing yet: the map shows the agent in the file, as a read
        PresenceMode::Pending => Mode::Read,
        PresenceMode::Write => Mode::Write,
        PresenceMode::Edit => Mode::Edit,
    }
}

/// A machine as the map holds it. A runner's load is its jobs over its cores (RUNNER: its fact and its cores).
pub(crate) fn machine_fact(m: &Machine, runner: Option<(&RunnerFact, u32)>) -> MachineFact {
    let (slots, used) = match runner {
        Some((r, cores)) => (cores, r.jobs),
        None => (
            u32::try_from(m.slots.len()).unwrap_or(u32::MAX),
            u32::try_from(m.slots.iter().filter(|s| s.holder.is_some()).count())
                .unwrap_or(u32::MAX),
        ),
    };
    MachineFact {
        name: m.machine.clone(),
        slots,
        used,
        reported: !m.local,
        runner: runner.map(|(r, _)| r.clone()),
    }
}

/// A job row as its session's card and its machine's queue show it; KEYS are the names sent to it.
pub(crate) fn job_fact(row: &runstav::methods::exec::ExecRow, keys: Vec<String>) -> JobFact {
    use runstav::methods::exec::ExecStatus;
    let running = row.status == ExecStatus::Running;
    JobFact {
        id: row.id.clone(),
        name: row.name.clone().unwrap_or_else(|| row.id.clone()),
        runner: row.machine.clone().filter(|_| running),
        state: if running { "running" } else { "waiting" }.into(),
        started: row.started.max(0.0) as u64,
        limit_min: row
            .timebox_s
            .map(|s| u32::try_from(s.div_ceil(60)).unwrap_or(u32::MAX)),
        keys,
        why: row.placed_why.clone().filter(|_| running),
    }
}

/// The items a view laid out by LAYOUT shows: those it places, and those of a collapsed layer (drawn as its count).
fn frame_items(m: &vegvisir::Model, v: &ViewState, l: &Layout) -> Vec<vegvisir::Item> {
    let narrowed = v.filters.focus.is_some() || v.filters.overlaps;
    m.items()
        .into_values()
        .filter(|it| {
            l.at.contains_key(&it.id)
                || (!narrowed
                    && vegvisir::shown(it, &v.filters, m.minute()) != vegvisir::Visibility::Hidden
                    && v.collapsed.contains(&it.kind.layer()))
        })
        .collect()
}

/// The rows of view V (its layout and the items it shows, in the form its user asked for) of model M in one display
/// class: ENV, measured with FONTS; NOW is the wall clock's second (the job chips); NEW the items with a new
/// conclusion.
fn view_rows(
    m: &vegvisir::Model,
    v: &View,
    env: &ViewEnv,
    fonts: &dyn Measure,
    now: u64,
    new: &BTreeSet<ItemId>,
    extra: &[String],
) -> (Vec<Row>, Vec<(ImageId, String)>) {
    let Some(l) = v.layout.as_ref() else {
        return (Vec::new(), Vec::new());
    };
    // List mode: nested rows (plain text until the kit draws them), the strip above
    let list = (v.state.mode == vegvisir::MapMode::List)
        .then(|| vegvisir::list::entries(m, &v.state, m.minute()));
    let items: BTreeMap<ItemId, vegvisir::Item> = v
        .sent
        .iter()
        .filter_map(|id| m.item(id).map(|it| (id.clone(), it)))
        .collect();
    let edges: Vec<vegvisir::Edge> = m
        .edges()
        .into_iter()
        .filter(|e| v.sent.contains(&e.from) && v.sent.contains(&e.to))
        .collect();
    let chain = v
        .selected
        .as_ref()
        .map(|s| m.chain(s).edges)
        .unwrap_or_default();
    let scene = render::Scene {
        items: &items,
        edges: &edges,
        layout: l,
        new,
        chain: &chain,
        outline: v.outline,
        selected: v.selected.as_ref(),
        now,
    };
    let palette = Palette(env.palette.clone());
    let renv = render_env(env, &palette);
    let drawn = render::rows(&scene, &render::Index::of(&scene), &renv, fonts);
    // the strip's load chips: the machines the map does not draw itself (one chip for each, UX audit W3)
    let machines: Vec<vegvisir::Item> = m
        .items()
        .into_values()
        .filter(|it| it.kind == Kind::Machine && !items.contains_key(&it.id))
        .collect();
    let (strip, mut images) = render::strip(
        &scene,
        &m.needs_you(),
        &machines,
        extra,
        &renv,
        fonts,
        &crate::view::kit_env(env),
    );
    let mut rows = vec![strip];
    if let Some(entries) = &list {
        rows.extend(list::rows(m, entries, v.selected.as_ref(), env, fonts));
    } else {
        rows.extend(drawn.rows);
        images.extend(drawn.images);
    }
    (rows, images)
}

/// Machines as the strip and the Schedule show them: label, slots used, slots.
pub type Machines = Vec<(String, u32, u32)>;

/// One row of a connection's List, with what the Schedule reads of its item.
#[derive(Clone, Debug)]
pub struct ListRow {
    pub entry: vegvisir::list::ListEntry,
    pub kind: Option<Kind>,
    /// A done task, or a spec or plan with nothing live and nothing waiting under it.
    pub done: bool,
    /// A spec's or plan's target date.
    pub target: Option<f64>,
    /// Its agent waits on the user, a machine or a job.
    pub waiting: bool,
    /// Its agent's session.
    pub session: Option<String>,
}

/// The renderer's view of ENV: a card line's height and ascent from the `caption` font (else the cell's, 80 % up).
pub(crate) fn render_env<'a>(env: &'a ViewEnv, palette: &'a Palette) -> render::Env<'a> {
    let line = env
        .fonts
        .iter()
        .find(|f| f.0 == "caption")
        .map(|f| (f.4 + f.5, f.4))
        .filter(|(h, _)| *h > 0.0)
        .map_or((env.cell.1, 80), |(h, a)| {
            (
                h.round() as u32,
                ((100.0 * a / h).round() as u32).clamp(1, 100),
            )
        });
    render::Env {
        epoch: env.epoch,
        scale: env.scale,
        tty: env.display == Display::Tty,
        cell: env.cell,
        width_px: env.width_px,
        palette,
        tty_widths: &env.tty_widths,
        line,
        hc: env.hc,
    }
}

/// The drawing width (units) of a rows view: its narrowest GUI class's window, less the labels' margin and the
/// padding (`(px / scale - 96) / 4`); none while no GUI class sent an env (a terminal draws the outline).
fn rows_width(envs: &[ViewEnv]) -> Option<u32> {
    envs.iter()
        .filter(|e| e.display == Display::Gui)
        .map(|e| {
            let px = e.width_px as f32 / if e.scale > 0.0 { e.scale } else { 1.0 };
            ((px - 96.0).max(0.0) / 4.0) as u32
        })
        .min()
}

impl Map {
    /// Detail of every shown map view, drawn again (a forecast arrived).
    fn redraw_details(&self, f: &Front) {
        let g = lock(&self.inner);
        for (key, v) in g.views.iter().filter(|(_, v)| v.shown) {
            if let Some(sp) = g.spaces.get(&v.space) {
                Self::publish_detail(f, sp.core.model(), v, key, None);
            }
        }
    }

    /// Whether any map view is open.
    pub fn open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    fn now_ms(&self) -> u64 {
        let origin = *self.origin.get_or_init(crate::clock::now);
        u64::try_from(crate::clock::now().duration_since(origin).as_millis()).unwrap_or(u64::MAX)
    }

    // ---- the sources ----

    /// A test hub's scene sessions (`orch::scene`): SESSIONS, each with its minutes in its state.
    #[cfg(feature = "test-hooks")]
    pub fn scene(&self, sessions: Vec<(Snapshot, u64)>) {
        lock(&self.inner).scene = sessions;
    }

    /// The strip's forecast and cost chips of a test hub's scene.
    #[cfg(feature = "test-hooks")]
    pub fn scene_strip(&self, chips: Vec<String>) {
        *saman::lock(&self.strip) = chips;
    }

    /// The chips left of the machines' on the strip: one for each weekly meter, then the selected plan's budget (see
    /// [`strip_chips_of`]); a test hub's scene overrides them.
    fn strip_chips(
        &self,
        f: &Front,
        m: &vegvisir::Model,
        selected: Option<&ItemId>,
    ) -> Vec<String> {
        #[cfg(feature = "test-hooks")]
        {
            let scene = saman::lock(&self.strip).clone();
            if !scene.is_empty() {
                return scene;
            }
        }
        let now = crate::clock::wall_secs();
        let paces = f.core.budgets.pace(None, now);
        // the plan: the selected item if it is one, else the plan whose block the selected item sits in
        let plan = selected.and_then(|id| {
            let it = m.item(id)?;
            if it.kind == vegvisir::Kind::Plan {
                Some(it.id)
            } else {
                it.block
            }
        });
        let budget = plan.and_then(|p| {
            let scope: runstav::methods::timeline::BudgetScope =
                serde_json::from_value(json!({"plan": p.as_str()})).ok()?;
            let b = &f.core.budgets;
            let state = b.state(&scope);
            let (unit, spent, limit) = match b.binding(&scope) {
                Some((u, s, l)) => (u, s, Some(l)),
                // no limit anywhere: the spend alone, in the first unit that has any
                None => {
                    let v = b.view(&scope);
                    let l = v.spent.iter().find(|l| l.amount > 0.0)?;
                    (l.unit, l.amount, None)
                }
            };
            Some(PlanBudget {
                unit,
                spent,
                limit,
                state,
            })
        });
        strip_chips_of(&paces, budget.as_ref(), now)
    }

    /// A test hub's scene graph (`orch::scene::map_events`): EVENTS, fed to every map opened.
    #[cfg(feature = "test-hooks")]
    pub fn scene_graph(&self, events: Vec<Event>) {
        lock(&self.inner).scene_graph = events;
    }

    /// The items IDS of a test hub's scene carry the `new` mark on their conclusions, whatever the time.
    #[cfg(feature = "test-hooks")]
    pub fn scene_new(&self, ids: &[&str]) {
        lock(&self.inner).scene_new = ids.iter().map(|i| ItemId((*i).to_owned())).collect();
    }

    /// What a map opening at NOW (the clock's minute) is fed after its sessions: the minute, so a card counts its
    /// minutes at once rather than from the next tick, and on a test hub the scene's sessions.
    fn opening(g: &mut Inner, now: u64) -> Vec<Event> {
        #[cfg(not(feature = "test-hooks"))]
        let _only_when_used_elsewhere = &g;
        #[allow(unused_mut)]
        let mut out = vec![Event::Tick { minute: now }];
        #[cfg(feature = "test-hooks")]
        out.extend(Self::scene_events(g, now));
        out
    }

    /// The scene's sessions noted, each in its state since its minutes before NOW (the clock's minute), as facts for
    /// a map that opens: they work in no workspace's roots, so every map shows them.
    #[cfg(feature = "test-hooks")]
    fn scene_events(g: &mut Inner, now: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for (snap, ago) in g.scene.clone() {
            Self::note_session(g, &snap, &[]);
            let s = g.sessions.get_mut(&snap.id).expect("just noted");
            s.since = now.saturating_sub(ago);
            out.extend(s.facts());
        }
        // the fixture counts minutes on its own clock (its `Tick`): a session began that many minutes before it, and
        // began as many before NOW; the fixture's tick is dropped, the map's own was fed already
        let fixture_now = g.scene_graph.iter().find_map(|e| match e {
            Event::Tick { minute } => Some(*minute),
            _ => None,
        });
        for ev in g.scene_graph.clone() {
            match ev {
                Event::Tick { .. } => {}
                Event::Session(mut s) => {
                    s.since =
                        now.saturating_sub(fixture_now.unwrap_or(s.since).saturating_sub(s.since));
                    out.push(Event::Session(s));
                }
                ev => out.push(ev),
            }
        }
        out
    }

    /// A session changed: the Agents sides shown read the sessions again (a map open or not).
    pub fn agents_changed(self: &Arc<Self>) {
        if let Some(f) = self.front.get().and_then(Weak::upgrade) {
            f.core.views.agents_side_changed(&f);
        }
    }

    /// A session's snapshot and its subagents, from its `agent` emit.
    pub fn session(self: &Arc<Self>, snap: &Snapshot, kids: &[crate::work::subagents::Child]) {
        if !self.open() {
            return;
        }
        let mut g = lock(&self.inner);
        let evs = Self::note_session(&mut g, snap, kids);
        let Some(evs) = evs else { return };
        self.feed_sessions(&mut g, &snap.id, evs);
    }

    /// The map's record of SNAP; the facts to feed when they changed.
    fn note_session(
        g: &mut Inner,
        snap: &Snapshot,
        kids: &[crate::work::subagents::Child],
    ) -> Option<Vec<Event>> {
        let state = state_of(snap);
        let now = minute();
        if !g.sessions.contains_key(&snap.id) {
            g.next_seq += 1;
            let place = snap.cwd.as_deref().and_then(|c| place_of(Path::new(c)));
            g.sessions.insert(
                snap.id.clone(),
                Sess {
                    snap: snap.clone(),
                    kids: Vec::new(),
                    place,
                    seq: g.next_seq,
                    state,
                    since: now,
                    job: None,
                },
            );
        }
        let s = g.sessions.get_mut(&snap.id).expect("just noted");
        if s.state != state {
            s.state = state;
            s.since = now;
        }
        s.snap = snap.clone();
        s.kids = kids.to_vec();
        Some(s.facts())
    }

    /// The sessions of SIDS the map has not seen yet, noted from the hub's table (a step or presence can come before a
    /// session's first snapshot, which waits for the emit's throttle).
    fn ensure(self: &Arc<Self>, sids: &[&str]) {
        let missing: Vec<String> = {
            let g = lock(&self.inner);
            sids.iter()
                .filter(|s| !g.sessions.contains_key(**s))
                .map(|s| (*s).to_string())
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        let Some(front) = self.front.get().and_then(Weak::upgrade) else {
            return;
        };
        let found: Vec<(Snapshot, Vec<crate::work::subagents::Child>)> = missing
            .iter()
            .filter_map(|id| front.core.agents.find(id).ok())
            .map(|s| (s.snapshot(), s.subagents()))
            .collect();
        let mut g = lock(&self.inner);
        for (snap, kids) in found {
            if !g.sessions.contains_key(&snap.id)
                && let Some(evs) = Self::note_session(&mut g, &snap, &kids)
            {
                self.feed_sessions(&mut g, &snap.id, evs);
            }
        }
    }

    /// EVS (session SID's facts) into every workspace it works in.
    fn feed_sessions(self: &Arc<Self>, g: &mut Inner, sid: &str, evs: Vec<Event>) {
        let spaces: Vec<String> = g
            .spaces
            .iter()
            .filter(|(_, sp)| g.sessions.get(sid).is_some_and(|s| s.under(&sp.roots)))
            .map(|(k, _)| k.clone())
            .collect();
        for k in spaces {
            self.feed(g, &k, evs.clone());
        }
    }

    /// Session SID closed timeline step STEP of CLASS, at AT (the hub's seconds).
    pub fn step(self: &Arc<Self>, sid: &str, step: i64, class: &StepClass, at: f64) {
        // the trails read the session's steps again
        if let Some(f) = self.front.get().and_then(Weak::upgrade) {
            f.writer.signals.trail.notify_one();
        }
        if !self.open() {
            return;
        }
        let class = json!(class).as_str().unwrap_or("tool").to_string();
        let ev = Event::Step(StepFact {
            session: sid.to_string(),
            step,
            class,
            minute: (at / 60.0) as u64,
            conclusion: None,
        });
        self.ensure(&[sid]);
        let mut g = lock(&self.inner);
        self.feed_sessions(&mut g, sid, vec![ev]);
    }

    /// Session SID took a step snapshot: its worktree's changed files against its base (`work::edits::changed`) as
    /// the worktree's changed set, keyed `REPO/PATH` through the session's tree.
    pub async fn edited(self: &Arc<Self>, sid: &str) {
        if !self.open() {
            return;
        }
        let Some(front) = self.front.get().and_then(Weak::upgrade) else {
            return;
        };
        let (Some(wt), Ok(Some(changed))) = (
            front.core.agents.worktree(sid),
            crate::work::edits::changed(&front, sid).await,
        ) else {
            return;
        };
        self.ensure(&[sid]);
        let mut g = lock(&self.inner);
        let Some(place) = g.sessions.get(sid).and_then(|s| s.place.clone()) else {
            return;
        };
        let files = changed
            .files
            .iter()
            .filter_map(|c| {
                let abs = wt.join(&c.path);
                file_key(&abs.to_string_lossy(), Some(&place), &[]).map(|k| (k, (c.plus, c.minus)))
            })
            .collect();
        let ev = Event::Changed {
            worktree: place.top.to_string_lossy().into_owned(),
            base: changed.base,
            files,
        };
        self.feed_sessions(&mut g, sid, vec![ev]);
    }

    /// Who is in each of FILES now (absolute paths), from the presence model.
    pub fn presence(self: &Arc<Self>, files: &[(String, Vec<crate::work::presence::Entry>)]) {
        if !self.open() || files.is_empty() {
            return;
        }
        let sids: Vec<&str> = files
            .iter()
            .flat_map(|(_, es)| es.iter().map(|e| e.session.as_str()))
            .collect();
        self.ensure(&sids);
        let mut g = lock(&self.inner);
        let keys: Vec<String> = g.spaces.keys().cloned().collect();
        for k in keys {
            let evs = Self::presence_events(&mut g, &k, files);
            self.feed(&mut g, &k, evs);
        }
    }

    /// The presence facts of FILES for workspace K: each file's key, and who is in it across the files it stands for.
    fn presence_events(
        g: &mut Inner,
        k: &str,
        files: &[(String, Vec<crate::work::presence::Entry>)],
    ) -> Vec<Event> {
        let Inner {
            spaces, sessions, ..
        } = g;
        let Some(sp) = spaces.get_mut(k) else {
            return Vec::new();
        };
        let mut touched = BTreeSet::new();
        for (abs, entries) in files {
            // the file's key comes from the sessions in it (their trees), else from the workspace's roots
            let place = entries
                .iter()
                .find_map(|e| sessions.get(&e.session).and_then(|s| s.place.as_ref()));
            let Some(key) = file_key(abs, place, &sp.roots) else {
                continue;
            };
            let mine: Vec<PresenceEntry> = entries
                .iter()
                .filter(|e| sessions.get(&e.session).is_some_and(|s| s.under(&sp.roots)))
                .map(|e| PresenceEntry {
                    session: e.session.clone(),
                    mode: mode(e.mode),
                    line: e.line,
                })
                .collect();
            let slot = sp.files.entry(key.clone()).or_default();
            if mine.is_empty() {
                slot.remove(abs);
            } else {
                slot.insert(abs.clone(), mine);
            }
            touched.insert(key);
        }
        touched
            .into_iter()
            .map(|key| {
                let entries: Vec<PresenceEntry> = sp
                    .files
                    .get(&key)
                    .map(|m| m.values().flatten().cloned().collect())
                    .unwrap_or_default();
                if entries.is_empty() {
                    sp.files.remove(&key);
                }
                Event::Presence(PresenceFact { file: key, entries })
            })
            .collect()
    }

    /// The machine registry changed.
    pub fn machines(self: &Arc<Self>, facts: Vec<MachineFact>) {
        if !self.open() {
            return;
        }
        let mut g = lock(&self.inner);
        // a test hub's map scene has its own machines (desktop 3/16, laptop 1/2): the hub's registry, which reports
        // later, does not replace them
        #[cfg(feature = "test-hooks")]
        if !g.scene_graph.is_empty() {
            return;
        }
        let keys: Vec<String> = g.spaces.keys().cloned().collect();
        for k in keys {
            self.feed(&mut g, &k, vec![Event::Machines(facts.clone())]);
        }
    }

    /// The jobs the sessions run or wait for, as LOOK finds them (a session's id in, its job out). A session whose
    /// job changed (started, placed, ended) is fed again, so its "runs on" edge follows the job.
    pub fn jobs(self: &Arc<Self>, look: &dyn Fn(&str) -> Option<JobFact>) {
        if !self.open() {
            return;
        }
        let mut g = lock(&self.inner);
        let ids: Vec<String> = g.sessions.keys().cloned().collect();
        for id in ids {
            let job = look(&id);
            let Some(s) = g.sessions.get_mut(&id) else {
                continue;
            };
            if s.job == job {
                continue;
            }
            s.job = job;
            let evs = s.facts();
            self.feed_sessions(&mut g, &id, evs);
        }
    }

    /// Huddle ID about CLASH between the sessions PARTICIPANTS opened or changed (OPEN), or ended: every map's strip
    /// and needs-you list follow it (`huddle_card`).
    pub fn huddle(
        self: &Arc<Self>,
        id: &str,
        clash: Option<&str>,
        participants: &[String],
        open: bool,
    ) {
        let card = huddle_card(id, clash, participants, open);
        let mut g = lock(&self.inner);
        if open {
            g.huddles.insert(id.to_owned(), card.clone());
        } else if g.huddles.remove(id).is_none() {
            return;
        }
        let keys: Vec<String> = g.spaces.keys().cloned().collect();
        for k in keys {
            self.feed(&mut g, &k, vec![Event::Card(card.clone())]);
        }
    }

    /// The store's records read again (asks, specs, plans, tasks, their links, open cards) and each workspace's
    /// "based on" pairs.
    fn store(
        self: &Arc<Self>,
        records: Vec<Event>,
        cards: Vec<Card>,
        refs: BTreeMap<String, Vec<RefFact>>,
    ) {
        let mut g = lock(&self.inner);
        let mut evs = records;
        evs.extend(Self::card_events(&mut g, cards));
        let keys: Vec<String> = g.spaces.keys().cloned().collect();
        for k in keys {
            let mut mine = evs.clone();
            if let Some(r) = refs.get(&k) {
                mine.push(Event::Refs(r.clone()));
            }
            self.feed(&mut g, &k, mine);
        }
    }

    /// Open cards `(id, job, kind, title)` as card facts, each about the agents of its job; those open before and gone
    /// now as settled.
    fn card_events(g: &mut Inner, cards: Vec<Card>) -> Vec<Event> {
        let now: BTreeSet<String> = cards.iter().map(|c| c.0.clone()).collect();
        let mut out: Vec<Event> = cards
            .into_iter()
            .map(|(id, job, kind, title)| {
                let about = g
                    .sessions
                    .values()
                    .filter(|s| s.snap.job.as_deref() == Some(job.as_str()))
                    .map(|s| format!("agent:{}", s.snap.id))
                    .collect();
                Event::Card(CardFact {
                    id,
                    kind: card_kind(&kind),
                    about,
                    text: strip_text(&job, &title),
                    open: true,
                })
            })
            .collect();
        for gone in g.open_cards.difference(&now) {
            out.push(Event::Card(CardFact {
                id: gone.clone(),
                kind: CardKind::Question,
                about: Vec::new(),
                text: String::new(),
                open: false,
            }));
        }
        g.open_cards = now;
        out
    }

    /// The clock's minute.
    fn tick(self: &Arc<Self>) {
        let ev = Event::Tick { minute: minute() };
        let mut g = lock(&self.inner);
        let keys: Vec<String> = g.spaces.keys().cloned().collect();
        for k in keys {
            self.feed(&mut g, &k, vec![ev.clone()]);
        }
    }

    // ---- the core and the views ----

    /// EVS into workspace K's core; each effect to its view.
    fn feed(self: &Arc<Self>, g: &mut Inner, k: &str, evs: Vec<Event>) {
        let mut effects = Vec::new();
        let Some(sp) = g.spaces.get_mut(k) else {
            return;
        };
        for ev in evs {
            effects.extend(sp.core.step(ev));
        }
        // one version for each batch that changed the model: the bus store's, published after the core holds the model
        if sp.core.take_changed() {
            publish_model(sp);
        }
        let now = self.now_ms();
        for e in effects {
            match e {
                Effect::Delta { view, delta } => {
                    self.coalesce(g, &view, Some(CoIn::Delta(delta)), now)
                }
                Effect::Relayout { view } => self.coalesce(g, &view, Some(CoIn::User), now),
            }
        }
    }

    /// One input to VIEW's coalescing, after the clock's reading; what it asks is done.
    fn coalesce(self: &Arc<Self>, g: &mut Inner, key: &ViewId, input: Option<CoIn>, now: u64) {
        let Some(v) = g.views.get_mut(key) else {
            return;
        };
        let mut outs = v.co.step(CoIn::Now(now));
        if let Some(i) = input {
            outs.extend(v.co.step(i));
        }
        self.outs(g, key, outs, now);
    }

    fn outs(self: &Arc<Self>, g: &mut Inner, key: &ViewId, outs: Vec<CoOut>, now: u64) {
        for o in outs {
            match o {
                CoOut::Wake(at) => self.wake(key.clone(), at.saturating_sub(now)),
                CoOut::Send { delta } => self.send_delta(g, key, delta),
                CoOut::Reflow { user: false } if self.chain_moves(g, key) => {
                    let more = g
                        .views
                        .get_mut(key)
                        .map(|v| v.co.step(CoIn::Held))
                        .unwrap_or_default();
                    self.outs(g, key, more, now);
                }
                CoOut::Reflow { .. } => self.send_full(g, key),
            }
        }
    }

    /// Give VIEW's coalescing the clock's reading in MS.
    fn wake(self: &Arc<Self>, key: ViewId, ms: u64) {
        let me = self.clone();
        crate::clock::spawn("map:wake", async move {
            crate::clock::sleep(Duration::from_millis(ms)).await;
            let mut g = lock(&me.inner);
            let now = me.now_ms();
            me.coalesce(&mut g, &key, None, now);
        });
    }

    /// Whether laying VIEW out again would move an item of its selection's chain.
    fn chain_moves(&self, g: &Inner, key: &ViewId) -> bool {
        let Some(v) = g.views.get(key) else {
            return false;
        };
        let (Some(sel), Some(prev), Some(sp)) = (&v.selected, &v.layout, g.spaces.get(&v.space))
        else {
            return false;
        };
        let m = sp.core.model();
        let chain = m.chain(sel);
        let next = layout::layout(m, &v.state, Some(prev));
        std::iter::once(sel)
            .chain(&chain.up)
            .chain(&chain.down)
            .any(|id| prev.at.get(id) != next.at.get(id))
    }

    /// The gathered DELTA to VIEW: arrivals at free places, departures leaving theirs empty, nothing else moved.
    fn send_delta(&self, g: &mut Inner, key: &ViewId, delta: Delta) {
        let Inner { spaces, views, .. } = g;
        let Some(v) = views.get_mut(key) else {
            return;
        };
        let (Some(sp), Some(prev)) = (spaces.get(&v.space), v.layout.as_ref()) else {
            return;
        };
        if !v.shown {
            return;
        }
        let m = sp.core.model();
        let narrowed = v.state.filters.focus.is_some() || v.state.filters.overlaps;
        let mut shows = false;
        let mut new = Vec::new();
        for id in &delta.changed {
            let Some(it) = m.item(id) else { continue };
            let visible = vegvisir::shown(&it, &v.state.filters, m.minute())
                != vegvisir::Visibility::Hidden
                && (it.kind != Kind::File || it.shared);
            if v.sent.contains(id) || (!narrowed && visible) {
                if !v.sent.contains(id) {
                    new.push(id.clone());
                }
                shows = true;
            }
        }
        let gone: Vec<ItemId> = delta
            .removed
            .iter()
            .filter(|id| v.sent.contains(*id))
            .cloned()
            .collect();
        if !shows && gone.is_empty() && !delta.edges && !delta.needs_you {
            return;
        }
        let next = layout::place_live(&v.state, prev, &new, &gone);
        v.sent.extend(new);
        for id in &gone {
            v.sent.remove(id);
        }
        v.layout = Some(next);
        v.version += 1;
        self.publish(sp, v, key);
    }

    /// VIEW laid out again and drawn anew.
    fn send_full(&self, g: &mut Inner, key: &ViewId) {
        let Inner { spaces, views, .. } = g;
        let Some(v) = views.get_mut(key) else {
            return;
        };
        let Some(sp) = spaces.get(&v.space) else {
            return;
        };
        if !v.shown {
            return;
        }
        Self::relayout(sp.core.model(), v);
        self.publish(sp, v, key);
    }

    /// Rows view V (KEY) of space SP: first its model (`view-model`, what changed since its editor's replica was last
    /// sent one), then to each display class its editor sent an env for the rows built in that class and the patch
    /// from what it holds (`view::Views::publish_built`), naming the model's version.
    /// A conclusion that changed since V was last drawn marks its card new for [`NEW_MS`]; one wake of the hub's
    /// clock draws the view again when the oldest mark leaves.
    fn publish(&self, sp: &Space, v: &mut View, key: &ViewId) {
        if !v.shown {
            return;
        }
        let m = sp.core.model();
        let conclusions = v
            .sent
            .iter()
            .filter_map(|id| {
                m.item(id)
                    .map(|it| (id.clone(), it.fields.conclusion.clone()))
            })
            .collect();
        let at = self.now_ms();
        let wake = v.marks.note(conclusions, at);
        let new = v.marks.ids();
        let doc = v
            .layout
            .as_ref()
            .map(|l| model::doc(m, l, &v.sent, &v.state));
        #[cfg(test)]
        {
            let mut log = saman::lock(&self.log);
            if doc.is_some() {
                log.push("model");
            }
            log.push("rows");
        }
        let Some(f) = self.front.get().and_then(Weak::upgrade) else {
            return;
        };
        if let Some(doc) = doc {
            f.core.views.publish_model(&f, key.conn, &key.view, doc);
        }
        // the job chips' elapsed time: whole seconds of the wall clock
        let now = crate::clock::wall_secs() as u64;
        let extra = self.strip_chips(&f, m, v.selected.as_ref());
        for class in f.core.views.classes(key.conn, &key.view) {
            let k3 = (key.conn, key.view.clone(), class);
            f.core.views.publish_built(&f, &k3, |env, fonts| {
                view_rows(m, v, env, fonts, now, &new, &extra)
            });
        }
        Self::publish_detail(&f, m, v, key, None);
        if let Some(ms) = wake
            && v.new_wake.is_none_or(|w| w > at.saturating_add(ms))
        {
            v.new_wake = Some(at.saturating_add(ms));
            f.core.map.new_wake(key.clone(), ms);
        }
    }

    /// In MS, draw rows view KEY again: its oldest new mark has left.
    fn new_wake(self: &Arc<Self>, key: ViewId, ms: u64) {
        let me = self.clone();
        crate::clock::spawn("map:new", async move {
            crate::clock::sleep(Duration::from_millis(ms)).await;
            let mut g = lock(&me.inner);
            let Inner { spaces, views, .. } = &mut *g;
            if let Some(v) = views.get_mut(&key)
                && let Some(sp) = spaces.get(&v.space)
            {
                v.new_wake = None;
                me.publish(sp, v, &key);
            }
        });
    }

    /// The Detail panel beside rows view V (KEY): its rows for V's selection, to each class its editor sent an env
    /// for (CLASS: only that one). Nothing while no editor shows it.
    fn publish_detail(f: &Front, m: &vegvisir::Model, v: &View, key: &ViewId, class: Option<&str>) {
        let view = detail::view_of(&key.view);
        let now = crate::clock::wall_secs() as u64;
        // every budget the selected item's scope names, and what it counts toward (`budget/get` along the chain)
        let facts = detail_facts(f, v.selected.as_ref());
        let lines = match v.selected.as_ref().filter(|s| m.item(s).is_some()) {
            Some(sel) => detail::lines_with_facts(m, Some(sel), now, facts.as_ref()),
            None => detail::lines_or_default(m, v.selected.as_ref(), now),
        };
        for c in f.core.views.classes(key.conn, &view) {
            if class.is_some_and(|only| only != c) {
                continue;
            }
            let k3 = (key.conn, view.clone(), c);
            f.core.views.publish_built(f, &k3, |env, fonts| {
                (
                    detail::rows(&lines, &env.kit(), env.width_px, fonts),
                    Vec::new(),
                )
            });
        }
    }

    /// The sessions whose Timeline lanes the selection of connection CONN's shown rows map views lights: the agents
    /// and subagents on its chain, the selection's own included (a subagent stands for its session).
    /// The agents on map view VIEW of connection CONN that work on a tracker task: (the task's id `task:ID`, the agent's
    /// item id, its label), by start order. The Board puts each on its task's card (`work::trail::board`).
    pub fn agents_of(&self, conn: u64, view: &str) -> Vec<(String, String, String)> {
        let g = lock(&self.inner);
        let key = ViewId {
            conn,
            view: view.to_owned(),
        };
        let Some(sp) = g.views.get(&key).and_then(|v| g.spaces.get(&v.space)) else {
            return Vec::new();
        };
        let mut agents: Vec<vegvisir::model::Item> = sp
            .core
            .model()
            .items()
            .into_values()
            .filter(|it| it.kind == Kind::Agent && it.fields.task_id.is_some())
            .collect();
        agents.sort_by_key(|it| it.order);
        agents
            .into_iter()
            .map(|it| (it.fields.task_id.unwrap_or_default(), it.id.0, it.label))
            .collect()
    }

    /// The agents of connection CONN's map VIEW that work on a task, with what the map knows of each: its task's id,
    /// label, model, minutes in its state, spend and context (the Flow's detail head).
    pub fn task_agents_of(&self, conn: u64, view: &str) -> Vec<TaskAgent> {
        Self::task_agents_in(&lock(&self.inner), conn, view)
    }

    /// [`Map::task_agents_of`] in G.  An agent's task is its card's, else its session's own: a plan run's tasks are
    /// the job's, which no plan on the map holds.
    fn task_agents_in(g: &Inner, conn: u64, view: &str) -> Vec<TaskAgent> {
        let key = ViewId {
            conn,
            view: view.to_owned(),
        };
        let Some(sp) = g.views.get(&key).and_then(|v| g.spaces.get(&v.space)) else {
            return Vec::new();
        };
        let mut agents: Vec<(vegvisir::model::Item, String)> = sp
            .core
            .model()
            .items()
            .into_values()
            .filter(|it| it.kind == Kind::Agent)
            .filter_map(|it| {
                let task = it.fields.task_id.clone().or_else(|| {
                    let sid = it.id.0.strip_prefix("agent:")?;
                    g.sessions.get(sid)?.snap.task.clone()
                })?;
                Some((it, task))
            })
            .collect();
        agents.sort_by_key(|(it, _)| it.order);
        agents
            .into_iter()
            .map(|(it, task)| TaskAgent {
                task,
                label: it.label,
                model: it.fields.model,
                minutes: it.fields.minutes,
                spend: it.fields.spend,
                context: it.fields.context,
            })
            .collect()
    }

    /// The machines of connection CONN's map VIEW and their load: (label, slots used, slots), in the map's order.
    pub fn machines_of(&self, conn: u64, view: &str) -> Vec<(String, u32, u32)> {
        let g = lock(&self.inner);
        let key = ViewId {
            conn,
            view: view.to_owned(),
        };
        let Some(sp) = g.views.get(&key).and_then(|v| g.spaces.get(&v.space)) else {
            return Vec::new();
        };
        let mut machines: Vec<vegvisir::model::Item> = sp
            .core
            .model()
            .items()
            .into_values()
            .filter(|it| it.kind == Kind::Machine)
            .collect();
        machines.sort_by_key(|it| it.order);
        machines
            .into_iter()
            .map(|it| {
                let (used, total) = it.fields.slots.unwrap_or((0, 0));
                (it.label, used, total)
            })
            .collect()
    }

    /// The List of connection CONN's map view (a shown one first, else any): its entries in order, each with what the
    /// Schedule reads of its item, and the machines (label, slots used, slots); none when CONN has no map view.
    pub fn list_of(&self, conn: u64) -> Option<(Vec<ListRow>, Machines)> {
        let g = lock(&self.inner);
        let (_, v) = g
            .views
            .iter()
            .filter(|(k, _)| k.conn == conn)
            .max_by_key(|(_, v)| v.shown)?;
        let m = g.spaces.get(&v.space)?.core.model();
        let rows = vegvisir::list::entries(m, &v.state, m.minute())
            .into_iter()
            .map(|entry| {
                let it = m.item(&entry.item);
                let agent = entry.agent.as_ref().and_then(|a| m.item(a));
                ListRow {
                    kind: it.as_ref().map(|i| i.kind),
                    done: it.as_ref().is_some_and(|i| i.done),
                    target: it.as_ref().and_then(|i| i.fields.target_at).map(|t| t.0),
                    waiting: agent.as_ref().is_some_and(|a| {
                        a.needs_you
                            || matches!(
                                a.fields.state,
                                Some(State::Waiting | State::NeedsYou | State::Queued)
                            )
                    }),
                    session: entry
                        .agent
                        .as_ref()
                        .and_then(|a| a.0.strip_prefix("agent:"))
                        .map(str::to_owned),
                    entry,
                }
            })
            .collect();
        let mut machines: Vec<vegvisir::model::Item> = m
            .items()
            .into_values()
            .filter(|it| it.kind == Kind::Machine)
            .collect();
        machines.sort_by_key(|it| it.order);
        let machines = machines
            .into_iter()
            .map(|it| {
                let (used, total) = it.fields.slots.unwrap_or((0, 0));
                (it.label, used, total)
            })
            .collect();
        Some((rows, machines))
    }

    pub fn near(&self, conn: u64) -> Vec<String> {
        Self::near_in(&lock(&self.inner), conn)
    }

    fn near_in(g: &Inner, conn: u64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, v) in g.views.iter().filter(|(k, v)| k.conn == conn && v.shown) {
            let (Some(sel), Some(sp)) = (v.selected.as_ref(), g.spaces.get(&v.space)) else {
                continue;
            };
            let m = sp.core.model();
            let c = m.chain(sel);
            for id in std::iter::once(sel).chain(&c.up).chain(&c.down) {
                let agent = m
                    .item(id)
                    .is_some_and(|it| matches!(it.kind, Kind::Agent | Kind::Subagent));
                let sid =
                    id.0.strip_prefix("agent:")
                        .and_then(|r| r.split('/').next());
                if let Some(sid) = sid.filter(|_| agent)
                    && !out.iter().any(|s| s == sid)
                {
                    out.push(sid.to_owned());
                }
            }
        }
        out
    }

    /// An env of (connection, view, class) K3 arrived: a rows map view of that name lays out again at its classes'
    /// width when it changed (as the user's own change, at once), else draws again for it.
    pub fn view_env(self: &Arc<Self>, f: &Front, k3: &crate::view::Key) {
        if let Some(map_view) = detail::map_of(&k3.1) {
            // a Detail panel's class: its rows for the map's selection now
            let key = ViewId {
                conn: k3.0,
                view: map_view.to_owned(),
            };
            let g = lock(&self.inner);
            if let Some(v) = g.views.get(&key).filter(|v| v.shown)
                && let Some(sp) = g.spaces.get(&v.space)
            {
                Self::publish_detail(f, sp.core.model(), v, &key, Some(&k3.2));
            }
            return;
        }
        let key = ViewId {
            conn: k3.0,
            view: k3.1.clone(),
        };
        let width = rows_width(&f.core.views.envs(k3.0, &k3.1));
        let mut g = lock(&self.inner);
        let Some(v) = g.views.get_mut(&key) else {
            return;
        };
        match width.filter(|w| *w != v.state.width_units) {
            Some(w) => {
                v.state.width_units = w;
                let (space, state) = (v.space.clone(), v.state.clone());
                if let Some(sp) = g.spaces.get_mut(&space) {
                    sp.core.step(Event::View(ViewOp::Set {
                        view: key.clone(),
                        state,
                    }));
                }
                let now = self.now_ms();
                self.coalesce(&mut g, &key, Some(CoIn::User), now);
            }
            None => {
                let Inner { spaces, views, .. } = &mut *g;
                if let Some(v) = views.get_mut(&key)
                    && let Some(sp) = spaces.get(&v.space)
                {
                    self.publish(sp, v, &key);
                }
            }
        }
    }

    /// V laid out again from model M: its next version (V's layout, items shown and version follow it).
    fn relayout(m: &vegvisir::Model, v: &mut View) {
        let l = layout::layout(m, &v.state, v.layout.as_ref());
        v.sent = frame_items(m, &v.state, &l)
            .into_iter()
            .map(|it| it.id)
            .collect();
        v.version += 1;
        v.layout = Some(l);
    }

    /// Connection CONN is gone: its views with it.
    /// The chain (spec, plan, task) the task TASK works under, outermost first, as `(kind, id, title)`, from the first
    /// workspace whose model holds it; empty when none does (the conversation header's chain row).
    pub fn breadcrumb(&self, task: &str) -> Vec<(String, String, String)> {
        let id = ItemId(format!("task:{task}"));
        lock(&self.inner)
            .spaces
            .values()
            .map(|sp| sp.core.model().breadcrumb(&id))
            .find(|c| !c.is_empty())
            .unwrap_or_default()
    }

    pub fn gone(&self, conn: u64) {
        let mut g = lock(&self.inner);
        let keys: Vec<ViewId> = g.views.keys().filter(|k| k.conn == conn).cloned().collect();
        for k in keys {
            Self::close_view(&mut g, &k);
        }
        self.open.store(!g.spaces.is_empty(), Ordering::Relaxed);
    }

    fn close_view(g: &mut Inner, key: &ViewId) -> bool {
        let Some(v) = g.views.remove(key) else {
            return false;
        };
        if let Some(sp) = g.spaces.get_mut(&v.space) {
            sp.core
                .step(Event::View(ViewOp::Close { view: key.clone() }));
        }
        // the workspace's model stays: it is the bus store `work/<id>`, which `work/map` and the editor's layout read
        // whether or not a view shows it
        true
    }
}

/// `work/map/subscribe`: VIEW of CALLER's connection opens (again) on its workspace: its model (a reset), then its rows
/// to each class it has an env for (the first patch of each a reset); the answer is the hub's id and its version.
pub async fn subscribe(f: &Front, c: &Caller, p: MapSubscribe) -> Result<MapRows, Error> {
    // the form the user asked for, kept by the editor across subscriptions
    let outline = outline_param(p.outline.as_deref())?.unwrap_or(render::Outline::Auto);
    let map = &f.core.map;
    let key = ViewId {
        conn: c.conn_id,
        view: p.view.clone(),
    };
    seed_space(f, &p.workspace, Some(&key)).await;
    // the view's width is its GUI classes' (`view/env`), the given one until they sent one
    let width = rows_width(&f.core.views.envs(c.conn_id, &p.view)).unwrap_or(p.width_units);
    let state = ViewState {
        width_units: width,
        density: density(p.density),
        filters: filters(&p.filters),
        collapsed: p.collapsed.iter().copied().collect(),
        mode: mode_of(p.mode),
        ..ViewState::default()
    };
    let mut g = lock(&map.inner);
    let ws = p.workspace.id.clone();
    #[cfg(feature = "test-hooks")]
    let pinned = g.scene_new.clone();
    let sp = g.spaces.get_mut(&ws).expect("the view's workspace");
    sp.core.step(Event::View(ViewOp::Open {
        view: key.clone(),
        state: state.clone(),
        shown: true,
    }));
    let mut v = View {
        space: ws,
        state,
        shown: true,
        selected: p.selected.map(ItemId),
        version: 0,
        layout: None,
        sent: BTreeSet::new(),
        co: Coalescer::default(),
        outline,
        marks: NewMarks {
            #[cfg(feature = "test-hooks")]
            pinned,
            ..NewMarks::default()
        },
        new_wake: None,
    };
    Map::relayout(sp.core.model(), &mut v);
    f.core.views.model_restart(c.conn_id, &p.view);
    map.publish(sp, &mut v, &key);
    let version = v.version;
    g.views.insert(key, v);
    Ok(MapRows {
        hub: f.core.views.hub(),
        version,
    })
}

/// One more version of SP's bus store: the model as it is now, published after the core holds it (the one place that
/// publishes it, called by [`Map::feed`] on each change the core reports).
fn publish_model(sp: &Space) {
    sp.store.transition(straumr::Delta::Map {
        model: sp.core.model().wire(),
    });
}

/// `work/map`: the model of WORKSPACE and its version, as the bus store `work/<id>` has them. The workspace's model is
/// made (seeded from the hub's sources) on its first ask and kept. The version and the model are read under the map's
/// lock, where `feed` changes the one and publishes the other, so they always belong together.
pub async fn model(
    f: &Front,
    _: &Caller,
    p: runstav::methods::work::MapParams,
) -> Result<runstav::methods::work::MapModel, Error> {
    seed_space(f, &p.workspace, None).await;
    let g = lock(&f.core.map.inner);
    let sp = g.spaces.get(&p.workspace.id).expect("the asked workspace");
    let version = sp.store.cursor().version;
    let model = sp.core.model().wire();
    Ok(runstav::methods::work::MapModel { version, model })
}

/// The workspace WORKSPACE's space is there and holds the hub's sources as facts: made on the first call (with its bus
/// store `work/<id>`), and every call feeds the sources again (a fact that did not change changes no version). CLOSE:
/// a view of the same key ends first (a view opens again).
async fn seed_space(f: &Front, workspace: &Workspace, close: Option<&ViewId>) {
    let map = &f.core.map;
    let roots: Vec<PathBuf> = workspace
        .roots
        .iter()
        .flat_map(|r| {
            let canon = std::fs::canonicalize(r).ok().filter(|c| c != r);
            std::iter::once(r.clone()).chain(canon)
        })
        .collect();
    // the seed: the store's records and refs, the machines, the sessions and who is in which file now
    let (mut records, cards) = read_store(f).await;
    records.extend(budget_events(f, &records));
    let refs = refs_of(f, workspace).await;
    let machines = crate::work::machines::facts_now(f);
    let sessions: Vec<(Snapshot, Vec<crate::work::subagents::Child>)> = f
        .core
        .agents
        .live_sessions()
        .iter()
        .map(|s| (s.snapshot(), s.subagents()))
        .collect();
    let files = f.core.presence.all_now();
    let mut g = lock(&map.inner);
    map.open.store(true, Ordering::Relaxed);
    if let Some(key) = close {
        Map::close_view(&mut g, key);
    }
    let ws = workspace.id.clone();
    let sp = g.spaces.entry(ws.clone()).or_insert_with(|| Space {
        roots: Vec::new(),
        core: Core::new(),
        store: straumr::Volatile::new(
            f.bus.bus(),
            &format!("work/{ws}"),
            urdr::new_instance(),
        ),
        files: BTreeMap::new(),
    });
    sp.roots = roots;
    let mut seed = records;
    seed.extend(Map::card_events(&mut g, cards));
    seed.extend(g.huddles.values().cloned().map(Event::Card));
    seed.push(Event::Refs(refs));
    seed.push(Event::Machines(machines));
    for (snap, kids) in &sessions {
        if let Some(evs) = Map::note_session(&mut g, snap, kids)
            && g.sessions[&snap.id].under(&g.spaces[&ws].roots)
        {
            seed.extend(evs);
        }
    }
    seed.extend(Map::opening(&mut g, minute()));
    seed.extend(Map::presence_events(&mut g, &ws, &files));
    map.feed(&mut g, &ws, seed);
}

/// `work/target/set`: the target date of a spec or plan, written into its data through the writer (the map reads the
/// store again after the write); null removes it.  False when no such live entity.
pub async fn target_set(
    f: &Front,
    _: &Caller,
    p: runstav::methods::work::TargetSetParams,
) -> Result<bool, Error> {
    let id = p.item.as_str().to_owned();
    let at = p.target_at;
    f.writer
        .db
        .write(
            urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "work/target"),
            move |tx| {
                let Some(e) =
                    urdr::graph::entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none())
                else {
                    return Ok(false);
                };
                urdr::graph::entity::update(
                    tx,
                    e.n,
                    None,
                    urdr::graph::entity::Changes {
                        data_patch: Some(serde_json::json!({ "target_at": at })),
                        ..Default::default()
                    },
                )?;
                Ok(true)
            },
        )
        .await
        .map_err(|e| Error::new(ErrorCode::Internal, format!("work/target/set: {e}")))
}

/// `work/map/set`: VIEW changes; the user's own change relayouts at once (drawn anew); the answer is the view's
/// version after it.
pub fn set(f: &Front, c: &Caller, p: MapSet) -> Result<MapVersion, Error> {
    let map = &f.core.map;
    let key = ViewId {
        conn: c.conn_id,
        view: p.view.clone(),
    };
    let mut g = lock(&map.inner);
    let Some(v) = g.views.get_mut(&key) else {
        return Err(no_view(&p.view));
    };
    let mut state = v.state.clone();
    if let Some(fl) = &p.filters {
        state.filters = filters(fl);
    }
    if let Some(cl) = &p.collapsed {
        state.collapsed = cl.iter().copied().collect();
    }
    if let Some(w) = p.width_units {
        state.width_units = w;
    }
    if let Some(d) = p.density {
        state.density = density(d);
    }
    if let Some(md) = p.mode {
        state.mode = mode_of(md);
    }
    let selected = p.selected.clone().map(ItemId);
    if selected.is_some() {
        v.selected = selected;
    }
    if p.clear {
        v.selected = None;
    }
    // the form the user asked for draws at once, laid out as it is
    let mut reform = false;
    if let Some(o) = outline_param(p.outline.as_deref())? {
        reform = o != v.outline;
        v.outline = o;
    }
    let moved = p.selected.is_some() || p.clear;
    let space = v.space.clone();
    let mut ops = Vec::new();
    if state != v.state {
        v.state = state.clone();
        ops.push(ViewOp::Set {
            view: key.clone(),
            state,
        });
    }
    if let Some(shown) = p.shown
        && shown != v.shown
    {
        v.shown = shown;
        // a hidden view drops what it gathered; shown again, it is drawn anew (and its model a reset)
        v.co = Coalescer::default();
        if !shown {
            f.core.views.model_hidden(c.conn_id, &p.view);
        }
        ops.push(ViewOp::Shown {
            view: key.clone(),
            shown,
        });
    }
    let now = map.now_ms();
    let f_map = map.clone();
    let mut effects = Vec::new();
    if let Some(sp) = g.spaces.get_mut(&space) {
        for op in ops {
            effects.extend(sp.core.step(Event::View(op)));
        }
    }
    // one relayout for the user's change, however many parts it had
    let mut relayout = false;
    for e in effects {
        match e {
            Effect::Relayout { view } if view == key => relayout = true,
            Effect::Delta { view, delta } => {
                f_map.coalesce(&mut g, &view, Some(CoIn::Delta(delta)), now)
            }
            Effect::Relayout { view } => f_map.coalesce(&mut g, &view, Some(CoIn::User), now),
        }
    }
    if relayout {
        f_map.coalesce(&mut g, &key, Some(CoIn::User), now);
    } else if moved || reform {
        if moved {
            f_map.coalesce(&mut g, &key, Some(CoIn::Key), now);
        }
        // the view draws its new chain's edges (the tiles and lanes on it), or its new form
        let Inner { spaces, views, .. } = &mut *g;
        if let Some(v) = views.get_mut(&key)
            && let Some(sp) = spaces.get(&v.space)
        {
            f_map.publish(sp, v, &key);
        }
    }
    if moved {
        // the Timelines of this connection light the lanes the new selection reaches
        f.core.trails.map_moved(c.conn_id);
    }
    Ok(MapVersion {
        version: g.views.get(&key).map_or(0, |v| v.version),
    })
}

/// `work/map/close`: VIEW of CALLER's connection ends.
pub fn close(f: &Front, c: &Caller, p: MapClose) -> Result<bool, Error> {
    let map = &f.core.map;
    let mut g = lock(&map.inner);
    let closed = Map::close_view(
        &mut g,
        &ViewId {
            conn: c.conn_id,
            view: p.view,
        },
    );
    map.open.store(!g.spaces.is_empty(), Ordering::Relaxed);
    Ok(closed)
}

/// A card's kind on the map.
fn card_kind(k: &str) -> CardKind {
    match k {
        "permission" => CardKind::Permission,
        "push" | "tag" => CardKind::Push,
        "review" | "rate" | "sign-off" | "gate" => CardKind::SignOff,
        "supervisor" => CardKind::Supervisor,
        "budget" => CardKind::Budget,
        "clash" => CardKind::Clash,
        "proposal" => CardKind::Proposal,
        _ => CardKind::Question,
    }
}

/// An open card: id, job, kind, title.
type Card = (String, String, String, String);

/// The selected plan's binding budget as the strip shows it.
pub(crate) struct PlanBudget {
    pub unit: runstav::methods::matrix::Unit,
    pub spent: f64,
    /// None: no limit counts for the plan; its spend stands alone.
    pub limit: Option<f64>,
    pub state: runstav::methods::timeline::BudgetState,
}

/// An amount in UNIT as the strip writes it: dollars as `$31`, a share of a window as `11 %`, else the number.
fn amount_text(unit: runstav::methods::matrix::Unit, v: f64) -> String {
    use runstav::methods::matrix::Unit;
    match unit {
        Unit::Usd | Unit::UsdEst => {
            if v >= 10.0 {
                format!("${v:.0}")
            } else {
                format!("${v:.2}")
            }
        }
        Unit::LimitShare => format!("{:.0} %", v * 100.0),
        Unit::Tokens | Unit::Count => {
            if v >= 1e6 {
                format!("{:.1}M", v / 1e6)
            } else if v >= 1e3 {
                format!("{:.0}k", v / 1e3)
            } else {
                format!("{v:.0}")
            }
        }
    }
}

/// The strip's chips: one for each weekly meter (`Claude wk 41 % · +3.2 %/h`, with `· runs out` when its pace uses
/// the week up before it resets), then the selected plan's binding budget (`plan $31/$40`, `plan 11 %/15 % wk`, the
/// spend alone when no limit counts; `· nearing` or `· reached` by its state).  Nothing else.
pub(crate) fn strip_chips_of(
    paces: &[runstav::methods::timeline::Pace],
    budget: Option<&PlanBudget>,
    now: f64,
) -> Vec<String> {
    use runstav::methods::matrix::Unit;
    use runstav::methods::timeline::BudgetState;
    let mut out = Vec::new();
    for p in paces.iter().filter(|p| p.window == "week") {
        let name = match p.provider.as_str() {
            "claude" => "Claude".to_owned(),
            "codex" => "Codex".to_owned(),
            other => other.to_owned(),
        };
        // the seven-day rate when the meter has one, else the 24-hour one
        let rate = p.rate_7d_per_hour.unwrap_or(p.rate_per_hour);
        let mut chip = format!(
            "{name} wk {:.0} % · +{:.1} %/h",
            p.used_share * 100.0,
            rate * 100.0
        );
        let hours_left = p.resets_at.map(|r| ((r - now) / 3600.0).max(0.0));
        if hours_left.is_some_and(|h| p.used_share + rate * h >= 1.0) {
            chip.push_str(" · runs out");
        }
        out.push(chip);
    }
    if let Some(b) = budget {
        let spent = amount_text(b.unit, b.spent);
        let mut chip = match b.limit {
            Some(l) if b.unit == Unit::LimitShare => {
                format!("plan {spent}/{} wk", amount_text(b.unit, l))
            }
            Some(l) => format!("plan {spent}/{}", amount_text(b.unit, l)),
            None => format!("plan {spent}"),
        };
        match b.state {
            BudgetState::Nearing => chip.push_str(" · nearing"),
            BudgetState::Reached => chip.push_str(" · reached"),
            _ => {}
        }
        out.push(chip);
    }
    out
}

/// A card's whole fact for the strip: a proposal's title (`2 tasks, about 1–3 USD (estimate), 2M tokens, 20 min: approve
/// to start`) becomes `Sign off (JOB): 2 tasks, about 1–3 USD (estimate), 2M tokens, 20 min` (the strip's own prefix,
/// said once, and the job first so a cut chip still says which).  Nothing is cut here: the row fit cuts a chip at the window's edge, and the chip's `help-echo` has
/// the full text.  Other cards are as titled.
fn strip_text(job: &str, title: &str) -> String {
    match title.strip_suffix(": approve to start") {
        Some(head) => format!("Sign off ({job}): {head}"),
        None => title.to_string(),
    }
}

/// The budget facts of the spec, plan or task SEL names: each unit it names and what its ancestors have left, read from the
/// budget store (a spec, plan or task is its own scope; an agent's is its session's).
fn detail_facts(f: &Front, sel: Option<&ItemId>) -> Option<budget_detail::Facts> {
    let (kind, id) = sel?.0.split_once(':')?;
    if !matches!(kind, "spec" | "plan" | "task") {
        return None;
    }
    let scope: runstav::methods::timeline::BudgetScope =
        serde_json::from_value(json!({ kind: format!("{kind}:{id}") })).ok()?;
    let item = format!("{kind}:{id}");
    // a plan's forecast is read in the background the first time Detail shows it, then Detail draws again
    if kind == "plan"
        && saman::lock(&f.core.map.forecast_asked).insert(item.clone())
        && let Some(fr) = f.core.map.front.get().and_then(std::sync::Weak::upgrade)
    {
        let (plan, key) = (id.to_owned(), item.clone());
        crate::clock::spawn("map:detail-forecast", async move {
            if let Some(fc) = plan_forecast(&fr, &plan).await {
                saman::lock(&fr.core.map.forecasts).insert(key, fc);
                fr.core.map.redraw_details(&fr);
            }
        });
    }
    let cache = saman::lock(&f.core.map.forecasts).clone();
    Some(budget_detail::facts_for(
        &f.core.budgets.views_along(&scope),
        &item,
        &cache,
    ))
}

/// The forecast of PLAN's newest job (a run it proposed or started); none when it has no job or the forecast fails.
async fn plan_forecast(f: &Front, plan: &str) -> Option<runstav::methods::forecast::Forecast> {
    let (a, b) = (format!("plan:{plan}"), plan.to_owned());
    let job: Option<String> = f
        .writer
        .db
        .read(move |c| {
            Ok(c.query_row(
                "select id from job where plan in (?1, ?2) order by created desc limit 1",
                (a, b),
                |r| r.get::<_, String>(0),
            )
            .ok())
        })
        .await
        .ok()
        .flatten();
    crate::forecast::job_forecast(f, &job?).await.ok()
}

/// The stripped ids (`kind:` removed) of the entities the old scanner made, `plan:/abs/path` and `spec:/abs/path`, whose
/// file an importer entity (`...:rec-HASH`, `data.records.file`) holds: the same file twice on the map.  ROWS are
/// (id, records file).
fn legacy_duplicates<'a>(
    rows: impl Iterator<Item = (&'a str, Option<&'a str>)> + Clone,
) -> BTreeSet<String> {
    let adopted: BTreeSet<&str> = rows.clone().filter_map(|(_, file)| file).collect();
    rows.filter_map(|(id, _)| {
        let (_, rest) = id.split_once(':')?;
        (rest.starts_with('/') && adopted.contains(rest)).then(|| rest.to_string())
    })
    .collect()
}

/// The plan item that holds the tasks no plan holds.
const NO_PLAN: &str = "no-plan";

/// The budget facts of the records READ and of the live sessions: spend against the binding limit, none when no limit
/// counts for the item.
fn budget_events(f: &Front, records: &[Event]) -> Vec<Event> {
    use runstav::methods::timeline::BudgetScope;
    let mut items: Vec<(String, BudgetScope)> = Vec::new();
    let scope = |kind: &str, id: &str| -> Option<BudgetScope> {
        serde_json::from_value(json!({ kind: format!("{kind}:{id}") })).ok()
    };
    for e in records {
        if let Event::Graph(g) = e {
            let (kind, id) = match g {
                GraphFact::Spec { id, .. } => ("spec", id),
                GraphFact::Plan { id, .. } if id != NO_PLAN => ("plan", id),
                GraphFact::Task { id, .. } => ("task", id),
                _ => continue,
            };
            if let Some(s) = scope(kind, id) {
                items.push((format!("{kind}:{id}"), s));
            }
        }
    }
    for s in f.core.agents.live_sessions() {
        items.push((format!("agent:{}", s.id), s.scope()));
    }
    items
        .into_iter()
        .map(|(item, s)| {
            Event::Graph(GraphFact::Budget {
                item,
                budget: item_budget(&f.core.budgets, &s),
            })
        })
        .collect()
}

/// What SCOPE has spent against its binding limit; none with no limit at or above it.
pub(crate) fn item_budget(
    b: &crate::budget::Budgets,
    scope: &runstav::methods::timeline::BudgetScope,
) -> Option<vegvisir::model::ItemBudget> {
    let (unit, spent, limit) = b.binding(scope)?;
    let own = b.limits(scope).iter().any(|l| l.unit == unit);
    Some(vegvisir::model::ItemBudget {
        spent: vegvisir::model::Num(spent),
        limit: own.then_some(vegvisir::model::Num(limit)),
        unit: serde_json::to_value(unit)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        state: serde_json::to_value(b.state(scope))
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
    })
}

/// The store's records the map shows: asks, specs, plans and their tasks, `asked` and `derives`; and the open cards.
async fn read_store(f: &Front) -> (Vec<Event>, Vec<Card>) {
    f.writer
        .db
        .read(|c| {
            let mut out = Vec::new();
            let strip = |id: &str| id.split_once(':').map_or(id, |(_, k)| k).to_string();
            let mut plan_of: BTreeMap<String, String> = BTreeMap::new();
            let mut links = Vec::new();
            {
                let mut q = c.prepare(
                    "select a.id, l.kind, b.id from link l join entity a on a.n = l.src \
                     join entity b on b.n = l.dst where l.tx_to = ?1 \
                     and l.kind in ('asked', 'derives', 'parent_of') \
                     and a.retired_tx is null and b.retired_tx is null",
                )?;
                let rows = q.query_map([urdr::graph::schema::SENTINEL], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (a, kind, b) = row?;
                    if kind == "parent_of" && a.starts_with("plan:") && b.starts_with("task:") {
                        plan_of.insert(b, strip(&a));
                    } else {
                        links.push((a, kind, b));
                    }
                }
            }
            {
                let mut q = c.prepare(
                    "select id, kind, coalesce(title, ''), coalesce(status, ''), \
                     coalesce(json_extract(data, '$.text'), title, ''), json_extract(data, '$.records.file'), \
                     json_extract(data, '$.ledger.done'), json_extract(data, '$.target_at'), \
                     coalesce((select at from tx where tx.id = entity.updated_tx), 0) \
                     from entity where retired_tx is null and kind in ('ask', 'spec', 'plan', 'task') order by n",
                )?;
                let all = q
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, Option<bool>>(6)?.unwrap_or(false),
                            r.get::<_, Option<f64>>(7)?,
                            r.get::<_, f64>(8)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                // each record's comment threads that wait for a writer (steered to no one, not resolved)
                let waiting: BTreeMap<String, u32> = {
                    let mut q = c.prepare(
                        "select r.id, count(*) from link l join entity cm on cm.n = l.src \
                         join entity r on r.n = l.dst where l.kind = 'comments_on' and l.tx_to = ?1 \
                         and cm.retired_tx is null and json_extract(cm.data, '$.sent_to') is null \
                         and coalesce(json_extract(cm.data, '$.resolved'), 0) = 0 group by r.id",
                    )?;
                    q.query_map([urdr::graph::schema::SENTINEL], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?
                };
                let hidden = legacy_duplicates(all.iter().map(|r| (r.0.as_str(), r.5.as_deref())));
                plan_of.retain(|_, plan| !hidden.contains(plan));
                // a task with no plan sits under a "No plan" plan item, never skipped
                let orphans = all.iter().any(|r| {
                    r.1 == "task" && !hidden.contains(&strip(&r.0)) && !plan_of.contains_key(&r.0)
                });
                if orphans {
                    out.push(Event::Graph(GraphFact::Plan {
                        id: NO_PLAN.into(),
                        title: "No plan".into(),
                        rank: u64::MAX / 2,
                        progress: None,
                        updated: 0,
                    }));
                }
                for (rank, (id, kind, title, status, text, _, ledger_done, target, at)) in
                    all.into_iter().enumerate()
                {
                    // when the record last changed, in minutes (the Active filter's window)
                    let updated = (at / 60.0).max(0.0) as u64;
                    if hidden.contains(&strip(&id)) {
                        continue;
                    }
                    let target_ev = matches!(kind.as_str(), "spec" | "plan").then(|| {
                        Event::Graph(GraphFact::Target {
                            item: id.clone(),
                            at: target.map(vegvisir::TargetDate),
                        })
                    });
                    let waiting_ev = matches!(kind.as_str(), "spec" | "plan").then(|| {
                        Event::Graph(GraphFact::Comments {
                            item: id.clone(),
                            waiting: waiting.get(&id).copied().unwrap_or(0),
                        })
                    });
                    out.push(match kind.as_str() {
                        "ask" => Event::Graph(GraphFact::Ask {
                            key: strip(&id),
                            text,
                        }),
                        "spec" => Event::Graph(GraphFact::Spec {
                            id: strip(&id),
                            title,
                            updated,
                        }),
                        "plan" => Event::Graph(GraphFact::Plan {
                            id: strip(&id),
                            title,
                            rank: rank as u64,
                            progress: None,
                            updated,
                        }),
                        _ => {
                            let plan = plan_of.get(&id).map_or(NO_PLAN, String::as_str);
                            Event::Graph(GraphFact::Task {
                                id: strip(&id),
                                plan: plan.to_owned(),
                                title,
                                done: status == "done" || ledger_done,
                                updated,
                            })
                        }
                    });
                    out.extend(target_ev);
                    out.extend(waiting_ev);
                }
            }
            for (a, kind, b) in links {
                out.push(Event::Graph(match kind.as_str() {
                    "asked" => GraphFact::Asked {
                        ask: strip(&a),
                        to: match b.strip_prefix("session:") {
                            Some(s) => format!("agent:{s}"),
                            None => b,
                        },
                    },
                    _ => GraphFact::Derives {
                        plan: strip(&a),
                        spec: strip(&b),
                    },
                }));
            }
            let mut cards = Vec::new();
            let mut q = c.prepare(
                "select id, coalesce(job, ''), coalesce(kind, ''), coalesce(title, '') from card \
                 where state = 'open' order by id",
            )?;
            let rows = q.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?.to_string(),
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                cards.push(row?);
            }
            Ok((out, cards))
        })
        .await
        .unwrap_or_default()
}

/// WS's "based on" pairs, as the core reads them.
async fn refs_of(f: &Front, ws: &Workspace) -> Vec<RefFact> {
    crate::work::bases::ancestry(f, ws)
        .await
        .into_iter()
        .map(|(child, parent)| RefFact {
            branch: format!("{}/{}", name_of(&child.repo), child.branch),
            based_on: Some(format!("{}/{}", name_of(&parent.repo), parent.branch)),
            merged: false,
        })
        .collect()
}

/// The map's background: the store's records read again after each write while a map is open, and the clock's minute.
pub async fn run(front: Arc<Front>) {
    annall::done(front.core.map.front.set(Arc::downgrade(&front)), "map");
    let ticks = front.clone();
    crate::clock::spawn("map:ticks", async move {
        loop {
            crate::clock::sleep(Duration::from_secs(60)).await;
            if ticks.core.map.open() {
                ticks.core.map.tick();
            }
        }
    });
    let signals = front.writer.signals.clone();
    loop {
        signals.map.notified().await;
        if !front.core.map.open() {
            continue;
        }
        let (mut records, cards) = read_store(&front).await;
        records.extend(budget_events(&front, &records));
        let spaces: Vec<(String, Vec<PathBuf>)> = {
            let g = lock(&front.core.map.inner);
            g.spaces
                .iter()
                .map(|(k, sp)| (k.clone(), sp.roots.clone()))
                .collect()
        };
        let mut refs = BTreeMap::new();
        for (k, roots) in spaces {
            let ws = Workspace {
                id: k.clone(),
                roots,
            };
            refs.insert(k, refs_of(&front, &ws).await);
        }
        front.core.map.store(records, cards, refs);
    }
}

pub(crate) mod budget_detail;
mod detail;
mod list;
mod model;
#[cfg(test)]
mod tests;
