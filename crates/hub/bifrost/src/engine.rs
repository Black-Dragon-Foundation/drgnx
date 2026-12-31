//! The forwarding engine (design §5.6; the plan's calls 11 and 15), which replaced the Lisp gateway's handling,
//! trying of chain steps, upstream byte counting and spend recording.
//!
//! [`Gateway::handle`] takes one request from a listener (`listen`):
//!
//! 1. [`admit::head`] on the head alone; a refusal answers at once and drains up to 64 KiB of the unread body before
//!    the connection closes (A-25);
//! 2. an agent whose job has a budget: [`Ledger::spent`] `>=` the budget is a [`GatewayEvent::Budget`] and 429;
//! 3. the body, at most 32 MiB;
//! 4. the route:
//!    - an agent's chain, step by step: a step that cannot be used is skipped with its reason (and
//!      [`GatewayEvent::NeedKeys`] for a missing key); a step whose provider gives no head, or a fallback status
//!      ([`FALLBACK_STATUSES`], 5xx) while another step remains, moves on with [`GatewayEvent::Fallback`]; the first
//!      head that is not moved on from **starts** the answer, and nothing falls back after that. No step left: 502
//!      with every `P: WHY`;
//!    - the editor's one provider, passed through: its body as it came, no budget, no fallback;
//! 5. a started answer streams chunk by chunk through the usage scanner. When it ends, or the client hangs up (which
//!    drops the upstream body and so its connection), one spend row is recorded, then a [`GatewayEvent::Request`],
//!    then a [`GatewayEvent::Budget`] if the job's total reached its budget.
//!
//! The spend row is written by a guard's `Drop`, armed when a request is sent and disarmed when the engine moves on
//! from it, so every answered request records exactly one row (status 0 when the client left before the head), and a
//! skipped or abandoned step none.
//!
//! A key is read from [`Keys`] per attempt and goes only into the upstream request's sensitive header
//! (`rewrite::headers`). Logs carry provider ids and statuses, never a key or a token.
//!
//! A [`Tap`] ([`Gateway::set_tap`]; a recording's) sees each sent attempt: its body (and the client's, when rewritten)
//! with every held key scrubbed, its headers without the sensitive ones, then its head, each chunk as read from
//! upstream and its [`End`]. It is ended before the upstream body is dropped.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use stund::Instant;

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_TYPE, EXPECT, RETRY_AFTER};
use http::request::Parts;
use http::{HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use secrecy::SecretString;
use tokio::sync::mpsc;

use crate::admit::{self, MAX_BODY, Refusal, Registry, Route};
use crate::budget::{self, Price};
use crate::keys::Keys;
use crate::rewrite;
use crate::rewrite::ClearPolicy;
use crate::upstream::Upstream;
use crate::usage::Scanner;
use crate::{Kind, ListenerId, Provider, Registration, Step, Wire};

/// A boxed, sendable future (the [`Ledger`]'s calls).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The error type of an answer's body.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// An answer's body: a refusal, a gateway error, or a provider's stream.
pub type ReplyBody = UnsyncBoxBody<Bytes, BoxError>;

/// The statuses (besides 5xx) after which the next step is tried, while one remains.
pub const FALLBACK_STATUSES: [u16; 5] = [401, 402, 408, 409, 429];

/// How often, at most, [`GatewayEvent::NeedKeys`] names the same provider.
pub const NEED_KEYS_EVERY: Duration = Duration::from_secs(60);

/// How much of a refused request's unread body is read before the connection closes (A-25), and for how long.
pub const DRAIN_MAX: usize = 64 * 1024;
pub const DRAIN_FOR: Duration = Duration::from_secs(2);

/// One completed request, for the `spend` table. `job` is none and `agent` is `editor` on the editor's route.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpendRow {
    pub job: Option<String>,
    pub task: Option<String>,
    pub agent: Option<String>,
    pub provider: String,
    /// The step's model (none: the request's own, and always none on the editor's route).
    pub model: Option<String>,
    pub input: u64,
    pub output: u64,
    pub cost: f64,
    /// The provider's status, or 0 when the client left before the head.
    pub status: u16,
}

