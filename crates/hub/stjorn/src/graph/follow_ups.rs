//! A settled card's follow-up (a settings card's allowed change proposed): the settle commits the card as
//! `Settled{follow_up: Pending}` (`norn::lifecycle::card`); the proposal runs after it, and its end is the card's
//! `FollowUp` event.  The hub's start finishes every pending one, so a crash between the settle and the proposal loses
//! nothing.

use super::{Allowed, allow};
use crate::coord::Writer;
use crate::dispatch::Caller;
use norn::lifecycle::Reason;
use norn::lifecycle::card::FollowUpResult;
use norn::store::CoordError;
use norn::tools::Coord;
use norn::write::cards;
use serde_json::Value;

/// A pending card: its id, choice, data and the once grant made for it (none when it is gone).
type Pending = (i64, String, Value, Option<String>);

/// The settled settings cards whose follow-up is pending.
async fn pending(w: &Writer) -> Result<Vec<Pending>, CoordError> {
    w.db.read(|c| {
        let mut st = c.prepare(
            "select c.id, coalesce(c.choice, ''), c.data, \
             (select g.id from entity g where g.kind = 'grant' and g.retired_tx is null \
              and json_extract(g.data, '$.card') = c.id order by g.n desc limit 1) \
             from card c where c.state = 'settled' and c.kind = 'access' \
             and json_extract(c.data, '$.state.follow_up') = 'pending' order by c.id",
        )?;
        Ok(st
            .query_map([], |r| {
                let data: Option<String> = r.get(2)?;
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    data.and_then(|d| serde_json::from_str(&d).ok())
                        .unwrap_or(Value::Null),
                    r.get(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .await
}

/// Card CARD's follow-up failed for WHY, before anything was proposed (it waits on the user again, with why).
async fn failed(w: &Writer, caller: &Caller, card: i64, why: &'static str) {
    let now = crate::clock::wall_secs();
    let r = w
        .write(caller, "cards/settle", move |tx| {
            let why = Reason::new(why).map_err(|r| CoordError::Refused(r.to_string()))?;
            cards::card_follow_up(tx, card, FollowUpResult::Failed(why), now)
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(card, "a settings card's follow-up not ended: {e}");
    }
}

/// Every settled card whose follow-up is pending, finished (through TOOLS): how many.
pub async fn on_start(w: &Writer, tools: Option<&Coord>) -> usize {
    let found = match pending(w).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("the cards' follow-ups not read: {e}");
            return 0;
        }
    };
    let caller = Caller {
        class: runstav::registry::Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let mut n = 0;
    for (card, choice, d, grant) in found {
        n += 1;
        let Some(Ok((who, change))) = norn::tools::settings::card_request(&d) else {
            failed(w, &caller, card, "the card's request no longer holds").await;
            continue;
        };
        let once = choice == "once";
        let grant = match grant {
            Some(g) => g,
            None if once => {
                failed(w, &caller, card, "its once grant is gone: allow it again").await;
                continue;
            }
            None => String::new(),
        };
        let a = Allowed {
            caller: who,
            change,
            grant,
            once,
            card,
        };
        allow(w, tools, &caller, a, crate::clock::wall_secs()).await;
    }
    n
}

#[cfg(test)]
thread_local! {
    static CRASH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The next settle stops before its follow-up, as a crash would (a test's seam).
#[cfg(test)]
pub(crate) fn crash_before_follow_up() {
    CRASH.with(|c| c.set(true));
}

/// Whether this settle stops before its follow-up (the test seam, taken once).
#[cfg(test)]
pub(super) fn crashed() -> bool {
    CRASH.with(|c| c.replace(false))
}

#[cfg(not(test))]
pub(super) fn crashed() -> bool {
    false
}
