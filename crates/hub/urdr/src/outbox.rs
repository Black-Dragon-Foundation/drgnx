//! The outbox (data-flow design §8.1): an effect a state change causes (a runner start, a mirror write, a notice) is
//! written as a row in the same transaction as the change, run by a dispatcher after the commit, acknowledged, and
//! replayed at start when it has no ack. Any store takes it by adding [`SCHEMA`] to its migrations and calling
//! [`put`] inside the transaction that changes its state.
//!
//! Each effect says how it is delivered:
//! - [`Delivery::AtLeastOnce`]: the handler is idempotent by the effect's id (a mirror write, a notice); a start
//!   hands every unacknowledged one out again ([`Start::again`]).
//! - [`Delivery::AtMostOnce`]: spawning a process, a model call. One found unacknowledged at start may or may not have
//!   run: it ends [`Lost`] (kept as `lost`, never run twice) for the owner's state machine to handle.

use crate::{Connection, Result};

/// The table, for a store's migrations. `store` names the owner, so one table serves a file that has several.
pub const SCHEMA: &str = "create table outbox(effect_id integer primary key autoincrement, \
     store text not null, kind text not null, payload text not null, delivery text not null, \
     state text not null default 'pending', at integer not null); \
     create index outbox_state on outbox(store, state);";

/// How an effect is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    AtLeastOnce,
    AtMostOnce,
}

impl Delivery {
    fn word(self) -> &'static str {
        match self {
            Delivery::AtLeastOnce => "at_least_once",
            Delivery::AtMostOnce => "at_most_once",
        }
    }

    fn of(word: &str) -> Delivery {
        if word == "at_most_once" {
            Delivery::AtMostOnce
        } else {
            Delivery::AtLeastOnce
        }
    }
}

/// One effect row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effect {
    pub id: i64,
    pub kind: String,
    pub payload: String,
    pub delivery: Delivery,
    pub at: u64,
}

/// An at-most-once effect a start found without an ack: it may have run, and is never run again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    pub effect: Effect,
}

/// What a start finds: the effects to hand out again, and the ones that are lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub again: Vec<Effect>,
    pub lost: Vec<Lost>,
}

/// Writes an effect of STORE in the caller's transaction C (the one that changes the state that causes it); its id.
pub fn put(
    c: &Connection,
    store: &str,
    kind: &str,
    payload: &str,
    delivery: Delivery,
    at: u64,
) -> Result<i64> {
    c.execute(
        "insert into outbox(store, kind, payload, delivery, at) values (?1, ?2, ?3, ?4, ?5)",
        (store, kind, payload, delivery.word(), at as i64),
    )?;
    Ok(c.last_insert_rowid())
}

