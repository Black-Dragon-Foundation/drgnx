//! Retention of `runtime.db`'s general tables (hub supervisor design, "S4"): the `outbox` (the effects of every store of
//! the file) and `req` (the kept outcomes of their commands) grow with every command, so the hub prunes them at its start
//! and once a day. The bounds are settings (`retention.outbox-days`, `retention.req-days`); this owner reads them as
//! [`Bounds`] and runs [`run`] on the file's own thread, in one transaction.
//!
//! What stays: an effect that is still `pending` (it is carried out, or handed out again, at the next start), whatever its
//! age, and an outcome younger than `req-days`, which must be at least the longest time a client retries a command.

/// One day, in seconds.
const DAY: u64 = 86_400;

/// The bounds, in days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Acknowledged and lost effects older than this go.
    pub outbox_days: u64,
    /// Kept outcomes older than this go.
    pub req_days: u64,
}

/// What a run removed, by table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub outbox: usize,
    pub req: usize,
}

/// The prune of `runtime.db` over C at NOW (seconds since the epoch), by B. The caller commits it as one transaction.
pub fn run(c: &urdr::Connection, b: &Bounds, now: u64) -> urdr::Result<Pruned> {
    Ok(Pruned {
        outbox: urdr::outbox::prune_all(c, now.saturating_sub(b.outbox_days.saturating_mul(DAY)))?,
        req: urdr::req::prune_all(c, now.saturating_sub(b.req_days.saturating_mul(DAY)))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use urdr::outbox::{self, Delivery};

    // [D] pure over a real `runtime.db`: the old acknowledged effects and outcomes of every store go; a pending effect, a
    // fresh acknowledged one and an outcome inside the retry horizon stay
    #[test]
    fn runtime_retention_prunes_the_old_settled_rows_of_every_store() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, db) = crate::runtime_db::open(b, dir.path()).unwrap();
            let now = 100 * DAY;
            let (pruned, effects, outcomes) = saman::block_on_current(async move {
                db.write(move |c| {
                    let old =
                        outbox::put(c, "agents", "x", "{}", Delivery::AtLeastOnce, now - 8 * DAY)?;
                    outbox::ack(c, old)?;
                    outbox::put(
                        c,
                        "agents",
                        "y",
                        "{}",
                        Delivery::AtLeastOnce,
                        now - 30 * DAY,
                    )?;
                    let fresh =
                        outbox::put(c, "streams", "z", "{}", Delivery::AtLeastOnce, now - DAY)?;
                    outbox::ack(c, fresh)?;
                    urdr::req::keep(c, "agents", "a", "1", "b", now - 8 * DAY)?;
                    urdr::req::keep(c, "streams", "a", "2", "b", now - DAY)?;
                    let bounds = Bounds {
                        outbox_days: 7,
                        req_days: 7,
                    };
                    let pruned = run(c, &bounds, now)?;
                    let effects: i64 =
                        c.query_row("select count(*) from outbox", [], |r| r.get(0))?;
                    let outcomes: i64 =
                        c.query_row("select count(*) from req", [], |r| r.get(0))?;
                    Ok((pruned, effects, outcomes))
                })
                .await
                .unwrap()
            });
            assert_eq!(pruned, Pruned { outbox: 1, req: 1 });
            assert_eq!(
                (effects, outcomes),
                (2, 1),
                "the pending and the fresh effects, the fresh outcome"
            );
            store.shutdown();
            drop(dir);
        })
        .unwrap();
    }
}
