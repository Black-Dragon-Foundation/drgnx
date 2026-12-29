//! The hub's side of the job keys (docs/develop/hub.md, "Runners: keys"): the hub holds them, tells the jobs service
//! their names, and leases it a value for one job and one purpose, with an audit row for each lease and each refusal.
//!
//! The hub does not know the service's jobs, so the job of a lease and its project are only what the service says. What
//! the hub checks is its own: the name is one that the user's settings give for the purpose, and the hub holds it.

use crate::front::Front;
use crate::services::Feed;
use hattr::Settings;
use leidangr::port::{KEY_NAMES, KeyNames, Lease, LeaseAsk, Leased};
use leidangr::runners::keys::{Keys, graph_sink, lease_row};
use runstav::methods::runners::KeyPurpose;
use runstav::types::Id;
use secrecy::ExposeSecret;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// The names that a lease for a job's variable may ask for.
const JOB_KEYS: &str = "runners.job-keys";
/// The name that a lease for the fetch of a job's commit may ask for: the global one, and that of the job's project.
const ORIGIN_KEY: &str = "runners.origin-key";

/// Why a lease is refused.
const NO_JOB_ID: &str = "the job's id is not well formed";
const NOT_LISTED: &str = "it is not on the list runners.job-keys (any more)";
const NOT_ORIGIN: &str = "it is not the runners.origin-key of the job's project (any more)";
const NOT_HELD: &str = "the hub does not hold it";

/// What a lease is judged by.
#[derive(Clone, Default, PartialEq)]
struct Now {
    names: KeyNames,
    /// The global origin key's name, and that of each project that is served.
    origin: Option<Value>,
    origins: BTreeMap<String, Value>,
    /// How often keys were taken: a new value of a held name changes no name.
    taken: u64,
}

impl Now {
    /// Whether NAME is the origin key of PROJECT, or the global one. A project that the settings do not know has the
    /// global one alone.
    fn is_origin(&self, name: &str, project: Option<&str>) -> bool {
        let own = project.and_then(|p| self.origins.get(p));
        !name.is_empty()
            && [self.origin.as_ref(), own]
                .into_iter()
                .flatten()
                .any(|v| v.as_str() == Some(name))
    }
}

/// The names of the job keys as the hub gives them out, with their generation.
#[derive(Default)]
pub struct Names {
    last: Mutex<Now>,
    /// Its generation: the service is told of each one that an answer can carry, whoever saw the change first.
    moved: watch::Sender<u64>,
}

impl Names {
    /// The names now: a new generation when they, or a value, changed since the last look.
    fn now(&self, settings: &Settings, keys: &Keys) -> Now {
        let mut last = saman::lock(&self.last);
        let taken = *keys.taken().borrow();
        let held = keys.held().names;
        let mut now = Now {
            names: KeyNames {
                generation: last.names.generation,
                held: held.iter().map(|n| n.as_str().to_string()).collect(),
                listed: settings
                    .effective(JOB_KEYS, None)
                    .and_then(|(v, _)| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
            },
            origin: settings.effective(ORIGIN_KEY, None).map(|(v, _)| v),
            origins: settings.values_served(ORIGIN_KEY),
            taken,
        };
        if now != *last {
            now.names.generation += 1;
            *last = now.clone();
            self.moved.send_replace(now.names.generation);
        }
        now
    }
}

/// The hub's keys tell the user's connections, and write their audit to the graph.
pub fn wire(front: &Front) {
    let editors = front.editors.clone();
    let keys = &front.core.job_keys;
    keys.set_tell(move |event, data| editors.broadcast(event, data));
    keys.set_sink(graph_sink(front.writer.db.clone()));
}

/// The feed of the names to the jobs service: it moves with each [`Keys::take`] and each change of a list.
pub fn feed(front: &Front) -> (&'static str, Feed) {
    let (settings, keys) = (front.settings.clone(), front.core.job_keys.clone());
    let names = front.core.job_key_names.clone();
    let moved = names.moved.subscribe();
    let (mut set, mut taken) = (settings.view_changes(), keys.taken());
    let now = move || names.now(&settings, &keys).names;
    let at = now.clone();
    crate::clock::spawn_in(&front.tree, "runners:key-names", async move {
        loop {
            let more = tokio::select! {
                more = set.changed() => more,
                more = taken.changed() => more,
            };
            if more.is_err() {
                return;
            }
            at();
        }
    });
    let data = Arc::new(move || serde_json::json!(now()));
    (KEY_NAMES, Feed { moved, data })
}

/// The hub's answer to ASK, and its row in the audit.
pub fn lease(front: &Front, ask: &LeaseAsk) -> Leased {
    let keys = &front.core.job_keys;
    // the names first, then the value: a value that is newer than its generation goes away with the next names
    let now = front.core.job_key_names.now(&front.settings, keys);
    let (lease, project) = (&ask.lease, ask.project.as_deref());
    let mut said = ask.clone();
    let answer = if Id::new(lease.job.as_str()).is_err() {
        said.lease.job.clear();
        Err(NO_JOB_ID)
    } else {
        match lease.purpose {
            KeyPurpose::Job if !now.names.listed.contains(&lease.name) => Err(NOT_LISTED),
            KeyPurpose::Origin if !now.is_origin(&lease.name, project) => Err(NOT_ORIGIN),
            KeyPurpose::Job | KeyPurpose::Origin => keys.value(&lease.name).ok_or(NOT_HELD),
        }
    };
    let refused = answer.as_ref().err().map(|why| why.to_string());
    match lease_row(&said, refused, crate::clock::wall_secs() as u64) {
        Some(row) => keys.record(row),
        None => tracing::warn!("runners: a lease of a name that no key has is refused"),
    }
    Leased {
        generation: now.names.generation,
        answer: match answer {
            Ok(value) => Lease::Value(value.expose_secret().to_string()),
            Err(why) => Lease::Refused(why.to_string()),
        },
    }
}

#[cfg(test)]
mod tests;