/// The effects that SQL selects. A column of another type than its own is an empty word (a time: 0), so one damaged row
/// does not take the others from the start: its owner finds that the payload does not decode.
fn read(c: &Connection, sql: &str, store: &str) -> Result<Vec<Effect>> {
    let mut st = c.prepare(sql)?;
    let rows = st.query_map([store], |r| {
        let word = |i: usize| r.get::<_, String>(i).unwrap_or_default();
        Ok(Effect {
            id: r.get(0)?,
            kind: word(1),
            payload: word(2),
            delivery: Delivery::of(&word(3)),
            at: r.get::<_, i64>(4).unwrap_or(0).max(0) as u64,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// STORE's effects without an ack, oldest first.
pub fn pending(c: &Connection, store: &str) -> Result<Vec<Effect>> {
    read(
        c,
        "select effect_id, kind, payload, delivery, at from outbox \
         where store = ?1 and state = 'pending' order by effect_id",
        store,
    )
}

/// Effect ID was carried out: acknowledged (the row stays, for [`prune`]). Acknowledging twice changes nothing.
pub fn ack(c: &Connection, id: i64) -> Result<()> {
    c.execute(
        "update outbox set state = 'acked' where effect_id = ?1 and state = 'pending'",
        [id],
    )?;
    Ok(())
}

/// STORE has started: every at-least-once effect without an ack is handed out again, every at-most-once one is
/// marked `lost` and returned as such. A second call finds the lost ones already marked and returns none of them.
pub fn on_start(c: &Connection, store: &str) -> Result<Start> {
    let mut start = Start::default();
    for e in pending(c, store)? {
        match e.delivery {
            Delivery::AtLeastOnce => start.again.push(e),
            Delivery::AtMostOnce => {
                c.execute(
                    "update outbox set state = 'lost' where effect_id = ?1",
                    [e.id],
                )?;
                start.lost.push(Lost { effect: e });
            }
        }
    }
    Ok(start)
}

/// Drops STORE's acknowledged and lost effects older than BEFORE; how many went.
pub fn prune(c: &Connection, store: &str, before: u64) -> Result<usize> {
    Ok(c.execute(
        "delete from outbox where store = ?1 and state != 'pending' and at < ?2",
        (store, before as i64),
    )?)
}

/// [`prune`] for every store of the file: the acknowledged and lost effects older than BEFORE go, whoever's they are; a
/// pending one never goes. How many went.
pub fn prune_all(c: &Connection, before: u64) -> Result<usize> {
    Ok(c.execute(
        "delete from outbox where state != 'pending' and at < ?1",
        [before as i64],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    // [D] pure
    #[test]
    fn an_effect_is_pending_until_it_is_acked() {
        let c = conn();
        let a = put(&c, "jobs", "start", "{}", Delivery::AtMostOnce, 10).unwrap();
        let b = put(&c, "jobs", "notice", "{}", Delivery::AtLeastOnce, 11).unwrap();
        assert!(b > a, "ids only grow");
        assert_eq!(pending(&c, "jobs").unwrap().len(), 2);
        ack(&c, a).unwrap();
        ack(&c, a).unwrap();
        let left = pending(&c, "jobs").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, b);
        assert!(
            pending(&c, "other").unwrap().is_empty(),
            "one store's, not another's"
        );
    }

    // [D] pure
    #[test]
    fn a_start_hands_out_the_at_least_once_ones_again_and_loses_the_at_most_once_ones() {
        let c = conn();
        let go = put(&c, "jobs", "go", "{}", Delivery::AtMostOnce, 10).unwrap();
        let note = put(&c, "jobs", "note", "{}", Delivery::AtLeastOnce, 11).unwrap();
        let s = on_start(&c, "jobs").unwrap();
        assert_eq!(s.again.iter().map(|e| e.id).collect::<Vec<_>>(), vec![note]);
        assert_eq!(
            s.lost.iter().map(|l| l.effect.id).collect::<Vec<_>>(),
            vec![go]
        );
        // restart is idempotent: the lost one is lost once, the other is still to hand out until it is acked
        let s2 = on_start(&c, "jobs").unwrap();
        assert!(s2.lost.is_empty());
        assert_eq!(s2.again.len(), 1);
        ack(&c, note).unwrap();
        assert_eq!(on_start(&c, "jobs").unwrap(), Start::default());
    }

    // [D] pure
    #[test]
    fn an_acked_effect_is_never_handed_out_and_prune_drops_the_old_settled_ones() {
        let c = conn();
        let a = put(&c, "jobs", "x", "{}", Delivery::AtLeastOnce, 10).unwrap();
        let b = put(&c, "jobs", "y", "{}", Delivery::AtLeastOnce, 500).unwrap();
        ack(&c, a).unwrap();
        assert_eq!(prune(&c, "jobs", 100).unwrap(), 1);
        assert_eq!(
            prune(&c, "jobs", 1_000).unwrap(),
            0,
            "a pending one is never pruned"
        );
        assert_eq!(pending(&c, "jobs").unwrap()[0].id, b);
    }

    // [D] pure (hub supervisor design, S4): the retention of every store of the file drops the old acknowledged and lost
    // effects, never a pending one, and never one newer than the cut
    #[test]
    fn outbox_retention_keeps_pending_rows() {
        let c = conn();
        let acked = put(&c, "jobs", "a", "{}", Delivery::AtLeastOnce, 10).unwrap();
        ack(&c, acked).unwrap();
        let lost = put(&c, "jobs", "l", "{}", Delivery::AtMostOnce, 10).unwrap();
        assert_eq!(on_start(&c, "jobs").unwrap().lost.len(), 1);
        let pending_old = put(&c, "jobs", "p", "{}", Delivery::AtLeastOnce, 10).unwrap();
        let recent = put(&c, "jobs", "n", "{}", Delivery::AtLeastOnce, 500).unwrap();
        ack(&c, recent).unwrap();
        let other = put(&c, "other", "o", "{}", Delivery::AtLeastOnce, 10).unwrap();
        ack(&c, other).unwrap();
        assert_eq!(
            prune_all(&c, 100).unwrap(),
            3,
            "acked, lost and another store's"
        );
        let mut left: Vec<i64> = c
            .prepare("select effect_id from outbox order by effect_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        left.sort_unstable();
        assert_eq!(left, vec![pending_old, recent]);
        assert_ne!(acked, lost);
    }
}
