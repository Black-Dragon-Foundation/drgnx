//! The permissions matrix in the hub (Task 12; `docs/guide/security.md`, "The permissions matrix"): every action an
//! agent takes is checked (`MatrixGate::check(who, action, ctx) -> Gate`) against `norn::matrix`'s effective cells
//! for its columns, with the `agents-matrix` setting, the project's and the plan's overrides and the away signal;
//! an Ask makes one `matrix` card from facts the hub derived; it is re-checked when it executes; a manager's grants
//! to its workers only narrow its own (`delegate`).  Methods `matrix/get`, `matrix/check`, `presence/set`.
//!
//! One limit per cell: the 30 % weekly share of a subscription is the budget gate's check ([`crate::budget`]), not the
//! cell's.  A project's and a plan's override is its entity's `matrix` data field and counts only when the user wrote
//! that field (its own writer, `field_tx["data.matrix"]`).
//!
//! What a session may do now is one function, [`MatrixGate::effective_for`] (the permission seam, the brief and the
//! launch all call it): its own cells from every layer, and for a worker a manager started, no more than what the
//! manager delegated and no more than the manager's own cells as they are at that moment.

use crate::backup_timer::local;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::settings::matrix as decode;
use gleipnir::net::host::Host as NetHost;
use gleipnir::net::policy::PrivateTarget;
use norn::grants;
use norn::matrix::{
    Action, Cell, Column, Effective, Matrix, Preset, TimePreset, Verdict, Who, Widening, active,
    chat_only, decide, effective, meet, narrow, preset,
};
use norn::store::{CoordError, WTx};
use norn::write::cards::{MatrixAsk, matrix_card, matrix_card_get};
use runstav::events::CardChoice;
use runstav::methods::coord::{HiddenCard, PRIVATE_COMMAND};
use runstav::methods::matrix::{
    CellRow, CheckAnswer, CheckParams, EffectiveRow, Facts, GetParams, MatrixView, OutsideCaps,
    PresenceParams, WhoParam,
};
use runstav::types::Bounded;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

/// What the gate decides for one action: allowed, asked through a card (its id), or refused (why).
pub use stofn::gate::Gate;

/// How an allowed action was allowed ([`MatrixGate::allowed_by`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowedBy {
    /// The matrix's own cell, under this preset.
    Preset(&'static str),
    /// The matrix would have asked: the user's earlier yes covers it.
    Grant,
}

/// What an action is about.  FACTS are the hub's own (never an agent's words); they are all a card shows.
#[derive(Clone, Debug, Default)]
pub struct ActionCtx {
    pub project: Option<String>,
    /// The plan entity's id (its `matrix` field is the plan's override).
    pub plan: Option<String>,
    /// The session acting (a worker a manager started: its delegation narrows its own cells).
    pub session: Option<String>,
    pub amount: Option<f64>,
    pub facts: Facts,
    /// An outside agent acts on records it created itself (`crate::outside::own_record`); on another's its
    /// `graph.change` is Ask at most.  Read only for an outside agent ([`is_outside`]).
    pub own_record: bool,
    /// The one call an outside agent's `graph.change` is about (method, record, a digest of its arguments): its card
    /// asks about it, the user's yes is a grant of exactly it, used once ([`change_grant`]).  Read only for an
    /// outside agent.
    pub change: Option<grants::Change>,
    /// The command has private text: its card keeps no command and no path ([`hide_command`]).
    pub hidden: bool,
    /// A job's question: the hash of the whole request and the name of the start. The user's yes on the card of this
    /// question lets one start through.
    pub question: Option<(String, String)>,
    /// Where the command was asked (`{project, checkout, folder}`): kept on its card for the counts of the rules.
    pub place: Option<Value>,
}

/// What the title of a card says of a command that its row must not hold.
/// The command of FACTS as a card shows it: the words, and the paths that they do not name.
fn command_of(facts: &Facts) -> Option<String> {
    let v = serde_json::to_value(facts).ok()?;
    v.get("command").and_then(Value::as_str).map(str::to_owned)
}

/// Whether FACTS hold a key, a password or the name of a file of secrets: what no row of the store may hold.
fn holds_private(facts: &Facts) -> bool {
    let v = json!(facts);
    let command = v.get("command").and_then(Value::as_str);
    let paths = v.get("paths").and_then(Value::as_array);
    command
        .into_iter()
        .chain(paths.into_iter().flatten().filter_map(Value::as_str))
        .any(|text| {
            runstav::secrets::looks_like_secret(text).is_some()
                || text
                    .split(|c: char| c.is_whitespace() || "\"'`=;|&<>()".contains(c))
                    .any(stig::secret::named)
        })
}

/// DATA of a card without its command and its paths, and with a number that no other card has: two hidden questions
/// never look the same, so one yes never answers both.
fn hide_command(data: &mut Value, now: f64) {
    static HIDDEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(facts) = data.get_mut("facts").and_then(Value::as_object_mut) {
        facts.remove("command");
        facts.remove("paths");
    }
    let n = HIDDEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    data["hidden"] = json!(format!("{:x}.{n}", now.to_bits()));
}

/// Whether CTX is an outside agent's: its session is `ext:…`.  Only `crate::outside::who_for` builds such a ctx, from
/// an attached, bound bridge.
pub fn is_outside(ctx: &ActionCtx) -> bool {
    ctx.session.as_deref().is_some_and(crate::outside::is_ext)
}

