//! The hub's side of the jobs service's link: what serves the service's calls ([`leidangr::port`]), and what the hub
//! asks of the service.
//!
//! A call of the service names a caller only by the handle of a forwarded call: the hub's own record of the calls it
//! has open on the link ([`Calls`]) says who made it.

use crate::exec::{Histories, Records, Sessions, card_hub};
use crate::front::Front;
use crate::link::{Held, Link};
use crate::service_child::{Handler, Served};
use crate::services::{Boxed, Services};
use leidangr::exec::hostgrants::{CardHub, CardRead, Posted};
use leidangr::exec::{ReturnedHistory, SessionMachines, Work};
use leidangr::host::Host;
use leidangr::port::{self, hub, hub_events, service, service_events};
#[cfg(all(unix, not(target_os = "android")))]
use leidangr::runners::registry::{Store, UrdrStore};
use runstav::methods::runners::{AuditKind, AuditRow, CheckEnded};
use runstav::service::{LinkCaller, Service};
use runstav::wire::{self, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub mod keys;
pub mod shell;
mod stacks;

/// The bound of one call of the hub to the jobs service: a service that lives and does not answer is `unavailable`.
/// The calls that work on a machine (`runners/add`, `check`, `upgrade`, `probe-host`, `remove`) have none: the link's
/// end and the caller's end them.
pub const CALL_WITHIN: Duration = Duration::from_secs(60);

/// The forwarded calls that are open on the link: the hub's own record of who made each, and the only source of a
/// handle's caller.
#[derive(Default)]
pub struct Calls {
    /// The calls by handle, each with the number of its record: the ids of a new link start again.
    open: Mutex<HashMap<port::Handle, (u64, crate::call::Open)>>,
    records: AtomicU64,
}

impl Calls {
    /// CALLER's call with the link id HANDLE is open until the guard drops.
    pub fn open(self: &Arc<Self>, handle: port::Handle, caller: LinkCaller) -> Open {
        let record = self.records.fetch_add(1, Ordering::Relaxed);
        let call = crate::call::Open::new(&stofn::caller::Caller {
            class: caller.class,
            sid: caller.sid,
            job: caller.job,
            conn_id: caller.conn_id,
        });
        saman::lock(&self.open).insert(handle, (record, call));
        Open {
            calls: self.clone(),
            handle,
            record,
        }
    }

    fn call(&self, handle: port::Handle) -> Result<crate::call::Call, wire::Error> {
        saman::lock(&self.open)
            .get(&handle)
            .map(|(_, open)| (**open).clone())
            .ok_or_else(|| wire::Error::new(ErrorCode::NotAllowed, "the call has ended"))
    }
}

/// An open forwarded call.
pub struct Open {
    calls: Arc<Calls>,
    handle: port::Handle,
    record: u64,
}

impl Drop for Open {
    fn drop(&mut self) {
        let mut open = saman::lock(&self.calls.open);
        if open
            .get(&self.handle)
            .is_some_and(|(r, _)| *r == self.record)
        {
            open.remove(&self.handle);
        }
    }
}

/// The handler of the calls that the jobs service makes into FRONT's hub, for the calls of CALLS.
pub fn handler(front: Arc<Front>, calls: Arc<Calls>) -> Arc<dyn Handler> {
    keys::wire(&front);
    stacks::wire(&front.socket);
    Arc::new(Hub {
        front,
        calls,
        link: OnceLock::new(),
        cards: Mutex::default(),
        parts: Mutex::default(),
        sessions: OnceLock::new(),
    })
}

/// Whether a job runs in the folder TOP. A service that does not answer is never "no job".
pub async fn busy_in(services: &Arc<Services>, top: &Path) -> bool {
    let params = serde_json::json!(port::BusyIn {
        top: top.to_path_buf()
    });
    match services
        .call(Service::Runners, service::BUSY_IN, params, None)
        .await
    {
        Ok(answer) => answer.result != Value::Bool(false),
        Err(_) => true,
    }
}

/// What is asked of one job's cards.
enum CardAsked {
    Post(gleipnir::net::host::Target, oneshot::Sender<Posted>),
    Read(Vec<i64>, oneshot::Sender<Option<CardRead>>),
}

/// The bytes of a record's files, by the record and the file's place in it.
type Parts = BTreeMap<u64, BTreeMap<u32, Vec<u8>>>;

struct Hub {
    front: Arc<Front>,
    calls: Arc<Calls>,
    link: OnceLock<Arc<Link>>,
    /// Each job's cards, held by a task of its own that tells the service of a new answer. It ends with its sender.
    cards: Mutex<BTreeMap<String, mpsc::Sender<CardAsked>>>,
    parts: Mutex<Parts>,
    sessions: OnceLock<Sessions>,
}

impl Handler for Hub {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        Box::pin(async move {
            let result = self.serve(&method, params).await?;
            Ok(Served {
                result,
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }

    fn opened(&self, id: u64, caller: &LinkCaller) -> Held {
        Some(Box::new(self.calls.open(id, caller.clone())))
    }

    fn linked(&self, link: Arc<Link>) {
        // a new link: what the last one left is gone
        self.drop_held();
        if self.link.set(link).is_err() {
            tracing::debug!("the jobs service has linked again");
        }
    }

    fn ended(&self) -> bool {
        self.drop_held();
        false
    }

    fn event(&self, event: &str, data: Value) {
        match event {
            service_events::TELL => {
                if let Ok(t) = serde_json::from_value::<port::Tell>(data) {
                    if t.lossy {
                        self.front.editors.send_to_lossy(t.conn, &t.event, t.data);
                    } else {
                        self.front.editors.send_to(t.conn, &t.event, t.data);
                    }
                }
            }
            service_events::BROADCAST => {
                if let Ok(b) = serde_json::from_value::<port::Broadcast>(data) {
                    self.front.editors.broadcast(&b.event, b.data);
                }
            }
            _ => tracing::debug!(event, "the jobs service told an event with no taker"),
        }
    }
}

fn params<T: DeserializeOwned>(params: Value) -> Result<T, wire::Error> {
    serde_json::from_value(params)
        .map_err(|e| wire::Error::new(ErrorCode::InvalidParams, e.to_string()))
}

fn answer<T: Serialize>(value: T) -> Result<Value, wire::Error> {
    serde_json::to_value(value).map_err(|e| wire::Error::new(ErrorCode::Internal, e.to_string()))
}

fn internal(e: String) -> wire::Error {
    wire::Error::new(ErrorCode::Internal, e)
}

/// The runner records as `work.db` keeps them.
#[cfg(all(unix, not(target_os = "android")))]
fn records(front: &Front) -> UrdrStore {
    UrdrStore(front.writer.db.clone())
}

fn project_table(front: &Front) -> norn::project::Door {
    norn::project::Door::new(front.writer.db.clone())
}

fn failed(e: villa::Error) -> wire::Error {
    leidangr::port::wire_of(e)
}

impl Hub {
    /// What one link leaves behind: its jobs' cards and the parts of its records.
    fn drop_held(&self) {
        saman::lock(&self.cards).clear();
        saman::lock(&self.parts).clear();
    }

    async fn serve(&self, method: &str, data: Value) -> Result<Value, wire::Error> {
        let front = &*self.front;
        match method {
            hub::DISK_ITEMS | hub::DISK_ACTIVE | hub::DISK_LIVE | hub::DISK_REMOVE => {
                disk::serve(front, method, data).await
            }
            hub::WORKTREE => {
                let call = self.calls.call(params::<port::Of>(data)?.call)?;
                answer(Host::worktree(front, &call).await.map_err(failed)?)
            }
            hub::JUDGE => {
                let p: port::Judge = params(data)?;
                let call = self.calls.call(p.call)?;
                answer(
                    Host::judge(front, &call, p.action, p.facts)
                        .await
                        .map_err(failed)?,
                )
            }
            hub::KEYS_PROTECTED => answer(Host::keys_protected(front).await.map_err(failed)?),
            hub::KEY_ENV_NAMES => answer(Host::key_env_names(front).await.map_err(failed)?),
            hub::PUSH_REFUSAL => {
                let p: port::PushRefusal = params(data)?;
                answer(Host::push_refusal(front, &p.argv).await.map_err(failed)?)
            }
            hub::PROJECT_NAMES => {
                let p: port::ProjectNames = params(data)?;
                answer(Host::project_names(front, &p.cwd).await.map_err(failed)?)
            }
            hub::LOCAL_SEND_MODE => {
                let p: port::LocalSendMode = params(data)?;
                answer(Host::local_send_mode(front, &p.at).await.map_err(failed)?)
            }
            hub::SET_SEND_MODE => {
                let p: port::SetSendMode = params(data)?;
                let call = self.calls.call(p.call)?;
                let set = Host::set_send_mode(front, &call, p.folders, p.mode)
                    .await
                    .map_err(failed)?;
                answer(set.map(|by| port::SendModeSet {
                    by,
                    settings: *front.settings.view_changes().borrow(),
                }))
            }
            hub::RESERVE_WRITE => {
                let p: port::ReserveWrite = params(data)?;
                crate::runners::methods::write_reserve(front.settings.clone(), p.machine, p.edit)
                    .await
                    .map_err(failed)?;
                answer(*front.settings.view_changes().borrow())
            }
            hub::CHECKS_SHOWN => answer(Host::checks_shown(front).await.map_err(failed)?),
            hub::CONTAINER_CAPS => answer(Host::container_caps(front).await.map_err(failed)?),
            hub::KEY_AUDIT => answer(Host::key_audit(front).await.map_err(failed)?),
            hub::RUNNERS_CHANGED => {
                let p: port::RunnersChanged = params(data)?;
                Host::runners_changed(front, p.runners)
                    .await
                    .map_err(failed)?;
                Ok(Value::Null)
            }
            hub::RUNNERS_CURSOR => answer(Host::runners_cursor(front).await.map_err(failed)?),
            hub::WORK_STARTED => {
                let p: port::WorkStarted = params(data)?;
                let records = Records(front.writer.clone());
                answer(records.started(p.new).await.map_err(failed)?)
            }
            hub::WORK_ENDED => {
                let p: port::WorkEnded = params(data)?;
                let records = Records(front.writer.clone());
                records.ended(p.entity, p.end).await.map_err(failed)?;
                Ok(Value::Null)
            }
            hub::SESSIONS_READ => answer(self.sessions()?.read().await.map_err(failed)?),
            hub::SESSIONS_KEEP => {
                let p: port::SessionsKeep = params(data)?;
                self.sessions()?.keep(&p.sid, &p.machine);
                Ok(Value::Null)
            }
            #[cfg(all(unix, not(target_os = "android")))]
            hub::RUNNER_ROWS => answer(records(front).list().await.map_err(internal)?),
            #[cfg(all(unix, not(target_os = "android")))]
            hub::RUNNER_PUT => {
                let p: port::RunnerPut = params(data)?;
                records(front).put(&p.record).await.map_err(internal)?;
                Ok(Value::Null)
            }
            #[cfg(all(unix, not(target_os = "android")))]
            hub::RUNNER_REMOVE => {
                let p: port::RunnerName = params(data)?;
                records(front).remove(&p.name).await.map_err(internal)?;
                Ok(Value::Null)
            }
            hub::KEY_AUDIT_WRITE => {
                let row: AuditRow = params(data)?;
                // the hub writes the rows of its own leases
                if row.kind == AuditKind::Lease {
                    return Err(wire::Error::new(
                        ErrorCode::NotAllowed,
                        "a lease's row is the hub's",
                    ));
                }
                front.core.job_keys.record(row);
                Ok(Value::Null)
            }
            hub::PROJECTS => answer(project_table(front).projects().await.map_err(failed)?),
            hub::PROJECT_IDENTIFY => {
                let p: port::ProjectAt = params(data)?;
                answer(
                    project_table(front)
                        .identify(&p.dir)
                        .await
                        .map_err(failed)?,
                )
            }
            hub::PROJECT_REGISTER => {
                let p: port::ProjectRegister = params(data)?;
                let door = project_table(front);
                answer(door.register_name(&p.id, &p.name).await.map_err(failed)?)
            }
            hub::PROJECT_FORGET => {
                let p: port::ProjectForget = params(data)?;
                answer(
                    project_table(front)
                        .forget_name(&p.id)
                        .await
                        .map_err(failed)?,
                )
            }
            hub::PROJECT_PLACE => {
                let p: port::ProjectAt = params(data)?;
                answer(project_table(front).place(&p.dir).await.map_err(failed)?)
            }
            hub::HISTORY_PART => {
                let p: port::HistoryPart = params(data)?;
                saman::lock(&self.parts)
                    .entry(p.record)
                    .or_default()
                    .entry(p.file)
                    .or_default()
                    .extend(p.bytes);
                Ok(Value::Null)
            }
            hub::HISTORY_RECORD => self.record(params(data)?).await,
            hub::HISTORY_HELD => {
                let p: port::HistoryHeld = params(data)?;
                let history = self.histories();
                let held =
                    crate::clock::blocking(move |b| history.patch_returned(b, &p.sid, &p.job))
                        .await
                        .map_err(|e| wire::Error::new(ErrorCode::Internal, e.to_string()))?;
                answer(held)
            }
            hub::CARD_OPEN => answer(self.card_open(params(data)?)),
            hub::CARD_POST => {
                let p: port::CardPost = params(data)?;
                let target = gleipnir::net::host::parse_target(&p.target)
                    .map_err(|e| wire::Error::new(ErrorCode::InvalidParams, e.to_string()))?;
                let posted = self
                    .ask_card(&p.job, |to| CardAsked::Post(target, to))
                    .await;
                answer(posted.unwrap_or(Posted::Refused))
            }
            hub::CARD_READ => {
                let p: port::CardAsk = params(data)?;
                let read = self
                    .ask_card(&p.job, |to| CardAsked::Read(p.open, to))
                    .await;
                answer(read.flatten())
            }
            hub::CARD_CLOSE => {
                let p: port::CardJob = params(data)?;
                saman::lock(&self.cards).remove(&p.job);
                Ok(Value::Null)
            }
            hub::CHECK_ENDED => {
                let end: CheckEnded = params(data)?;
                // the answer says that it is recorded, so the record comes first
                let db = &front.writer.db;
                stjorn::records::runs::take_end(db, &end)
                    .await
                    .map_err(failed)?;
                front.editors.broadcast("runners/check-ended", answer(end)?);
                Ok(Value::Null)
            }
            hub::SECRET_LEASE => {
                let p: port::LeaseAsk = params(data)?;
                answer(keys::lease(front, &p))
            }
            _ => Err(wire::Error::new(
                ErrorCode::NoMethod,
                format!("{method}: no row of the jobs' port"),
            )),
        }
    }

    fn sessions(&self) -> Result<&Sessions, wire::Error> {
        if let Some(s) = self.sessions.get() {
            return Ok(s);
        }
        let db = self.front.core.agents.db().cloned().ok_or_else(|| {
            wire::Error::new(ErrorCode::Internal, "the sessions' store is not open")
        })?;
        Ok(self.sessions.get_or_init(|| Sessions {
            db,
            shots: crate::clock::Shots::new(&self.front.tree, "exec:keep-machine"),
        }))
    }

    fn histories(&self) -> Histories {
        Histories {
            tools: self.front.tool_hub.clone(),
        }
    }

    /// The version of an applied patch, from the parts that came before: a file with other bytes than it says is not
    /// recorded as less than it is.
    async fn record(&self, p: port::HistoryRecord) -> Result<Value, wire::Error> {
        let mut parts = saman::lock(&self.parts)
            .remove(&p.record)
            .unwrap_or_default();
        let mut writes: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        for (file, f) in (0u32..).zip(p.files) {
            let bytes = match f.size {
                None => None,
                Some(size) => {
                    let bytes = parts.remove(&file).unwrap_or_default();
                    if bytes.len() as u64 != size {
                        return Err(wire::Error::new(
                            ErrorCode::InvalidParams,
                            format!(
                                "{}: {} of {size} bytes came; nothing is recorded",
                                f.path,
                                bytes.len()
                            ),
                        ));
                    }
                    Some(bytes)
                }
            };
            writes.push((f.path, bytes));
        }
        let history = self.histories();
        let tree: PathBuf = p.tree;
        crate::clock::blocking(move |b| {
            history.record(b, &tree, &writes, p.session.as_deref(), &p.runner, p.at)
        })
        .await
        .map_err(|e| wire::Error::new(ErrorCode::Internal, e.to_string()))?
        .map_err(|e| wire::Error::new(ErrorCode::Internal, e.to_string()))?;
        Ok(Value::Null)
    }

    /// Whether the cards of the job are open now.
    fn card_open(&self, p: port::CardOpen) -> bool {
        let Some(mut cards) = card_hub(&self.front).open(&p.job, &p.sid) else {
            return false;
        };
        let (asks, mut asked) = mpsc::channel(8);
        let link = self.link.get().cloned();
        let job = p.job.clone();
        saman::spawn("runners:cards", async move {
            loop {
                tokio::select! {
                    ask = asked.recv() => match ask {
                        Some(CardAsked::Post(target, to)) => {
                            let posted = cards.post(&target).await;
                            saman::delivered(to.send(posted), "a card's post");
                        }
                        Some(CardAsked::Read(open, to)) => {
                            let read = cards.read(open).await;
                            saman::delivered(to.send(read), "the cards' read");
                        }
                        None => return,
                    },
                    () = cards.changed() => {
                        if let Some(link) = &link {
                            link.event(
                                hub_events::CARD_CHANGED,
                                serde_json::json!(port::CardJob { job: job.clone() }),
                            );
                        }
                    }
                }
            }
        })
        .detach("ends when the job's sender drops: its close or the link's end");
        saman::lock(&self.cards).insert(p.job, asks);
        true
    }

    async fn ask_card<T>(
        &self,
        job: &str,
        ask: impl FnOnce(oneshot::Sender<T>) -> CardAsked,
    ) -> Option<T> {
        let cards = saman::lock(&self.cards).get(job).cloned()?;
        let (to, answered) = oneshot::channel();
        cards.send(ask(to)).await.ok()?;
        answered.await.ok()
    }
}

mod disk;
#[cfg(all(test, feature = "test-hooks"))]
mod tests;