/// What the gateway tells its caller, on the channel given to [`Gateway::new`].
#[derive(Debug, Clone, PartialEq)]
pub enum GatewayEvent {
    /// A request completed; its row was recorded first.
    Request(SpendRow),
    /// Step `from` was passed over for `to`, because of `why`.
    Fallback {
        agent: Option<String>,
        from: String,
        to: String,
        why: String,
    },
    /// Job `job` has spent its budget: on a refusal, and after the request that reached it.
    Budget {
        job: String,
        spent: f64,
        budget: f64,
    },
    /// A request needed these providers' keys, which the hub does not hold (at most once a minute per provider).
    NeedKeys { providers: Vec<String> },
    /// The provider cleared old tool results out of the context of SESSION's request (`applied_edits`): what the hub
    /// sent that session earlier may not be in its context any more.
    ToolResultsCleared { session: String },
    /// A request of SESSION carried TOKENS of input (the new input, the cache read and the cache write) while the
    /// clearing trigger is TRIGGER tokens: the session's turn core decides whether to tell the agent (sent only while
    /// clearing is on).
    ContextInput {
        session: String,
        tokens: u64,
        trigger: u32,
    },
}

/// The spend store: the caller's (`work.db`'s `spend` table in the hub).
pub trait Ledger: Send + Sync {
    /// What job `job` has spent so far (USD).
    fn spent(&self, job: &str) -> BoxFuture<'_, Result<f64, String>>;
    /// Record one completed request. Failures are the ledger's to log; the gateway goes on.
    fn record(&self, row: SpendRow) -> BoxFuture<'_, ()>;
    /// The USD limit that the user set over `job` and what was spent under it, when that limit is used up. A
    /// registration's budget is what was left to it, so a refusal must not name that figure.
    fn cap(&self, _job: &str) -> Option<(f64, f64)> {
        None
    }
}

/// One attempt as it goes upstream, for a [`Tap`]. Every held key in `body` and `client` is already `$SECRET`
/// ([`Keys::scrub`]), and `headers` leaves out the sensitive ones (the provider's auth header).
pub struct Sent<'a> {
    pub provider: &'a str,
    /// The session the request is for: the one whose socket it came in on, else the job a loopback registration is
    /// booked under (a session's own id when it has no job); none for the editor.
    pub session: Option<&'a str>,
    /// The client's path: an agent's target (`/v1/messages…`), the editor's REST (`/chat/completions`).
    pub path: &'a str,
    /// This attempt's step, from 1, of `of` steps (the editor's: 1 of 1).
    pub attempt: usize,
    pub of: usize,
    pub headers: Vec<(String, String)>,
    /// The body sent (after the rewrite).
    pub body: &'a [u8],
    /// The client's body, when the rewrite changed it.
    pub client: Option<&'a [u8]>,
    pub at: Instant,
}

/// How an attempt's answer ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// To its end; also a head the gateway moved on from (its body is not read).
    Complete,
    /// The provider gave no head, or broke off the body.
    Dropped,
    /// The client hung up after `chunk` chunks were passed on.
    ClientLeft { chunk: usize },
}

/// What sees every attempt the gateway sends (a recording, docs/develop/recordings.md): one [`Tap::begin`] per sent
/// request, then its head, its chunks as read from upstream, and its end. A dropped [`Exchange`] that was never ended
/// is an attempt the hub stopped with.
pub trait Tap: Send + Sync {
    fn begin(&self, sent: Sent<'_>) -> Box<dyn Exchange>;
}

/// One attempt a [`Tap`] follows. Chunks are key-scrubbed like the body.
pub trait Exchange: Send {
    fn head(&mut self, at: Instant, status: u16, headers: &http::HeaderMap);
    fn chunk(&mut self, at: Instant, data: &[u8]);
    fn end(self: Box<Self>, at: Instant, end: End);
}

/// An exchange being followed while its answer streams.
struct Tapped {
    x: Box<dyn Exchange>,
    keys: Arc<RwLock<Keys>>,
    chunks: usize,
}

/// When a provider's missing keys were last named: a [`stund::Pace`] on the event, not a cache of anything.
type Told = stund::Pace;

/// The gateway: what every listener of one hub shares.
pub struct Gateway {
    registry: Arc<dyn Registry>,
    providers: Arc<RwLock<BTreeMap<String, Provider>>>,
    keys: Arc<RwLock<Keys>>,
    ledger: Arc<dyn Ledger>,
    events: mpsc::UnboundedSender<GatewayEvent>,
    upstream: Upstream,
    /// Provider id → when [`GatewayEvent::NeedKeys`] last named it.
    told: Mutex<HashMap<String, Told>>,
    /// Request body bytes taken, and provider body bytes passed on, since start ([`Gateway::traffic`]).
    bytes_in: AtomicU64,
    bytes_out: Arc<AtomicU64>,
    /// What sees every attempt, once set ([`Gateway::set_tap`]).
    tap: std::sync::OnceLock<Arc<dyn Tap>>,
    /// The requests sent whose [`GatewayEvent::Request`] is not sent yet (test-hooks: [`Gateway::in_flight`]).
    #[cfg(feature = "test-hooks")]
    in_flight: InFlight,
    /// The spend rows being committed, by job ([`Pending`]).
    pending: Arc<Pending>,
    /// A recording's cap over every registration ([`Gateway::set_run_budget`]).
    run_budget: Arc<RunBudget>,
    /// The rule for old tool results, as the settings say it now: the caller's, written when a setting changes (the same
    /// shape as `providers`), never read from anywhere else.
    clearing: Arc<RwLock<Option<ClearPolicy>>>,
}

/// A run-wide cap and what the requests sent have cost: one writer of the sum ([`Spend`]'s drop), added at once and not
/// in the commit task, so the next request finds it.
#[derive(Default)]
struct RunBudget {
    limit: std::sync::OnceLock<f64>,
    /// The sum, in millionths of a USD.
    spent_micro: AtomicU64,
}

impl RunBudget {
    fn add(&self, usd: f64) {
        if self.limit.get().is_some() && usd > 0.0 {
            self.spent_micro
                .fetch_add((usd * 1e6).round() as u64, Ordering::SeqCst);
        }
    }

