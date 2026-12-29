//! The cards of a networked job's host ports are the hub's: the service asks for them over the link, and the hub tells it
//! when an answer of one job's cards changes.

use super::compose::Inner;
use gleipnir::net::host::Target;
use hattr::host::Boxed;
use leidangr::exec::hostgrants::{CardHub, CardRead, Posted, SessionCards};
use leidangr::port::{CardAsk, CardJob, CardOpen, CardPost, CardState, hub};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::watch;

pub(super) struct HubCards(pub(super) Arc<Inner>);

impl CardHub for HubCards {
    fn open(&self, job: &str, sid: &str) -> Option<Box<dyn SessionCards>> {
        let changes = self.0.card_changes(job);
        Some(Box::new(JobCards {
            inner: self.0.clone(),
            job: job.to_string(),
            sid: sid.to_string(),
            opened: false,
            changes,
        }))
    }
}

struct JobCards {
    inner: Arc<Inner>,
    job: String,
    sid: String,
    /// The hub has opened the cards of this job.
    opened: bool,
    changes: watch::Receiver<u64>,
}

impl JobCards {
    /// The hub opens the cards at the first call; false: it cannot now, and the next call asks again.
    async fn open(&mut self) -> bool {
        if !self.opened {
            let asked = json!(CardOpen {
                job: self.job.clone(),
                sid: self.sid.clone(),
            });
            self.opened = self
                .inner
                .ask::<bool>(hub::CARD_OPEN, asked)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("job {}: its cards: {e}", self.job);
                    false
                });
        }
        self.opened
    }
}

impl SessionCards for JobCards {
    fn post<'a>(&'a mut self, target: &'a Target) -> Boxed<'a, Posted> {
        Box::pin(async move {
            if !self.open().await {
                return Posted::Refused;
            }
            let asked = json!(CardPost {
                job: self.job.clone(),
                target: target.to_string(),
            });
            self.inner
                .ask(hub::CARD_POST, asked)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("job {}: a card for {target}: {e}", self.job);
                    Posted::Refused
                })
        })
    }

    fn read(&mut self, open: Vec<i64>) -> Boxed<'_, Option<CardRead>> {
        Box::pin(async move {
            if !self.open().await {
                return None;
            }
            let asked = json!(CardAsk {
                job: self.job.clone(),
                open,
            });
            self.inner
                .read::<CardState>(hub::CARD_READ, asked)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("job {}: its cards: {e}", self.job);
                    None
                })
        })
    }

    fn changed(&mut self) -> Boxed<'_, ()> {
        Box::pin(async move {
            // the sender is the service's for as long as this job's cards are
            if self.changes.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }

    fn seen(&self) -> u64 {
        *self.changes.borrow()
    }
}

impl Drop for JobCards {
    fn drop(&mut self) {
        if !self.inner.cards_ended(&self.job) || !self.opened {
            return;
        }
        let closed: Value = json!(CardJob {
            job: self.job.clone()
        });
        if let Some(link) = self.inner.link.get() {
            // the hub drops a link's cards at its end, so a close that is not sent loses nothing
            drop(link.call(hub::CARD_CLOSE, closed, None));
        }
    }
}
