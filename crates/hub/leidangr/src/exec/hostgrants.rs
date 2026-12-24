//! A networked container job's ports of the user's computer (docs/develop/hub.md, "A job asks for a host port"): the
//! job's proxy refuses `host.drgnx.internal:PORT` that no grant opens and says so ([`ProxyEvent::Private`]); this loop
//! has the user asked on a `browser.private` card, and applies the session's grants to the job's proxy live.
//!
//! - **One card per port per job**, whatever the user answers: a refused port, or one whose grant is revoked later, is
//!   not asked again while the job runs.  None once the job ended, none for a job no session started.
//! - **The grant is the session's** (the browser's scopes: once, this session, its plan; never a CIDR or "all
//!   private"): it opens the port for the session's browser and its other jobs too, and the card says so.
//! - **A revoke refuses the next request**: the grants are read again on every change to an answer; connections
//!   already open stay until they end (as in the browser), and the card says that too.
//!
//! The loop has two halves. This one stays with the job's proxy: [`Core`], the pure part (events in, effects out), and
//! [`start`], which runs it. The hub's half ([`CardHub`]) decides, posts the card and reads the grants and the cards.

use crate::clock::Spawned;
use gleipnir::net::host::{Host, Target};
use gleipnir::net::policy::{PrivateGrant, PrivateTarget, RESERVED_HOST};
use gleipnir::net::proxy::{ProxyEvent, WebState};
use hattr::host::Boxed;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

/// The hub's half of the cards of the jobs of its sessions.
pub trait CardHub: Send + Sync + 'static {
    /// The cards of job JOB of session SID; none: the session cannot be read (the hub is going), so nothing is asked.
    fn open(&self, job: &str, sid: &str) -> Option<Box<dyn SessionCards>>;
}

/// The hub's half for one job.
pub trait SessionCards: Send {
    /// Asks for TARGET (`host.drgnx.internal:PORT`): the matrix, the role and a card, all the hub's.
    fn post<'a>(&'a mut self, target: &'a Target) -> Boxed<'a, Posted>;
    /// The session's grants now, and which of the cards OPEN are settled; none: the stores cannot be read, and the
    /// grants stay as they are.
    fn read(&mut self, open: Vec<i64>) -> Boxed<'_, Option<CardRead>>;
    /// Ends at the next change of an answer.
    fn changed(&mut self) -> Boxed<'_, ()>;
    /// How far the followed stores were at the last change (the tests wait on it).
    fn seen(&self) -> u64;
}

/// What [`SessionCards::post`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Posted {
    /// Allowed with no card (a grant came meanwhile): the grants are to be read again.
    Allowed,
    /// The card with this id waits for the user.
    Card(i64),
    /// Refused, or no card could be made: the hub said why in its log.
    Refused,
}

/// What [`SessionCards::read`] answers.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CardRead {
    pub grants: Vec<PrivateGrant>,
    /// Each settled card with the user's answer.
    pub settled: Vec<(i64, bool)>,
}

/// What the loop hears.
#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    /// The job's proxy refused TARGET: a private target no grant opens.
    Private { target: Target },
    /// The card asked for TARGET settled; ALLOW: the user's answer was a yes.
    Settled { target: Target, allow: bool },
    /// The session's `browser.private` grants as they are now (the cell applied).
    GrantsRead(Vec<PrivateGrant>),
    /// The job ended.
    JobEnded,
}

/// What the loop does.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Ask the user for TARGET (`host.drgnx.internal:PORT`) on a card.
    AskCard { target: Target },
    /// The job's proxy's grants from now on: the session's host ports only.
    SetGrants(Vec<PrivateGrant>),
}

/// The loop's state: which ports were asked, and the grants last set.
#[derive(Debug, Default)]
pub struct Core {
    session: bool,
    asked: HashSet<Target>,
    grants: Option<Vec<PrivateGrant>>,
    ended: bool,
}

impl Core {
    /// SESSION: a session started the job (a user's job asks nothing).
    pub fn new(session: bool) -> Core {
        Core {
            session,
            ..Core::default()
        }
    }