    /// The cap and the sum, when the cap is reached.
    fn reached(&self) -> Option<f64> {
        let limit = *self.limit.get()?;
        let spent = self.spent_micro.load(Ordering::SeqCst) as f64 / 1e6;
        budget::over(spent, limit).then_some(limit)
    }
}

/// How many requests the gateway sent whose [`GatewayEvent::Request`] (and [`GatewayEvent::Budget`]) is not sent yet
/// (test-hooks).  A request counts from its send to the event, so a test that waits for zero has every event of the
/// requests it saw answered in the channel: the hub's barrier waits for it.
#[cfg(feature = "test-hooks")]
#[derive(Clone, Default)]
pub struct InFlight(Arc<std::sync::atomic::AtomicUsize>);

#[cfg(feature = "test-hooks")]
impl InFlight {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    fn count(&self) -> Counted {
        self.0.fetch_add(1, Ordering::SeqCst);
        Counted(self.0.clone())
    }
}

/// The spend rows being committed, by job: a request's budget check waits for those of its job, so one that comes
/// between an answer and its row's commit (a group commit's ~10 ms) is judged with that spend, not without it.
#[derive(Default)]
struct Pending {
    jobs: Mutex<HashMap<String, usize>>,
    done: tokio::sync::Notify,
    /// How many checks wait now.
    waiting: std::sync::atomic::AtomicUsize,
}

/// A spend row of JOB being committed, until this is dropped.
struct Committing {
    pending: Arc<Pending>,
    job: String,
}

impl Pending {
    fn begin(self: &Arc<Self>, job: &str) -> Committing {
        *saman::lock(&self.jobs).entry(job.to_owned()).or_default() += 1;
        Committing {
            pending: self.clone(),
            job: job.to_owned(),
        }
    }

