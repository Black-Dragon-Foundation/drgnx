//! The search as a service of the hub: the link as each side uses it for the two ports ([`muninn::far`]), what each side does
//! with the lines of the other one, what the service declares ([`NEEDS`]), and the task that has each of its processes open the
//! projects ([`follow`]).

use super::Front;
use crate::link::{Link, NotSent};
use crate::projects::{Event, FailKind};
use crate::service_child::{Handler, Secrets, Served};
use crate::services::{Boxed, Feed, Needs, STORE, Services, Spec};
use muninn::far::{Answered, FarIndex, Reply, Wire, answer_host, tell_host};
use muninn::host::Host;
use muninn::process::{self, Process};
use muninn::search::needs;
use norn::deny::SharedDeny;
use runstav::paths::Env;
use runstav::service::{LinkCaller, Service, ServiceState};
use runstav::stores::Numbers;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use straumr::{Cursor, Delivery};

/// The link as the process of the search has it.
pub(crate) struct Line(pub(crate) Arc<Link>);

impl Wire for Line {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        let answer = self.0.call(method, params, None).map_err(|why| {
            let (code, why) = match why {
                NotSent::Ended => (ErrorCode::Unavailable, "the hub has ended"),
                NotSent::Full => (
                    ErrorCode::Unavailable,
                    "too many questions wait for the hub",
                ),
                NotSent::TooLong => (ErrorCode::TooLarge, "the question is over the line limit"),
            };
            Error::new(code, format!("`{method}`: {why}"))
        })?;
        Ok(Box::pin(async move {
            match answer.await {
                Ok(reply) => reply.map(|answer| answer.result),
                Err(_) => Err(Error::new(
                    ErrorCode::Unavailable,
                    format!("`{method}`: the hub ended before it answered"),
                )),
            }
        }))
    }

    fn tell(&self, event: &'static str, data: Value) -> bool {
        self.0.event(event, data)
    }
}

/// The link as the hub has it: the one of the process that runs now.
pub(super) struct ToSearch(pub(super) Arc<Services>);

impl Wire for ToSearch {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        // sent now, so the calls cross in their order; a search that does not run is an answer
        let answer = self.0.call(Service::Index, method, params, None);
        Ok(Box::pin(async move { Ok(answer.await?.result) }))
    }

    /// The port of the hub has questions only. What the search hears with no question are the feeds and the bus.
    fn tell(&self, event: &'static str, _: Value) -> bool {
        tracing::warn!(event, "the hub tells its search no such event");
        false
    }
}

/// What serves the calls and the events of the search's process in the hub of FRONT, whose deny-list is DENY.
pub(crate) fn hub_side(front: &Arc<Front>, deny: SharedDeny) -> Arc<dyn Handler> {
    Arc::new(HubSide {
        front: Arc::downgrade(front),
        far: front.search.far.clone(),
        deny,
    })
}

struct HubSide {
    front: Weak<Front>,
    far: Arc<FarIndex>,
    deny: SharedDeny,
}