impl ActionCtx {
    /// What session SID acts in: the plan and the project of the run (or the task) it works for, from SCOPES.
    pub fn of_session(scopes: &crate::runner::Scopes, sid: &str) -> ActionCtx {
        let (plan, project) = scopes.get(sid).map_or((None, None), |(p, j)| (Some(p), j));
        ActionCtx {
            project,
            plan,
            session: Some(sid.to_owned()),
            ..ActionCtx::default()
        }
    }
}

/// A manager as the gate reads its own cells again at every check of its worker: its columns, its project and plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manager {
    pub who: Who,
    pub project: Option<String>,
    pub plan: Option<String>,
}

/// What a manager handed a worker.  No manager: a delegation that was lost (an empty one is Never everywhere).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Delegation {
    pub cells: Effective,
    pub manager: Option<Manager>,
}

#[derive(Default)]
struct State {
    base: Option<Preset>,
    time: Vec<TimePreset>,
    away: bool,
    user: Matrix,
    /// Worker session → what its manager handed it.
    delegated: BTreeMap<String, Delegation>,
    /// The sessions whose lock drgnx holds. Each other session of the hub is chat only, so one that nothing was said
    /// of is too.
    locked: BTreeSet<String>,
    /// Who hears of a new matrix card (none in unit tests).
    editors: Option<Arc<crate::settings::agents::Editors>>,
    /// `agents-browser-once-window` as last read (none: [`DEFAULT_ONCE_WINDOW`]).
    once_window: Option<u64>,
}

/// The gate's state: the setting as last read, the away flag, the managers' grants.
#[derive(Default, Clone)]
pub struct MatrixGate {
    st: Arc<Mutex<State>>,
    /// The command of each card whose row keeps none ([`hide_command`]), from the question to the answer. Memory only:
    /// after a restart it is gone, and such a card cannot be allowed.
    held: Arc<Mutex<BTreeMap<i64, String>>>,
    /// The away flag's store on the bus: `presence`, once the hub made the gate its owner ([`MatrixGate::publish_to`]).
    bus: Arc<std::sync::OnceLock<straumr::Volatile>>,
}

pub fn who_json(w: &Who) -> Value {
    json!(WhoParam {
        role: w.role,
        agent: w.agent.clone().map(Bounded),
        provider: w.provider.clone().map(Bounded),
    })
}

/// The `Who` in V; unreadable: no columns at all (nothing matches it, so nothing is allowed).
pub fn who_of(v: &Value) -> Who {
    serde_json::from_value::<WhoParam>(v.clone())
        .map(|p| Who::from(&p))
        .unwrap_or_default()
}

/// The override of entity ID (a project or a plan) when the user wrote its `matrix` field.  The field's own writer
/// counts, not whoever wrote another `data` key last; any other author's override is ignored.
fn user_override(conn: &urdr::Connection, id: &str) -> Option<Matrix> {
    let ent = urdr::graph::entity::by_id(conn, id).ok()??;
    let field = ent.data.get("matrix")?;
    let tx = *ent.field_tx.get("data.matrix")?;
    let class: String = conn
        .query_row("select class from tx where id = ?1", [tx], |r| r.get(0))
        .ok()?;
    if class != "user" {
        return None;
    }
    decode::decode_cells(field).ok()
}

pub fn minute(now: f64) -> u16 {
    local(now.max(0.0) as u64).minute as u16
}

/// Whether the user's matrix grants cover A in CTX at NOW, so an Ask needs no card: for `browser` any grant of the
/// session or its plan; for `browser.web` one with no host or with the host of the facts; for `browser.private` one
/// whose target is exactly the facts' (the web proxy matches the wider ones itself).  No other row has grants.
fn granted(conn: &urdr::Connection, a: Action, ctx: &ActionCtx, now: f64) -> bool {
    if !matches!(
        a,
        Action::Browser | Action::BrowserWeb | Action::BrowserPrivate
    ) {
        return false;
    }
    let Ok(found) = grants::matrix_grants_for(
        conn,
        a.id(),
        ctx.session.as_deref(),
        ctx.plan.as_deref(),
        now,
    ) else {
        return false;
    };
    let facts = &ctx.facts;
    found.iter().any(|g| {
        let grants::What::Matrix { host, target, .. } = &g.what else {
            return false;
        };
        match a {
            Action::BrowserWeb => host
                .as_deref()
                .is_none_or(|h| facts.host.as_ref().is_some_and(|f| f.as_str() == h)),
            Action::BrowserPrivate => target.is_some() && *target == facts.target,
            _ => true,
        }
    })
}

/// The card of the user's live, unspent yes to exactly CTX's change (an outside agent's Ask on an
/// [`norn::matrix::OUTSIDE_ASK_AT_MOST`] row), if one is: a change grant to CTX's session naming the same method,
/// record and argument digest, not expired at NOW, whose card has not let a call through yet.
fn change_grant(conn: &urdr::Connection, a: Action, ctx: &ActionCtx, now: f64) -> Option<i64> {
    let ch = ctx.change.as_ref().filter(|_| {
        (norn::matrix::OUTSIDE_ASK_ON_OTHERS.contains(&a)
            || norn::matrix::OUTSIDE_ASK_AT_MOST.contains(&a))
            && is_outside(ctx)
    })?;
    let found = grants::matrix_grants_for(conn, a.id(), ctx.session.as_deref(), None, now).ok()?;
    found
        .iter()
        .filter_map(|g| match &g.what {
            grants::What::Matrix {
                change: Some(c), ..
            } if c == ch => g.card,
            _ => None,
        })
        .find(|card| !norn::write::cards::matrix_card_spent(conn, *card).unwrap_or(true))
}