    /// Return once no spend row of JOB is being committed.
    async fn settled(&self, job: &str) {
        loop {
            let note = self.done.notified();
            let mut note = std::pin::pin!(note);
            note.as_mut().enable();
            let busy = saman::lock(&self.jobs).get(job).is_some_and(|n| *n > 0);
            if !busy {
                return;
            }
            self.waiting.fetch_add(1, Ordering::SeqCst);
            note.await;
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for Committing {
    fn drop(&mut self) {
        {
            let mut jobs = saman::lock(&self.pending.jobs);
            if let Some(n) = jobs.get_mut(&self.job) {
                *n -= 1;
                if *n == 0 {
                    jobs.remove(&self.job);
                }
            }
        }
        self.pending.done.notify_waiters();
    }
}

/// One request counted in [`InFlight`] until this is dropped.
#[cfg(feature = "test-hooks")]
struct Counted(Arc<std::sync::atomic::AtomicUsize>);

#[cfg(feature = "test-hooks")]
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What one step came to.
enum Attempt {
    /// The answer: a provider's (started) or the gateway's own.
    Answer(Response<ReplyBody>),
    /// Move on to the next step, for this reason.
    Next(String),
}

impl Gateway {
    pub fn new(
        registry: Arc<dyn Registry>,
        providers: Arc<RwLock<BTreeMap<String, Provider>>>,
        keys: Arc<RwLock<Keys>>,
        ledger: Arc<dyn Ledger>,
        events: mpsc::UnboundedSender<GatewayEvent>,
        upstream: Upstream,
        clearing: Arc<RwLock<Option<ClearPolicy>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry,
            providers,
            keys,
            ledger,
            events,
            upstream,
            told: Mutex::new(HashMap::new()),
            pending: Arc::new(Pending::default()),
            run_budget: Arc::new(RunBudget::default()),
            bytes_in: AtomicU64::new(0),
            bytes_out: Arc::new(AtomicU64::new(0)),
            tap: std::sync::OnceLock::new(),
            #[cfg(feature = "test-hooks")]
            in_flight: InFlight::default(),
            clearing,
        })
    }

    /// A run-wide budget of USD: every registration's spend counts against it, and a request once the sum is at or past it
    /// is refused with the reason `recording cap`.
    pub fn set_run_budget(&self, usd: f64) {
        if self.run_budget.limit.set(usd).is_err() {
            tracing::warn!("gateway: the run budget is set already; the second is ignored");
        }
    }

    /// How many budget checks wait for a spend row of their job to commit now.
    pub fn spend_waiting(&self) -> usize {
        self.pending.waiting.load(Ordering::SeqCst)
    }

    /// Every attempt from now on is shown to TAP (once; a second tap is refused and logged).
    pub fn set_tap(&self, tap: Arc<dyn Tap>) {
        if self.tap.set(tap).is_err() {
            tracing::warn!("gateway: a second tap was refused");
        }
    }

    /// The tap's exchange for a request about to go to PROVIDER, when a tap is set.
    #[allow(clippy::too_many_arguments)]
    fn tap_begin(
        &self,
        headers: &http::HeaderMap,
        body: &[u8],
        client: Option<&[u8]>,
        provider: &str,
        reg: &Registration,
        path: &str,
        (attempt, of): (usize, usize),
    ) -> Option<Tapped> {
        let tap = self.tap.get()?;
        let keys = read(&self.keys);
        let client = client.filter(|c| *c != body).map(|c| keys.scrub(c));
        let body = keys.scrub(body);
        let headers = headers
            .iter()
            .filter(|(_, v)| !v.is_sensitive())
            .map(|(n, v)| {
                (
                    n.as_str().to_owned(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let session = match &reg.listener {
            ListenerId::Session(sid) => Some(sid.as_str()),
            ListenerId::Loopback => reg.job.as_deref(),
        };
        let x = tap.begin(Sent {
            provider,
            session,
            path,
            attempt,
            of,
            headers,
            body: &body,
            client: client.as_deref(),
            at: Instant::now(),
        });
        Some(Tapped {
            x,
            keys: self.keys.clone(),
            chunks: 0,
        })
    }

    /// The requests sent whose events are not sent yet (test-hooks).
    #[cfg(feature = "test-hooks")]
    pub fn in_flight(&self) -> InFlight {
        self.in_flight.clone()
    }

    /// The bytes taken from clients' request bodies and passed on from providers' bodies since start (the hub's
    /// `status`).
    pub fn traffic(&self) -> (u64, u64) {
        (
            self.bytes_in.load(Ordering::Relaxed),
            self.bytes_out.load(Ordering::Relaxed),
        )
    }

    /// Answer one request that came in on listener `on` (`port`: the loopback listener's, for its `Host` check).
    pub async fn handle(
        self: Arc<Self>,
        req: Request<Incoming>,
        on: ListenerId,
        port: u16,
    ) -> Response<ReplyBody> {
        let (parts, incoming) = req.into_parts();
        let admitted = admit::head(&parts, &on, port, &*self.registry, &read(&self.providers));
        let admitted = match admitted {
            Ok(a) => a,
            Err(r) => return refuse(&r, &parts, incoming),
        };
        let reg = admitted.registration;

        if let Some(limit) = self.run_budget.reached() {
            let r = Refusal::new(
                429,
                "budget_exceeded",
                format!("the recording cap ({limit} USD) is spent"),
            );
            return refuse(&r, &parts, incoming);
        }

        if let (Some(job), Some(limit)) = (&reg.job, reg.budget) {
            // a row of this job still being committed counts: the request that comes between an answer and its row
            // is judged with that spend
            self.pending.settled(job).await;
            match self.ledger.spent(job).await {
                Ok(spent) if budget::over(spent, limit) => {
                    self.emit(GatewayEvent::Budget {
                        job: job.clone(),
                        spent,
                        budget: limit,
                    });
                    let words = match self.ledger.cap(job) {
                        // to six places: a sum of prices has a long tail
                        Some((cap, used)) => format!(
                            "the job's budget ({cap} USD) is spent: {} USD has been spent",
                            (used * 1e6).round() / 1e6
                        ),
                        None if limit <= 0.0 => "the job's budget is spent".to_owned(),
                        None => format!("the job's budget ({limit} USD) is spent"),
                    };
                    let r = Refusal::new(429, "budget_exceeded", words);
                    return refuse(&r, &parts, incoming);
                }
                Ok(_) => {}
                Err(e) => {
                    let r = Refusal::new(500, "api_error", format!("the gateway failed: {e}"));
                    return refuse(&r, &parts, incoming);
                }
            }
        }

        let mut incoming = incoming;
        let body = match Limited::new(&mut incoming, MAX_BODY as usize)
            .collect()
            .await
        {
            Ok(collected) => {
                let body = collected.to_bytes();
                self.bytes_in
                    .fetch_add(body.len() as u64, Ordering::Relaxed);
                body
            }
            // answered like every refusal: the unread rest (up to the drain's limit) is read before the connection
            // closes, so a client still sending is not reset under its answer
            Err(e) if e.downcast_ref::<LengthLimitError>().is_some() => {
                let r = Refusal::new(
                    413,
                    "invalid_request_error",
                    "the request body is over 32 MiB",
                );
                return refuse(&r, &parts, incoming);
            }
            Err(_) => {
                return answer(
                    &Refusal::new(400, "invalid_request_error", "the request cannot be taken"),
                    true,
                );
            }
        };

        match admitted.route {
            Route::Chain(wire) => self.chain(&parts, body, &reg, wire).await,
            Route::Provider { id, rest } => self.editor(&parts, body, &reg, &id, &rest).await,
        }
    }

    /// An agent's request of WIRE along its chain.  A Responses request goes only to the steps whose provider speaks
    /// it (a Messages-only step is passed over, not tried); none: 400 with the reason, before any provider is asked.
    async fn chain(
        &self,
        parts: &Parts,
        body: Bytes,
        reg: &Registration,
        wire: Wire,
    ) -> Response<ReplyBody> {
        let target = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
        let steps: Vec<&Step> = match wire {
            Wire::Messages => reg.chain.iter().collect(),
            Wire::Responses => {
                let providers = read(&self.providers);
                reg.chain
                    .iter()
                    .filter(|s| {
                        providers
                            .get(&s.provider)
                            .is_some_and(|p| p.wires.responses)
                    })
                    .collect()
            }
        };
        if steps.is_empty() {
            return answer(
                &Refusal::new(
                    400,
                    "invalid_request_error",
                    "no provider of this agent's chain speaks the Responses API",
                ),
                false,
            );
        }
        let mut reasons = Vec::new();
        for (i, step) in steps.iter().copied().enumerate() {
            let next = steps.get(i + 1);
            match self
                .attempt(
                    parts,
                    &body,
                    reg,
                    step,
                    (target, wire),
                    (i + 1, steps.len()),
                )
                .await
            {
                Attempt::Answer(answer) => return answer,
                Attempt::Next(why) => {
                    if let Some(next) = next {
                        self.emit(GatewayEvent::Fallback {
                            agent: reg.agent.clone(),
                            from: step.provider.clone(),
                            to: next.provider.clone(),
                            why: why.clone(),
                        });
                    }
                    reasons.push(format!("{}: {why}", step.provider));
                }
            }
        }
        answer(
            &Refusal::new(
                502,
                "api_error",
                format!("no provider answered: {}", reasons.join("; ")),
            ),
            false,
        )
    }

    /// One step of a chain, step N.0 of N.1. The chain's literal last step's provider's refusal is the answer (A-27).
    async fn attempt(
        &self,
        parts: &Parts,
        body: &Bytes,
        reg: &Registration,
        step: &Step,
        (target, wire): (&str, Wire),
        n: (usize, usize),
    ) -> Attempt {
        let last = n.0 == n.1;
        let id = step.provider.as_str();
        let Some(provider) = read(&self.providers).get(id).cloned() else {
            return Attempt::Next("not configured".into());
        };
        if !provider.wires.has(wire) {
            return Attempt::Next("the gateway cannot carry it".into());
        }
        let request = {
            let keys = read(&self.keys);
            let key = keys.get(id);
            if provider.needs_key() && key.is_none() {
                self.need_keys(id);
                return Attempt::Next("no key".into());
            }
            let uri = match rewrite::upstream_uri(&provider.base, target) {
                Ok(uri) => uri,
                Err(e) => return Attempt::Next(format!("cannot send ({})", e.message())),
            };
            let body = match rewrite::body(
                body.clone(),
                step.model.as_deref(),
                reg.openrouter.as_ref(),
                target,
                id,
            ) {
                Ok(body) => body,
                // the restrictions cannot be applied: refused, sent to no provider
                Err(r) => return Attempt::Answer(answer(&r, false)),
            };
            // old tool results of a hub-run agent: the provider clears them, or the gateway masks them
            let (body, beta) = match read(&self.clearing).as_ref() {
                Some(policy) => {
                    rewrite::clearing(body, policy, provider.kind == Kind::Anthropic, target)
                }
                None => (body, false),
            };
            let sent = body.clone();
            match upstream_request(parts, &provider, key, uri, body, Some(wire)) {
                Ok(mut request) => {
                    if beta {
                        rewrite::add_beta(request.headers_mut(), rewrite::CONTEXT_BETA);
                    }
                    (request, sent)
                }
                Err(why) => return Attempt::Next(why),
            }
        };
        let (request, sent) = request;
        let mut tapped = self.tap_begin(
            request.headers(),
            &sent,
            Some(&body[..]),
            id,
            reg,
            target,
            n,
        );

        let mut spend = self.spend(reg, id, step.model.clone(), provider.price);
        tracing::debug!(provider = id, "gateway: forwarding an agent's request");
        match self.upstream.send(request).await {
            Err(e) => {
                spend.disarm();
                if let Some(t) = tapped {
                    t.x.end(Instant::now(), End::Dropped);
                }
                Attempt::Next(format!("no answer ({e})"))
            }
            Ok(response) => {
                let status = response.status().as_u16();
                if let Some(t) = &mut tapped {
                    t.x.head(Instant::now(), status, response.headers());
                }
                if !last && falls_back(status) {
                    spend.disarm();
                    if let Some(t) = tapped {
                        t.x.end(Instant::now(), End::Complete);
                    }
                    return Attempt::Next(format!("HTTP {status}"));
                }
                spend.status = status;
                Attempt::Answer(relay(response, spend, self.bytes_out.clone(), tapped))
            }
        }
    }

    /// The editor's request: provider `id` only, at `rest`, its body as it came (call 15).
    async fn editor(
        &self,
        parts: &Parts,
        body: Bytes,
        reg: &Registration,
        id: &str,
        rest: &str,
    ) -> Response<ReplyBody> {
        let failed = |why: String| {
            answer(
                &Refusal::new(
                    502,
                    "api_error",
                    format!("no provider answered: {id}: {why}"),
                ),
                false,
            )
        };
        let Some(provider) = read(&self.providers).get(id).cloned() else {
            return answer(
                &Refusal::new(404, "not_found_error", "no such provider in the drgnx hub"),
                false,
            );
        };
        let request = {
            let keys = read(&self.keys);
            let key = keys.get(id);
            if provider.needs_key() && key.is_none() {
                self.need_keys(id);
                return answer(
                    &Refusal::new(
                        503,
                        "api_error",
                        format!("no key for {id} in the drgnx hub"),
                    ),
                    false,
                );
            }
            let uri = match rewrite::provider_uri(&provider.base, rest) {
                Ok(uri) => uri,
                Err(e) => return failed(format!("cannot send ({})", e.message())),
            };
            match upstream_request(parts, &provider, key, uri, body.clone(), None) {
                Ok(request) => request,
                Err(why) => return failed(why),
            }
        };
        let mut tapped = self.tap_begin(request.headers(), &body, None, id, reg, rest, (1, 1));

        let mut spend = self.spend(reg, id, None, provider.price);
        tracing::debug!(provider = id, "gateway: forwarding an editor's request");
        match self.upstream.send(request).await {
            Err(e) => {
                spend.disarm();
                if let Some(t) = tapped {
                    t.x.end(Instant::now(), End::Dropped);
                }
                failed(format!("no answer ({e})"))
            }
            Ok(response) => {
                spend.status = response.status().as_u16();
                if let Some(t) = &mut tapped {
                    t.x.head(Instant::now(), spend.status, response.headers());
                }
                relay(response, spend, self.bytes_out.clone(), tapped)
            }
        }
    }

    /// An armed spend guard for a request to provider `id`.
    fn spend(
        &self,
        reg: &Registration,
        id: &str,
        model: Option<String>,
        price: Option<Price>,
    ) -> Spend {
        Spend {
            row: SpendRow {
                job: reg.job.clone(),
                task: reg.task.clone(),
                agent: reg.agent.clone(),
                provider: id.to_owned(),
                model,
                ..SpendRow::default()
            },
            status: 0,
            price,
            budget: reg.budget,
            session: match &reg.listener {
                ListenerId::Session(sid) => Some(sid.clone()),
                ListenerId::Loopback => reg.job.clone(),
            },
            trigger: read(&self.clearing)
                .as_ref()
                .map_or(0, |p| p.trigger_tokens),
            scanner: Scanner::new(),
            ledger: self.ledger.clone(),
            events: self.events.clone(),
            pending: self.pending.clone(),
            run_budget: self.run_budget.clone(),
            armed: true,
            #[cfg(feature = "test-hooks")]
            counted: Some(self.in_flight.count()),
        }
    }

    /// [`GatewayEvent::NeedKeys`] for `id`, unless it was named within [`NEED_KEYS_EVERY`].
    fn need_keys(&self, id: &str) {
        let now = Instant::now();
        {
            let mut told = saman::lock(&self.told);
            if told.get(id).is_some_and(|t| !t.ready(now, NEED_KEYS_EVERY)) {
                return;
            }
            told.insert(id.to_owned(), Told::sent_at(now));
        }
        self.emit(GatewayEvent::NeedKeys {
            providers: vec![id.to_owned()],
        });
    }

    fn emit(&self, event: GatewayEvent) {
        // the receiver gone means the hub is stopping; nothing to tell
        saman::delivered(self.events.send(event), "gateway event");
    }
}

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// 5xx, or one of [`FALLBACK_STATUSES`].
fn falls_back(status: u16) -> bool {
    status >= 500 || FALLBACK_STATUSES.contains(&status)
}

/// The upstream request: the client's method, `uri`, the forwarded headers of WIRE (an agent's; none: the editor's)
/// with `key`, `body`.
fn upstream_request(
    parts: &Parts,
    provider: &Provider,
    key: Option<&SecretString>,
    uri: Uri,
    body: Bytes,
    wire: Option<Wire>,
) -> Result<Request<Full<Bytes>>, String> {
    let mut request = Request::builder()
        .method(parts.method.clone())
        .uri(uri)
        .body(Full::new(body))
        .map_err(|e| format!("cannot send ({e})"))?;
    *request.headers_mut() = rewrite::headers(parts, provider, key, wire);
    Ok(request)
}

/// The gateway's own error answer after the body was read; `close` ends the connection after it.
fn answer(r: &Refusal, close: bool) -> Response<ReplyBody> {
    let body = Full::new(r.body())
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() =
        StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if close {
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// A refusal before the body was read: the answer, then up to [`DRAIN_MAX`] of the body is read (and dropped) before
/// the connection closes, so the client is not reset while it still sends (A-25). A client that waits for
/// `100 Continue` has sent no body, and none is invited.
fn refuse(r: &Refusal, parts: &Parts, incoming: Incoming) -> Response<ReplyBody> {
    let unread =
        (!incoming.is_end_stream() && !parts.headers.contains_key(EXPECT)).then_some(incoming);
    let drain = Drain {
        first: Some(r.body()),
        unread,
        taken: 0,
        until: Box::pin(stund::sleep(DRAIN_FOR)),
    };
    let mut response = answer(r, true);
    *response.body_mut() = drain.boxed_unsync();
    response
}

/// A refusal's body: its bytes, then the request's unread body read and dropped (chunked, so the answer's end is the
/// drain's).
struct Drain {
    first: Option<Bytes>,
    unread: Option<Incoming>,
    taken: usize,
    until: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Body for Drain {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if let Some(bytes) = this.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(bytes))));
        }
        while let Some(unread) = &mut this.unread {
            if this.taken >= DRAIN_MAX || this.until.as_mut().poll(cx).is_ready() {
                this.unread = None;
                break;
            }
            match Pin::new(unread).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(frame))) => {
                    this.taken += frame.data_ref().map_or(0, Bytes::len);
                }
                Poll::Ready(Some(Err(_)) | None) => this.unread = None,
            }
        }
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_none() && self.unread.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        match (&self.first, &self.unread) {
            (Some(bytes), None) => SizeHint::with_exact(bytes.len() as u64),
            (None, None) => SizeHint::with_exact(0),
            _ => SizeHint::default(),
        }
    }
}

/// A started answer: the provider's status, `Content-Type` (default `application/json`) and `Retry-After`, then its
/// body chunk by chunk through the scanner; `out` counts the bytes passed on.
fn relay(
    response: Response<Incoming>,
    spend: Spend,
    out: Arc<AtomicU64>,
    tap: Option<Tapped>,
) -> Response<ReplyBody> {
    let (head, upstream) = response.into_parts();
    let body = Relay {
        upstream,
        spend: Some(spend),
        out,
        tap,
    };
    let mut out = Response::new(body.boxed_unsync());
    *out.status_mut() = head.status;
    let content_type = head
        .headers
        .get(CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    out.headers_mut().insert(CONTENT_TYPE, content_type);
    if let Some(retry_after) = head.headers.get(RETRY_AFTER) {
        out.headers_mut().insert(RETRY_AFTER, retry_after.clone());
    }
    out
}

/// The provider's body on its way to the client. Dropped (the client hung up) or ended, it drops the upstream body,
/// which ends the upstream connection, and its spend guard, which records the row. A tap's exchange is ended first.
struct Relay {
    upstream: Incoming,
    spend: Option<Spend>,
    out: Arc<AtomicU64>,
    tap: Option<Tapped>,
}

impl Relay {
    fn end_tap(&mut self, end: End) {
        if let Some(t) = self.tap.take() {
            t.x.end(Instant::now(), end);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let chunk = self.tap.as_ref().map_or(0, |t| t.chunks);
        self.end_tap(End::ClientLeft { chunk });
    }
}

impl Body for Relay {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        loop {
            match ready!(Pin::new(&mut this.upstream).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    // trailers are not passed on
                    if let Ok(data) = frame.into_data() {
                        this.out.fetch_add(data.len() as u64, Ordering::Relaxed);
                        if let Some(spend) = &mut this.spend {
                            spend.scanner.feed(&data);
                        }
                        if let Some(t) = &mut this.tap {
                            let seen = read(&t.keys).scrub(&data).into_owned();
                            t.x.chunk(Instant::now(), &seen);
                            t.chunks += 1;
                        }
                        // a body of known length ends with its last frame: the client polls no more
                        if this.upstream.is_end_stream() {
                            this.end_tap(End::Complete);
                            // the row is counted pending before the client can see the answer end: a request that
                            // follows at once finds it (the guard's drop records it)
                            this.spend = None;
                        }
                        return Poll::Ready(Some(Ok(Frame::data(data))));
                    }
                }
                Some(Err(e)) => {
                    // the provider broke off: the client sees a cut answer; what was counted is recorded
                    this.end_tap(End::Dropped);
                    this.spend = None;
                    return Poll::Ready(Some(Err(e.into())));
                }
                None => {
                    this.end_tap(End::Complete);
                    this.spend = None;
                    return Poll::Ready(None);
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.upstream.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.upstream.size_hint()
    }
}

/// The spend row of one sent request, recorded when this is dropped while armed: once, whichever way the request
/// ends.
struct Spend {
    row: SpendRow,
    status: u16,
    price: Option<Price>,
    budget: Option<f64>,
    /// The session the request is for (as [`Sent::session`]): whose context an applied clear changed.
    session: Option<String>,
    /// The clearing trigger in tokens when the request was sent (0: clearing was off).
    trigger: u32,
    scanner: Scanner,
    ledger: Arc<dyn Ledger>,
    events: mpsc::UnboundedSender<GatewayEvent>,
    pending: Arc<Pending>,
    run_budget: Arc<RunBudget>,
    armed: bool,
    /// Counted in flight until its events are sent, or until it is dropped disarmed (test-hooks).
    #[cfg(feature = "test-hooks")]
    counted: Option<Counted>,
}

impl Spend {
    /// The engine moved on from this request: it records nothing.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Spend {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let usage = self.scanner.usage();
        let cost = budget::cost(&usage, self.price.as_ref());
        self.run_budget.add(cost);
        let row = SpendRow {
            input: usage.input,
            output: usage.output,
            cost,
            status: self.status,
            ..std::mem::take(&mut self.row)
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(provider = %row.provider, "gateway: no runtime, a spend row was not recorded");
            return;
        };
        let (ledger, events, limit) = (self.ledger.clone(), self.events.clone(), self.budget);
        // the provider says it cleared tool results out of the context: the session's ledger of what it was sent is stale
        let context = match (&self.session, self.trigger) {
            (Some(s), t) if t > 0 => Some((
                s.clone(),
                usage.input + usage.cache_read + usage.cache_write,
                t,
            )),
            _ => None,
        };
        let cleared = usage.cleared.then(|| self.session.take()).flatten();
        // counted now, before the task runs: a request that comes next finds the row pending
        let committing = row.job.as_deref().map(|j| self.pending.begin(j));
        #[cfg(feature = "test-hooks")]
        let counted = self.counted.take();
        runtime.spawn(async move {
            #[cfg(feature = "test-hooks")]
            let _counted = counted;
            ledger.record(row.clone()).await;
            drop(committing);
            let job = row.job.clone();
            saman::delivered(events.send(GatewayEvent::Request(row)), "gateway event");
            // before the clear: the request's input is the context that the clear then shortens
            if let Some((session, tokens, trigger)) = context {
                saman::delivered(
                    events.send(GatewayEvent::ContextInput {
                        session,
                        tokens,
                        trigger,
                    }),
                    "gateway event",
                );
            }
            if let Some(session) = cleared {
                saman::delivered(
                    events.send(GatewayEvent::ToolResultsCleared { session }),
                    "gateway event",
                );
            }
            // the request that spends the budget ends the job's work now, not at the next refusal
            if let (Some(job), Some(limit)) = (job, limit)
                && let Ok(spent) = ledger.spent(&job).await
                && budget::over(spent, limit)
            {
                saman::delivered(
                    events.send(GatewayEvent::Budget {
                        job,
                        spent,
                        budget: limit,
                    }),
                    "gateway event",
                );
            }
        });
    }
}