    pub fn step(&mut self, ev: Ev) -> Vec<Effect> {
        if self.ended {
            return Vec::new();
        }
        match ev {
            Ev::Private { target } => {
                if !self.session || !host_port(&target) || !self.asked.insert(target.clone()) {
                    return Vec::new();
                }
                vec![Effect::AskCard { target }]
            }
            Ev::Settled { target, allow } => {
                tracing::debug!(%target, allow, "a job's host-port card settled");
                Vec::new()
            }
            Ev::GrantsRead(gs) => {
                let mine: Vec<PrivateGrant> = gs
                    .into_iter()
                    .filter(|g| matches!(&g.target, PrivateTarget::HostPort(t) if host_port(t)))
                    .collect();
                if self.grants.as_ref() == Some(&mine) {
                    return Vec::new();
                }
                self.grants = Some(mine.clone());
                vec![Effect::SetGrants(mine)]
            }
            Ev::JobEnded => {
                self.ended = true;
                Vec::new()
            }
        }
    }
}

/// Whether T is a port of the user's computer by its one name (`host.drgnx.internal:PORT`).
fn host_port(t: &Target) -> bool {
    matches!(&t.host, Host::Name(n) if n == RESERVED_HOST)
}

/// Job JOB's loop for session SID: the session's grants are read and set on WEB before this returns (so a port the
/// session was granted is open from the job's first request), then EVENTS (the job's proxy's) become cards.  Answers
/// the loop's task (abort it when the job ends), its step count (events; the tests wait on it) and how far the followed
/// stores were when it last read the grants ([`SessionCards::seen`]; the tests wait on it too).  When the session
/// cannot be read (the hub is going) nothing is asked: its events are drained.
pub async fn start(
    hub: &dyn CardHub,
    job: &str,
    sid: &str,
    web: Arc<WebState>,
    mut events: mpsc::Receiver<ProxyEvent>,
) -> (Spawned<()>, watch::Receiver<u64>, watch::Receiver<u64>) {
    let (steps_tx, steps) = watch::channel(0);
    let (seen_tx, seen) = watch::channel(0);
    let Some(cards) = hub.open(job, sid) else {
        let task = crate::clock::spawn_untracked(module_path!(), async move {
            while events.recv().await.is_some() {}
        });
        return (task, steps, seen);
    };
    let mut a = Asker {
        hub: cards,
        web,
        core: Core::new(true),
        cards: BTreeMap::new(),
        steps: steps_tx,
        seen: seen_tx,
    };
    a.reload().await;
    a.seen.send_replace(a.hub.seen());
    let task = crate::clock::spawn("exec:host-grant-cards", run(a, events));
    (task, steps, seen)
}

struct Asker {
    hub: Box<dyn SessionCards>,
    web: Arc<WebState>,
    core: Core,
    /// The open cards, each with the port it asks for.
    cards: BTreeMap<i64, Target>,
    steps: watch::Sender<u64>,
    seen: watch::Sender<u64>,
}

async fn run(mut a: Asker, mut rx: mpsc::Receiver<ProxyEvent>) {
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(ProxyEvent::Private { asked, .. }) => {
                    let effects = a.core.step(Ev::Private { target: asked });
                    a.apply(effects).await;
                }
                Some(_) => {}
                None => {
                    a.core.step(Ev::JobEnded);
                    return;
                }
            },
            // a change or a resync alike: the grants are read from the stores again, and `seen` says how far
            () = a.hub.changed() => {
                a.reload().await;
                a.seen.send_replace(a.hub.seen());
                continue;
            }
        }
        a.steps.send_modify(|n| *n += 1);
    }
}

impl Asker {
    /// Carries out EFFECTS; an ask the hub allowed without a card reads the grants again (until none does).
    async fn apply(&mut self, mut effects: Vec<Effect>) {
        loop {
            let mut again = false;
            for e in effects {
                match e {
                    Effect::AskCard { target } => match self.hub.post(&target).await {
                        Posted::Allowed => again = true,
                        Posted::Card(id) => {
                            self.cards.insert(id, target);
                        }
                        Posted::Refused => {}
                    },
                    Effect::SetGrants(gs) => self.web.set_grants(gs),
                }
            }
            if !again {
                return;
            }
            effects = self.read().await;
        }
    }

    /// The session's grants and the open cards, read again: settled cards and the grants go through the core.
    async fn reload(&mut self) {
        let effects = self.read().await;
        self.apply(effects).await;
    }

    /// What [`Asker::reload`] reads, as the core's effects.
    async fn read(&mut self) -> Vec<Effect> {
        let open: Vec<i64> = self.cards.keys().copied().collect();
        let Some(read) = self.hub.read(open).await else {
            return Vec::new();
        };
        let mut effects = Vec::new();
        for (id, allow) in read.settled {
            if let Some(target) = self.cards.remove(&id) {
                effects.extend(self.core.step(Ev::Settled { target, allow }));
            }
        }
        effects.extend(self.core.step(Ev::GrantsRead(read.grants)));
        effects
    }
}