/// What the card of an outside agent's change says beyond the matrix's facts: the change, and how long a yes lasts.
fn change_data(data: &mut Value, ctx: &ActionCtx, once: u64) {
    if let Some(ch) = ctx.change.as_ref().filter(|_| is_outside(ctx)) {
        data["change"] = json!(ch);
        data["once_window"] = json!(once);
    }
}

/// Whether A is a browser row: its cards list their answers (scopes, and widths for a private literal) and settle
/// into grants (`crate::graph::settle_browser`).
pub fn is_browser(a: Action) -> bool {
    matches!(
        a,
        Action::Browser | Action::BrowserWeb | Action::BrowserPrivate
    )
}

/// How long a "once" lasts when the setting was never read (`agents-browser-once-window`'s default).
pub const DEFAULT_ONCE_WINDOW: u64 = 600;

pub const WEB_BODY: &str = "The agent's browser and its own tools could then reach any public site; pages can send what the \
                        agent gives them";
pub const PRIVATE_BODY: &str =
    "Any page the agent opens could then send requests to it, including ones that change things";
/// A container job's host-port card: the grant is the session's, and a revoke stops only new connections.
pub const JOB_PORT_BODY: &str = "Allowing it opens the port for this session: its browser and its other jobs \
                                        too. Revoking it refuses the next connection. Connections already open stay \
                                        until they end; end the job to cut them.";

/// How a private address's class (the web policy's name) reads on a card.
fn class_label(class: &str) -> &str {
    match class {
        "lan" => "your LAN",
        "ula" => "your network (IPv6)",
        "link_local" => "link-local",
        "cgnat" => "a shared-address network (CGNAT)",
        "loopback" | "host_own" => "this computer",
        other => other,
    }
}

/// The wider target a LAN or ULA literal may be granted as: its /24 (IPv4) or /64 (IPv6), on its own port.  None for
/// a name, the reserved name, or any other class (those are granted one host:port at a time).
pub fn cidr_of(f: &Facts) -> Option<PrivateTarget> {
    if !matches!(f.class.as_ref()?.as_str(), "lan" | "ula") {
        return None;
    }
    let PrivateTarget::HostPort(t) =
        serde_json::from_value::<PrivateTarget>(f.target.clone()?).ok()?
    else {
        return None;
    };
    let (net, prefix) = match t.host {
        NetHost::V4(a) => (IpAddr::V4(Ipv4Addr::from(u32::from(a) & 0xffff_ff00)), 24),
        NetHost::V6(a) => (
            IpAddr::V6(Ipv6Addr::from(u128::from(a) & !(u128::MAX >> 64))),
            64,
        ),
        NetHost::Name(_) => return None,
    };
    Some(PrivateTarget::Cidr {
        net,
        prefix,
        ports: (t.port, t.port),
    })
}

/// SECS as a card says it ("10 minutes").
fn span(secs: u64) -> String {
    match secs {
        60 => "1 minute".into(),
        s if s % 60 == 0 => format!("{} minutes", s / 60),
        1 => "1 second".into(),
        s => format!("{s} seconds"),
    }
}

/// The answers a browser row's card lists (call 5): once (ONCE seconds), this session, this plan (when the session
/// has one), the widths of a LAN or ULA literal, and refuse.
pub fn browser_choices(a: Action, ctx: &ActionCtx, once: u64) -> Vec<CardChoice> {
    let c = |id: &str, label: String| CardChoice {
        id: id.into(),
        label,
    };
    let host = ctx.facts.host.as_ref().map(|h| h.as_str());
    let mut out = vec![match (a, host) {
        (Action::BrowserWeb, Some(h)) => c("once", format!("Allow {h} only, for {}", span(once))),
        _ => c("once", format!("Allow once ({})", span(once))),
    }];
    out.push(c("session", "Allow for this session".into()));
    let plan = ctx.plan.is_some();
    if plan {
        out.push(c("plan", "Allow for this plan".into()));
    }
    if a == Action::BrowserPrivate
        && let Some(PrivateTarget::Cidr { net, prefix, ports }) = cidr_of(&ctx.facts)
    {
        let range = format!("{net}/{prefix} on port {}", ports.0);
        out.push(c("session/cidr", format!("Allow {range} for this session")));
        if plan {
            out.push(c("plan/cidr", format!("Allow {range} for this plan")));
        }
        let all = "Allow every LAN and IPv6 ULA address, any port";
        out.push(c("session/all-private", format!("{all}, for this session")));
        if plan {
            out.push(c("plan/all-private", format!("{all}, for this plan")));
        }
    }
    out.push(c("refuse", "Refuse".into()));
    out
}

/// What the user should know before answering a browser row's card (a container job's port: [`JOB_PORT_BODY`]).
pub fn card_body(a: Action, f: &Facts) -> Option<&'static str> {
    match a {
        Action::BrowserWeb => Some(WEB_BODY),
        Action::BrowserPrivate if f.job.is_some() => Some(JOB_PORT_BODY),
        Action::BrowserPrivate => Some(PRIVATE_BODY),
        _ => None,
    }
}

