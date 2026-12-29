//! The servers of the hub: one owner task for each key, made at the first question for it.

use super::actor::{Actor, Message, World};
use super::state::{Event, Phase};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// Where a server runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Place {
    /// The hub's machine.
    #[default]
    Here,
}

/// One server: of one worktree, of one id, at one place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerAt {
    pub root: PathBuf,
    pub server: String,
    pub place: Place,
}

/// The way to the owner of one key.
#[derive(Clone)]
pub struct Handle {
    to: mpsc::UnboundedSender<Message>,
    phase: watch::Receiver<Phase>,
}

impl Handle {
    /// A question for the server: starts it when the facts allow that. The phase right after, with no wait for the
    /// server to be ready. `None` once the service ended.
    pub async fn question(&self) -> Option<Phase> {
        let (answer, got) = oneshot::channel();
        self.to.send(Message::Question(answer)).ok()?;
        got.await.ok()
    }

    /// As [`Handle::question`], and then waits up to WITHIN for a server that starts or loads. The phase at the end, or
    /// that WITHIN passed: that says only that we stopped waiting. `None` once the service ended.
    pub async fn ready(&self, within: Duration) -> Option<Result<Phase, stund::Elapsed>> {
        self.question().await?;
        let mut phase = self.phase.clone();
        let comes = phase.wait_for(|p| !matches!(p, Phase::Starting | Phase::Loading(_)));
        let got = crate::clock::timeout(within, comes)
            .await
            .map(|now| now.ok().map(|p| p.clone()));
        got.transpose()
    }

    /// The connection with the server, while there is one.
    pub async fn client(&self) -> Option<std::sync::Arc<crate::client::Client>> {
        let (answer, got) = oneshot::channel();
        self.to.send(Message::Client(answer)).ok()?;
        got.await.ok().flatten()
    }

    pub fn tell(&self, event: Event) {
        if self.to.send(Message::Event(event)).is_err() {
            tracing::debug!("a language server's owner is gone");
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase.borrow().clone()
    }

    /// The phase now and at each change.
    pub fn watch(&self) -> watch::Receiver<Phase> {
        self.phase.clone()
    }
}

pub struct Table<W: World> {
    world: Arc<W>,
    owners: Mutex<HashMap<ServerAt, Handle>>,
}

impl<W: World> Table<W> {
    pub fn new(world: Arc<W>) -> Table<W> {
        Table {
            world,
            owners: Mutex::default(),
        }
    }

    /// The owner of KEY, made now when it has none. Making it starts no server.
    pub fn owner(&self, key: &ServerAt) -> Handle {
        saman::lock(&self.owners)
            .entry(key.clone())
            .or_insert_with(|| {
                let (to, phase) = Actor::spawn(key.clone(), self.world.clone());
                Handle { to, phase }
            })
            .clone()
    }

    /// Every server that was asked for, with its owner.
    pub fn all(&self) -> Vec<(ServerAt, Handle)> {
        saman::lock(&self.owners)
            .iter()
            .map(|(key, handle)| (key.clone(), handle.clone()))
            .collect()
    }

    /// EVENT to every server: a changed setting or a closed window.
    pub fn tell_all(&self, event: &Event) {
        for (_, handle) in self.all() {
            handle.tell(event.clone());
        }
    }

    /// The facts changed (the trust, the deny list, a pack, a setting): each server hears what refuses it now.
    pub async fn facts_changed(&self) {
        for (key, handle) in self.all() {
            let refusal = self.world.refusal(&key).await;
            handle.tell(Event::Facts(refusal));
        }
    }
}