impl Handler for HubSide {
    /// A step of a project is done when this returns, and not when its answer is awaited: the calls of the link count in the
    /// order of their lines.
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, Error>> {
        let reply: Option<Reply> = if method == process::DENY_LOOK {
            Some(Box::pin(process::answer_look(self.deny.clone(), params)))
        } else if FarIndex::answers(&method) {
            self.far.answer(&method, params)
        } else {
            let host = self.front.upgrade().map(|front| front as Arc<dyn Host>);
            host.and_then(|host| answer_host(host, &method, params))
        };
        Box::pin(async move {
            let Some(reply) = reply else {
                return Err(Error::new(
                    ErrorCode::NoMethod,
                    format!("the hub takes no such call from its search: {method}"),
                ));
            };
            Ok(Served {
                result: reply.await?,
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }

    fn event(&self, event: &str, data: Value) {
        if FarIndex::answers(event) {
            self.far.told(event, data);
            return;
        }
        let Some(front) = self.front.upgrade() else {
            return;
        };
        if !tell_host(&*front, event, data) {
            tracing::warn!(
                event,
                "the search tells an event that the hub does not take"
            );
        }
    }

    /// The process has ended, after its last line: who follows a project hears the end, and each project is to be opened
    /// again by the next process. True: the end closed a project that has ended two processes while it opened, so its cause is
    /// gone.
    fn ended(&self) -> bool {
        self.far.ended();
        self.front.upgrade().is_some_and(|f| f.opens.index_ended())
    }
}

/// What the process of the search is given.
pub(crate) const NEEDS: Needs = Needs {
    env: needs::ENV,
    env_prefixes: needs::ENV_PREFIXES,
    settings: needs::SETTINGS,
    secrets: needs::SECRETS,
};

/// BASE as the service of the search of FRONT. DENY goes to it before its first question and at each change, so it comes right
/// after the settings; the process asks for a look by itself.
pub(crate) fn service(front: &Arc<Front>, deny: SharedDeny, mut base: Spec) -> Spec {
    base.hub = hub_side(front, deny.clone());
    let feed = Feed {
        moved: deny.words(),
        data: Arc::new(move || deny.crossing()),
    };
    base.feeds.insert(1, (process::DENY, feed));
    base
}

/// The search in its own process, with its folders as ENV says and its store in the folder that NUMBERS says: what
/// serves the lines of its hub.
pub(crate) fn in_process(env: Env, numbers: Numbers) -> Arc<dyn Handler> {
    Arc::new(InProcess(OnceLock::new(), env, numbers))
}

/// The search and its link, once there is one.
struct InProcess(OnceLock<(Arc<Process>, Arc<Link>)>, Env, Numbers);

impl Handler for InProcess {
    fn linked(&self, link: Arc<Link>) {
        let search = Process::with(self.1.clone(), self.2.clone(), Arc::new(Line(link.clone())));
        if self.0.set((search, link)).is_err() {
            tracing::error!("the search has a link already");
        }
    }

    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, Error>> {
        let Some((search, _)) = self.0.get() else {
            return Box::pin(std::future::ready(Err(Error::new(
                ErrorCode::Internal,
                "the search has no link yet",
            ))));
        };
        let answer = search.call(&method, params);
        Box::pin(async move {
            let Answered { result, ignored } = answer.await;
            Ok(Served {
                result: result?,
                ignored,
                generation: 0,
            })
        })
    }

    fn event(&self, event: &str, data: Value) {
        if let Some((search, link)) = self.0.get()
            && let Err(e) = search.event(event, data)
        {
            // it would go on with what the user has changed, so it answers nothing more; the hub starts another one
            tracing::error!(event, "the search ends: {e}");
            search.ended();
            link.close();
        }
    }

    fn secrets(&self, secrets: Secrets) {
        if let Some((search, _)) = self.0.get() {
            search.secrets(&secrets);
        }
    }

    fn prepare_stop(self: Arc<Self>) -> Boxed<'static, ()> {
        Box::pin(async move {
            if let Some((search, _)) = self.0.get() {
                search.prepare_stop().await;
            }
        })
    }

    fn ended(&self) -> bool {
        if let Some((search, _)) = self.0.get() {
            search.ended();
        }
        false
    }
}

/// What a process of the search was told to open since it runs.
struct Run {
    pid: Option<u32>,
    told: BTreeSet<(String, u64)>,
}

/// Has each process of the search open the projects of the list that wait for it, and tells the list when the search is
/// down and when it runs again, and when the settings move. A task that runs as long as the hub.
pub(crate) async fn follow(front: Weak<Front>) {
    let Some((mut news, shots)) = front.upgrade().map(|f| {
        let stores = [STORE, straumr::PROJECTS, hattr::BUS_STORE].map(|s| Cursor::start(s.into()));
        let shots = crate::clock::Shots::new(&f.tree, "search:opens");
        (f.bus.bus().subscribe(stores), shots)
    }) else {
        return;
    };
    let (mut was, mut run) = (None, None::<Run>);
    loop {
        // the first deliveries are the heads of the stores, so what waited before is found too
        let mut settings_moved = of_settings(&news.next().await);
        while let Some(more) = news.try_next() {
            settings_moved |= of_settings(&more);
        }
        let Some(f) = front.upgrade() else {
            return;
        };
        if settings_moved {
            annall::done(
                f.opens.apply(Event::SettingsMoved),
                "a change of the settings",
            );
        }
        let all = f.services.list().services;
        let Some(search) = all.into_iter().find(|s| s.service == Service::Index) else {
            continue;
        };
        if was.replace(search.state) != Some(search.state) {
            let told = match search.state {
                ServiceState::Running => f.opens.apply(Event::IndexUp),
                ServiceState::Down => f.opens.apply(Event::IndexDown),
                ServiceState::Starting | ServiceState::Backoff => Ok(()),
            };
            annall::done(told, "the state of the search");
        }
        if search.state != ServiceState::Running {
            run = None;
            continue;
        }
        let run = match &mut run {
            Some(same) if same.pid == search.pid => same,
            other => other.insert(Run {
                pid: search.pid,
                told: BTreeSet::new(),
            }),
        };
        let due: Vec<(String, u64, PathBuf)> = f.opens.read(|list| {
            let due = list.to_send().into_iter();
            due.filter_map(|(id, epoch)| {
                let root = list.get(&id)?.root.clone();
                Some((id, epoch, root))
            })
            .collect()
        });
        for (id, epoch, root) in due {
            if run.told.insert((id.clone(), epoch)) {
                shots.spawn("search:open", open(front.clone(), id, epoch, root));
            }
        }
    }
}

fn of_settings(d: &Delivery) -> bool {
    let store = match d {
        Delivery::Change(c) => &c.store,
        Delivery::Resync(r) => &r.store,
    };
    store.as_str() == hattr::BUS_STORE
}

/// The search opens the project ID at ROOT, whose opening is EPOCH. It tells the list each step itself; this one closes a
/// project whose opening failed before its first step.
async fn open(front: Weak<Front>, id: String, epoch: u64, root: PathBuf) {
    let Some(f) = front.upgrade() else {
        return;
    };
    let Err(e) = f.search.index().open(&root).await else {
        return;
    };
    tracing::info!(id, "the search did not open a project: {}", e.message);
    if e.code == ErrorCode::Unavailable {
        // the process has ended, and the next one is told to open it
        return;
    }
    let kind = if e.code == ErrorCode::NotAllowed {
        FailKind::Denied
    } else {
        FailKind::Index
    };
    if let Err(why) = f.opens.apply(Event::OpenFailed { id, epoch, kind }) {
        tracing::debug!("the search has told the end of that opening: {why}");
    }
}

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod time_tests;