/// A card's title, from the hub's facts only (never an agent's words).  A browser row's names the session.
fn card_title(a: Action, who: &Who, ctx: &ActionCtx) -> String {
    let f = &ctx.facts;
    let name = || {
        ctx.session
            .clone()
            .or_else(|| who.agent.clone())
            .unwrap_or_else(|| "an agent".into())
    };
    if let Some(ch) = ctx.change.as_ref().filter(|_| is_outside(ctx)) {
        return format!("{} wants {} on {}", name(), ch.method, ch.record);
    }
    match a {
        Action::Browser => return format!("{} wants a browser in its sandbox", name()),
        Action::BrowserWeb => {
            return match &f.host {
                Some(h) => format!("{} wants to open web sites (first: {})", name(), h.as_str()),
                None => format!("{} wants to open web sites", name()),
            };
        }
        Action::BrowserPrivate if f.job.is_some() => {
            let job = f.job.as_ref().map_or("", |j| j.as_str());
            let target = f
                .target
                .as_ref()
                .and_then(|t| t.get("host_port"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let port = target.rsplit_once(':').map_or("", |(_, p)| p);
            return format!("Job {job} wants your port {port} (`{target}`)");
        }
        Action::BrowserPrivate => {
            let target = f
                .target
                .as_ref()
                .and_then(|t| t.get("host_port"))
                .and_then(Value::as_str)
                .unwrap_or("a private address");
            let mut t = format!("{} wants to open {target}", name());
            if let Some(addr) = &f.addr {
                t.push_str(&format!(" → {}", addr.as_str()));
            }
            if let Some(class) = &f.class {
                t.push_str(&format!(" ({})", class_label(class.as_str())));
            }
            return t;
        }
        _ => {}
    }
    let plain = |v: Value| v.as_str().unwrap_or_default().to_string();
    let what = match (&f.command, f.paths.0.first(), &f.diff_hash) {
        (Some(c), _, _) => plain(json!(c)),
        (None, Some(p), _) => plain(json!(p)),
        (None, None, Some(h)) => format!("diff {}", plain(json!(h))),
        _ => String::new(),
    };
    format!("{}: {}", a.id(), what)
}

/// Whether the grant card CARD wrote for A is live for CTX's session or plan at NOW (a once ends with its window).
fn card_granted(conn: &urdr::Connection, a: Action, ctx: &ActionCtx, card: i64, now: f64) -> bool {
    grants::matrix_grants_for(
        conn,
        a.id(),
        ctx.session.as_deref(),
        ctx.plan.as_deref(),
        now,
    )
    .is_ok_and(|gs| gs.iter().any(|g| g.card == Some(card)))
}

impl MatrixGate {
    /// Take the `agents-matrix` setting V (what `Settings::effective` gives).
    pub fn apply_setting(&self, v: &Value) -> villa::Result<()> {
        let d = decode::decode(v)?;
        let mut st = saman::lock(&self.st);
        st.base = d.preset;
        st.time = d.time_presets;
        st.user = d.overrides;
        Ok(())
    }

    /// `presence/set`: from the next action the time presets follow.
    pub fn set_away(&self, away: bool) {
        let was = std::mem::replace(&mut saman::lock(&self.st).away, away);
        if was != away {
            self.transition();
        }
    }

    /// This gate is the owner of `presence` on BUS from now on: the away flag is the hub's memory, so the instance is made
    /// for this run, and each change of it is one change there.
    pub fn publish_to(&self, bus: &straumr::Bus, instance: String) {
        if self
            .bus
            .set(straumr::Volatile::new(bus, "presence", instance))
            .is_err()
        {
            tracing::warn!("the presence publishes on a bus already");
        }
    }

    /// The away flag changed: one change on the bus (after the flag is in place), which every web proxy's answers follow.
    fn transition(&self) {
        if let Some(owner) = self.bus.get() {
            owner.transition(straumr::Delta::Presence {
                keys: std::iter::once("away".to_string()).collect(),
            });
        }
    }

    /// Whether the setting has time presets, so the preset in force may change at a minute's turn with no write.
    pub fn has_time_presets(&self) -> bool {
        !saman::lock(&self.st).time.is_empty()
    }

    /// How long a browser card's "once" lasts, in seconds (`agents-browser-once-window` as last read).
    pub fn once_window(&self) -> u64 {
        saman::lock(&self.st)
            .once_window
            .unwrap_or(DEFAULT_ONCE_WINDOW)
    }

    fn preset_now(&self, now: f64) -> (Preset, Preset, bool) {
        let st = saman::lock(&self.st);
        let base = st.base.unwrap_or(Preset::Balanced);
        (base, active(base, &st.time, st.away, minute(now)), st.away)
    }

    /// The layers for CTX: the active preset, the user's cells, the project's and the plan's overrides.
    fn layers(&self, conn: &urdr::Connection, ctx: &ActionCtx, now: f64) -> Vec<Matrix> {
        let (_, act, _) = self.preset_now(now);
        let user = saman::lock(&self.st).user.clone();
        let mut layers = vec![preset(act), user];
        layers.extend(ctx.project.as_deref().and_then(|p| user_override(conn, p)));
        layers.extend(ctx.plan.as_deref().and_then(|p| user_override(conn, p)));
        layers
    }

    /// WHO's own cells in CTX, from every layer.
    fn own(&self, conn: &urdr::Connection, who: &Who, ctx: &ActionCtx, now: f64) -> Effective {
        let layers = self.layers(conn, ctx, now);
        effective(&layers.iter().collect::<Vec<_>>(), who)
    }

    /// What WHO (session `ctx.session`) may do now: its own cells from every layer (preset, away and time presets,
    /// the user's, the project's, the plan's).  A worker a manager started gets the tighter of those, what the
    /// manager delegated, and the manager's own cells as they are now: a delegation only narrows, and tightening the
    /// manager reaches its workers at their next action.
    pub fn effective_for(
        &self,
        conn: &urdr::Connection,
        who: &Who,
        ctx: &ActionCtx,
        now: f64,
    ) -> Effective {
        let cells = self.granted_cells(conn, who, ctx, now);
        match &ctx.session {
            // the last step, after every preset, rule and delegation
            Some(sid) if !is_outside(ctx) && self.capped(sid) => meet(&cells, &chat_only()),
            _ => cells,
        }
    }

    /// Whether session SID of the hub can only chat.
    pub fn capped(&self, sid: &str) -> bool {
        !saman::lock(&self.st).locked.contains(sid)
    }

    /// Session SID can only chat (CAPPED), or drgnx holds its agent's lock. The one writer is the start of the
    /// session, before it reads its cells; a hub that did not run that start takes it from the session's record
    /// (`manager::restore_locks`).
    pub fn set_cap(&self, sid: &str, capped: bool) {
        let mut st = saman::lock(&self.st);
        if capped {
            st.locked.remove(sid);
        } else {
            st.locked.insert(sid.to_owned());
        }
    }

    /// [`MatrixGate::effective_for`] before the cap of a session with no lock.
    fn granted_cells(
        &self,
        conn: &urdr::Connection,
        who: &Who,
        ctx: &ActionCtx,
        now: f64,
    ) -> Effective {
        if is_outside(ctx) {
            // an outside agent: rights only from the user's binding (its role), its role's and kind's cells from every
            // layer, then the caps (`norn::matrix::outside_effective`); no manager delegates to it
            if who.role.is_none() {
                // no cell is Never
                return Effective::default();
            }
            return norn::matrix::outside_effective(&self.own(conn, who, ctx, now), ctx.own_record);
        }
        let own = self.own(conn, who, ctx, now);
        let delegated = ctx.session.as_ref().and_then(|s| self.delegated_to(s));
        let Some(d) = delegated else {
            return own;
        };
        let narrowed = meet(&own, &d.cells);
        match &d.manager {
            Some(m) => {
                let mctx = ActionCtx {
                    project: m.project.clone(),
                    plan: m.plan.clone(),
                    ..ActionCtx::default()
                };
                meet(&narrowed, &self.own(conn, &m.who, &mctx, now))
            }
            None => narrowed,
        }
    }

    fn verdict(
        &self,
        conn: &urdr::Connection,
        who: &Who,
        a: Action,
        ctx: &ActionCtx,
        now: f64,
    ) -> (Verdict, String) {
        let e = self.effective_for(conn, who, ctx, now);
        let v = decide(&e, a, ctx.amount);
        let why = match v {
            Verdict::Allow => String::new(),
            Verdict::Ask => format!("{} needs the user's yes", a.id()),
            Verdict::Never
                if ctx
                    .session
                    .as_ref()
                    .is_some_and(|s| !is_outside(ctx) && self.capped(s)) =>
            {
                format!(
                    "{} is never allowed here: this agent can only chat, since drgnx holds no lock for it",
                    a.id()
                )
            }
            Verdict::Never => match (e.cell(a).verdict, e.cell(a).limit) {
                (Verdict::Never, _) => format!("{} is never allowed here", a.id()),
                _ => format!("{} is over its limit and going over is not allowed", a.id()),
            },
        };
        (v, why)
    }

    /// How an action the gate allowed WAS allowed: by the matrix itself (the preset in force, whatever layer set the
    /// cell) or, when the matrix would have asked, by an earlier yes of the user's.
    pub async fn allowed_by(
        &self,
        writer: &crate::coord::Writer,
        who: Who,
        a: Action,
        ctx: ActionCtx,
    ) -> AllowedBy {
        let now = now_secs();
        let g = self.clone();
        let preset = self.active_preset(now);
        writer
            .db
            .read(move |c| Ok(g.verdict(c, &who, a, &ctx, now).0 == Verdict::Allow))
            .await
            .map_or(AllowedBy::Grant, |cell| {
                if cell {
                    AllowedBy::Preset(match preset {
                        Preset::Cautious => "cautious",
                        Preset::Balanced => "balanced",
                        Preset::Autonomous => "autonomous",
                    })
                } else {
                    AllowedBy::Grant
                }
            })
    }

    /// What the matrix decides for WHO doing A, with no card (`matrix/check`).
    pub fn dry(
        &self,
        conn: &urdr::Connection,
        who: &Who,
        a: Action,
        ctx: &ActionCtx,
        now: f64,
    ) -> CheckAnswer {
        let (verdict, why) = self.verdict(conn, who, a, ctx, now);
        CheckAnswer {
            verdict,
            why: (verdict != Verdict::Allow).then_some(why),
        }
    }

    /// The gate for WHO doing A: an Ask makes (or finds) the one open card for this question.  (Deviation from the
    /// plan's signature: the card is written in TX.)
    pub fn check(
        &self,
        tx: &mut WTx<'_>,
        who: &Who,
        a: Action,
        ctx: &ActionCtx,
        now: f64,
    ) -> Result<Gate, CoordError> {
        let (v, why) = self.verdict(tx.sql(), who, a, ctx, now);
        Ok(match v {
            Verdict::Allow => Gate::Allow,
            Verdict::Never => Gate::Never(why),
            Verdict::Ask if granted(tx.sql(), a, ctx, now) => Gate::Allow,
            Verdict::Ask => {
                // the user's yes to exactly this job's question: one start, spent in the same tx that lets it go
                if let Some((question, start)) = &ctx.question {
                    let since = now - self.once_window() as f64;
                    if norn::write::cards::matrix_yes_spend(
                        tx,
                        a.id(),
                        ctx.session.as_deref(),
                        question,
                        since,
                        start,
                    )? {
                        return Ok(Gate::Allow);
                    }
                }
                // the user's yes to exactly this change: it goes through once, and the card is spent in the same tx
                if let Some(card) = change_grant(tx.sql(), a, ctx, now)
                    && norn::write::cards::matrix_card_spend(tx, card)?
                {
                    return Ok(Gate::Allow);
                }
                let mut data = json!({
                    "action": a.id(),
                    "who": who_json(who),
                    "session": ctx.session,
                    "project": ctx.project,
                    "plan": ctx.plan,
                    "amount": ctx.amount,
                    "facts": ctx.facts,
                    "own_record": ctx.own_record,
                });
                if is_browser(a) {
                    // what the card offers, and how long its once lasts (the settle reads both back)
                    let once = self.once_window();
                    data["choices"] = json!(browser_choices(a, ctx, once));
                    data["once_window"] = json!(once);
                    if let Some(b) = card_body(a, &ctx.facts) {
                        data["body"] = json!(b);
                    }
                }
                change_data(&mut data, ctx, self.once_window());
                if let Some(place) = &ctx.place {
                    data["place"] = place.clone();
                }
                if let Some((question, _)) = &ctx.question {
                    data["question"] = json!(question);
                    data["once_window"] = json!(self.once_window());
                }
                // the store keeps no private text; the user reads the command from the hub's memory
                let hidden = !is_browser(a) && (ctx.hidden || holds_private(&ctx.facts));
                let shown = hidden.then(|| command_of(&ctx.facts)).flatten();
                let title = if hidden {
                    hide_command(&mut data, now);
                    // the hash says which question it is, so a second start while the card is open joins it
                    if let Some((question, _)) = &ctx.question {
                        data["hidden"] = json!(question);
                    }
                    if let Some(place) = data.get_mut("place").and_then(Value::as_object_mut) {
                        place.remove("folder");
                    }
                    format!("{}: {PRIVATE_COMMAND}", a.id())
                } else {
                    card_title(a, who, ctx)
                };
                let ask = MatrixAsk {
                    title,
                    data,
                    job: None,
                };
                // an outside agent's change the user said no to stays refused for the card's once window (a
                // different change asks again; after the window the same one does)
                if (ask.data.get("change").is_some() || ask.data.get("question").is_some())
                    && let Some(card) = norn::write::cards::matrix_card_declined(tx, &ask, now)?
                {
                    return Ok(Gate::Never(format!(
                        "the user refused this change (card {card}); do not retry it now"
                    )));
                }
                // the card of another action refuses this start: the yeses that it used count again
                if let Some((_, start)) = &ctx.question
                    && a != Action::Machines
                {
                    norn::write::cards::matrix_yes_given_back(tx, start)?;
                }
                let card = matrix_card(tx, ask, now)?;
                if let Some(command) = shown {
                    saman::lock(&self.held).insert(card, command);
                }
                Gate::Ask(card)
            }
        })
    }

    /// The command of card ID is not needed any more: the user answered it.
    pub fn forget_command(&self, card: i64) {
        saman::lock(&self.held).remove(&card);
    }

    /// The commands of the cards that are still open; those of the others are dropped (answered, ended, cancelled).
    pub async fn held_commands(&self, writer: &crate::coord::Writer) -> Vec<HiddenCard> {
        let ids: Vec<i64> = saman::lock(&self.held).keys().copied().collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let open = writer
            .db
            .read(move |c| {
                Ok(ids
                    .into_iter()
                    .filter(|&id| {
                        !matches!(matrix_card_get(c, id), Ok(Some(card)) if card.state == "open")
                    })
                    .collect::<Vec<_>>())
            })
            .await;
        let mut held = saman::lock(&self.held);
        for id in open.unwrap_or_default() {
            held.remove(&id);
        }
        held.iter()
            .filter_map(|(&id, command)| {
                Some(HiddenCard {
                    card: u64::try_from(id).ok()?,
                    command: command.clone(),
                })
            })
            .collect()
    }

    /// Whether card ID is an open one that hides its command and that the hub no longer knows: it cannot be allowed.
    pub async fn command_lost(&self, writer: &crate::coord::Writer, card: i64) -> bool {
        if saman::lock(&self.held).contains_key(&card) {
            return false;
        }
        writer
            .db
            .read(move |c| {
                Ok(matches!(
                    matrix_card_get(c, card),
                    Ok(Some(k)) if k.state == "open" && k.data.get("hidden").is_some()
                ))
            })
            .await
            .unwrap_or(false)
    }

    /// At execution: the card's answer under the matrix as it is now.  A switch that made the action Never refuses
    /// it whatever the user said; a grant that covers the card's facts allows it; an open card is still a question;
    /// a declined one is a refusal.  A browser card's yes (once, session, plan, a width) holds while the grant it
    /// wrote is live.
    pub fn recheck(&self, conn: &urdr::Connection, card: i64, now: f64) -> Gate {
        let Ok(Some(c)) = matrix_card_get(conn, card) else {
            return Gate::Never("no such matrix card".into());
        };
        let Some(a) = c
            .data
            .get("action")
            .and_then(Value::as_str)
            .and_then(Action::from_id)
        else {
            return Gate::Never("the card names no action".into());
        };
        let str_of = |k: &str| c.data.get(k).and_then(Value::as_str).map(str::to_owned);
        let ctx = ActionCtx {
            project: str_of("project"),
            plan: str_of("plan"),
            session: str_of("session"),
            amount: c.data.get("amount").and_then(Value::as_f64),
            facts: c
                .data
                .get("facts")
                .and_then(|f| serde_json::from_value(f.clone()).ok())
                .unwrap_or_default(),
            // the cap the Ask was made under holds at the recheck
            own_record: c
                .data
                .get("own_record")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            change: c
                .data
                .get("change")
                .and_then(|ch| serde_json::from_value(ch.clone()).ok()),
            hidden: false,
            place: None,
            question: None,
        };
        let who = who_of(c.data.get("who").unwrap_or(&Value::Null));
        let (v, why) = self.verdict(conn, &who, a, &ctx, now);
        if v == Verdict::Never {
            return Gate::Never(why);
        }
        if v == Verdict::Ask && granted(conn, a, &ctx, now) {
            return Gate::Allow;
        }
        match (c.state.as_str(), c.choice.as_deref()) {
            ("settled", Some("allow")) => Gate::Allow,
            ("settled", Some(ch)) if is_browser(a) && ch != "refuse" => {
                if card_granted(conn, a, &ctx, card, now) {
                    Gate::Allow
                } else {
                    Gate::Never("the user's yes on this card has ended".into())
                }
            }
            ("settled", _) => Gate::Never("the user declined".into()),
            _ if v == Verdict::Allow => Gate::Allow,
            _ => Gate::Ask(card),
        }
    }

    /// A manager's grant to its worker: ASKED, no wider than what MANAGER (in MANAGER_CTX) has itself.  From now on
    /// the worker may do no more than ASKED, its own cells and the manager's cells at the time of each action.
    /// (Kept in the hub, not as a `grant` entity: grants are the user's.)
    pub fn delegate(
        &self,
        conn: &urdr::Connection,
        manager: &Who,
        manager_ctx: &ActionCtx,
        worker_sid: &str,
        asked: Effective,
        now: f64,
    ) -> Result<(), Widening> {
        let parent = self.effective_for(conn, manager, manager_ctx, now);
        let mut asked = asked;
        norn::matrix::commands_with_edits(&mut asked, Some(&parent));
        let granted = narrow(&parent, &asked)?;
        let d = Delegation {
            cells: granted,
            manager: Some(Manager {
                who: manager.clone(),
                project: manager_ctx.project.clone(),
                plan: manager_ctx.plan.clone(),
            }),
        };
        self.set_delegated(worker_sid, d);
        Ok(())
    }

    /// What a manager delegated to worker SID, if it did.
    pub fn delegated_to(&self, sid: &str) -> Option<Delegation> {
        saman::lock(&self.st).delegated.get(sid).cloned()
    }

    /// Worker SID's delegation as a restart or a move read it back (an empty one is Never everywhere).
    pub fn set_delegated(&self, sid: &str, d: Delegation) {
        saman::lock(&self.st).delegated.insert(sid.to_string(), d);
    }

    /// Worker SID never started: its delegation goes.  A worker that ended keeps it, as long as its session record: what
    /// it left open is judged as before.
    pub fn drop_delegation(&self, sid: &str) {
        saman::lock(&self.st).delegated.remove(sid);
    }

    pub fn view(&self, conn: &urdr::Connection, p: &GetParams, now: f64) -> MatrixView {
        let (base, act, away) = self.preset_now(now);
        let ctx = ActionCtx {
            project: p.project.as_ref().map(|x| x.0.clone()),
            plan: p.plan.as_ref().map(|x| x.0.clone()),
            ..ActionCtx::default()
        };
        let time = saman::lock(&self.st).time.clone();
        let owned = self.layers(conn, &ctx, now);
        let layers: Vec<&Matrix> = owned.iter().collect();
        let mut merged: BTreeMap<(Action, Column), Cell> = BTreeMap::new();
        for l in &layers {
            merged.extend(l.cells.iter().map(|(k, c)| (k.clone(), *c)));
        }
        let cells = merged
            .into_iter()
            .map(|((action, column), c)| CellRow {
                action,
                column,
                verdict: c.verdict,
                limit: c.limit,
            })
            .collect();
        let eff = p
            .who
            .as_ref()
            .map(|w| {
                let e = effective(&layers, &Who::from(w));
                Action::ALL
                    .into_iter()
                    .map(|action| EffectiveRow {
                        action,
                        verdict: e.cell(action).verdict,
                        limit: e.cell(action).limit,
                    })
                    .collect()
            })
            .unwrap_or_default();
        MatrixView {
            preset: base,
            active: act,
            away,
            time_presets: time,
            cells,
            effective: eff,
            outside: OutsideCaps {
                never: norn::matrix::OUTSIDE_NEVER.to_vec(),
                ask_at_most: {
                    let mut l = norn::matrix::OUTSIDE_ASK_AT_MOST.to_vec();
                    l.extend(norn::matrix::OUTSIDE_ASK_ON_OTHERS);
                    l
                },
            },
        }
    }

    /// Read the setting from the front's settings (none until the setting is declared: Balanced).
    pub fn refresh(&self, f: &dyn Host) {
        self.refresh_from(f.settings());
    }

    /// [`Self::refresh`] from the settings alone (a session holds those, not the front).
    pub fn refresh_from(&self, settings: &crate::settings::Settings) {
        if let Some((v, _)) = settings.effective("agents.matrix", None) {
            annall::done(self.apply_setting(&v), "matrix_gate");
        }
        let once = settings.current().loaded.values.agents_browser_once_window;
        saman::lock(&self.st).once_window = Some(once);
    }

    /// The preset in force now (the time presets and the away flag applied).
    pub fn active_preset(&self, now: f64) -> Preset {
        self.preset_now(now).1
    }

    /// WHO's effective cells for CTX now, read from the store.
    pub async fn effective_now(
        &self,
        settings: &crate::settings::Settings,
        writer: &crate::coord::Writer,
        who: Who,
        ctx: ActionCtx,
    ) -> Result<Effective, CoordError> {
        self.refresh_from(settings);
        let (g, now) = (self.clone(), now_secs());
        writer
            .db
            .read(move |c| Ok(g.effective_for(c, &who, &ctx, now)))
            .await
    }

    /// The gate for WHO doing A (the matrix as the settings say it now); an Ask makes the card.  A store that fails
    /// asks the user (`Ask(0)`, no card) rather than allow.
    pub async fn decide(
        &self,
        settings: &crate::settings::Settings,
        writer: &crate::coord::Writer,
        who: Who,
        a: Action,
        ctx: ActionCtx,
    ) -> Gate {
        self.refresh_from(settings);
        let (g, now) = (self.clone(), now_secs());
        let system = Caller {
            class: runstav::registry::Class::Agent,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let title = card_title(a, &who, &ctx);
        let mut event = json!({"job": null, "task": null, "kind": "matrix", "title": title});
        if is_browser(a) {
            event["choices"] = json!(browser_choices(a, &ctx, self.once_window()));
            if let Some(b) = card_body(a, &ctx.facts) {
                event["body"] = json!(b);
            }
        }
        let gate = writer
            .write(&system, "coord/matrix-check", move |tx| {
                g.check(tx, &who, a, &ctx, now)
            })
            .await
            .unwrap_or(Gate::Ask(0));
        // the card is announced as every card is (the cockpit and the mirror wait on the event)
        let editors = saman::lock(&self.st).editors.clone();
        if let Gate::Ask(id) = gate
            && id > 0
            && let Some(e) = editors
        {
            event["id"] = json!(id);
            e.broadcast("card", event);
        }
        gate
    }

    /// The `card` event of a matrix card goes to EDITORS' subscribers.
    pub fn announce_to(&self, editors: Arc<crate::settings::agents::Editors>) {
        saman::lock(&self.st).editors = Some(editors);
    }
}

fn store_err(e: CoordError) -> Error {
    Error::new(ErrorCode::Internal, format!("{e:?}"))
}

pub fn now_secs() -> f64 {
    crate::clock::wall_secs()
}

pub async fn get(f: &dyn Host, _: &Caller, p: GetParams) -> Result<MatrixView, Error> {
    f.matrix().refresh(f);
    let now = now_secs();
    let f2 = f.matrix().clone();
    f.writer()
        .db
        .read(move |c| Ok(f2.view(c, &p, now)))
        .await
        .map_err(store_err)
}

pub async fn check_method(f: &dyn Host, _: &Caller, p: CheckParams) -> Result<CheckAnswer, Error> {
    f.matrix().refresh(f);
    let now = now_secs();
    let g = f.matrix().clone();
    let who = Who::from(&p.who);
    let ctx = ActionCtx {
        project: p.project.map(|x| x.0),
        plan: p.plan.map(|x| x.0),
        session: None,
        amount: p.amount,
        facts: Facts::default(),
        own_record: false,
        change: None,
        hidden: false,
        place: None,
        question: None,
    };
    f.writer()
        .db
        .read(move |c| Ok(g.dry(c, &who, p.action, &ctx, now)))
        .await
        .map_err(store_err)
}

pub async fn presence(f: &dyn Host, _: &Caller, p: PresenceParams) -> Result<bool, Error> {
    // the away flag picks the time presets: setting it is a change of `presence`, which the browser sessions' web
    // proxies follow and read their cells again
    f.matrix().set_away(p.away);
    Ok(p.away)
}
