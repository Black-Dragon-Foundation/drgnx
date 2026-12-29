//! The ends of checks, which the hub records. The job store holds an end until the hub has answered for it; one with no
//! answer is told again after the next check's end, or when the service starts again.

use super::compose::Inner;
use leidangr::exec::ConfirmEnds;
use leidangr::port::hub;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Notify;

/// What the runner calls at the end of a check: a task of INNER's then tells the hub.
pub(super) fn confirm(inner: &Arc<Inner>) -> ConfirmEnds {
    let ended = Arc::new(Notify::new());
    let (me, heard) = (inner.clone(), ended.clone());
    crate::clock::spawn_in(&inner.tree, "runners:check-ends", async move {
        loop {
            heard.notified().await;
            me.tell_check_ends().await;
        }
    });
    Arc::new(move || ended.notify_one())
}

impl Inner {
    /// Tells the hub each end that it has not answered for, oldest first. One with no answer stays, and holds up no other:
    /// a link that has ended refuses each at once.
    async fn tell_check_ends(&self) {
        let Some(queue) = self.runner.queue() else {
            return;
        };
        for end in queue.check_ends().await.unwrap_or_default() {
            match self.ask::<Value>(hub::CHECK_ENDED, json!(end)).await {
                Ok(_) => {}
                // an answer that will not be another one the next time is final
                Err(e)
                    if matches!(
                        e.kind(),
                        villa::Kind::NotFound | villa::Kind::Refused | villa::Kind::Invalid
                    ) =>
                {
                    tracing::warn!("check {}: its end is not recorded: {e}", end.check);
                }
                Err(e) => {
                    tracing::warn!("check {}: its end is told again later: {e}", end.check);
                    continue;
                }
            }
            queue.told(vec![end.check]);
        }
    }
}
