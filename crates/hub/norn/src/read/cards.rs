//! The cards readers (Task 5): `drgnx-coord-cards` and `drgnx-coord-card`.

use crate::store::{CoordError, Tx};
use serde::Serialize;
use serde_json::Value;

/// The columns of a card row, as literal text, so a statement is `concat!`ed at compile time.
macro_rules! cols {
    () => {
        "id, job, task, kind, title, data, state, at, settled_at, choice, ref"
    };
}

const COLS: &str = cols!();

/// One card row, typed.  `data` is the stored JSON; `reference` is an `ask` card's question event.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Card {
    pub id: i64,
    pub job: Option<String>,
    pub task: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub data: Option<Value>,
    pub state: Option<String>,
    pub at: Option<f64>,
    pub settled_at: Option<f64>,
    pub choice: Option<String>,
    pub reference: Option<i64>,
}

/// The row mapper (a macro: `norn` does not name rusqlite's `Row` type).
macro_rules! row {
    () => {
        |r| {
            let data: Option<String> = r.get(5)?;
            Ok(Card {
                id: r.get(0)?,
                job: r.get(1)?,
                task: r.get(2)?,
                kind: r.get(3)?,
                title: r.get(4)?,
                data: data.and_then(|d| serde_json::from_str(&d).ok()),
                state: r.get(6)?,
                at: r.get(7)?,
                settled_at: r.get(8)?,
                choice: r.get(9)?,
                reference: r.get(10)?,
            })
        }
    };
}

/// Whether card C waits on the user: open, or settled with a failed follow-up (`norn::lifecycle::card`).
pub fn waits_on_the_user(c: &Card) -> bool {
    match c.state.as_deref() {
        Some("open") => true,
        Some("settled") => {
            c.data
                .as_ref()
                .and_then(|d| d["state"]["follow_up"].as_str())
                == Some("failed")
        }
        _ => false,
    }
}

/// `job`'s cards (only those in `state` when given; `open`: every card that waits on the user, a failed follow-up's
/// too), newest first.
pub fn cards(conn: &Tx, job: &str, state: Option<&str>) -> Result<Vec<Card>, CoordError> {
    let mut st = conn.prepare(concat!(
        "select ",
        cols!(),
        " from card where job = ?1 order by id desc"
    ))?;
    let rows = st.query_map([job], row!())?;
    let mut out = Vec::new();
    for c in rows {
        let c: Card = c?;
        let keep = match state {
            None => true,
            Some("open") => waits_on_the_user(&c),
            Some(s) => c.state.as_deref() == Some(s),
        };
        if keep {
            out.push(c);
        }
    }
    Ok(out)
}

/// Card `id`, or `None`.
pub fn card(conn: &Tx, id: i64) -> Result<Option<Card>, CoordError> {
    match conn.query_row(
        &format!("select {COLS} from card where id = ?1"),
        [id],
        row!(),
    ) {
        Ok(c) => Ok(Some(c)),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The open `budget` cards that paused session SID, the oldest first.
pub fn budget_cards_of(conn: &Tx, sid: &str) -> Result<Vec<Card>, CoordError> {
    let mut st = conn.prepare(concat!(
        "select ",
        cols!(),
        " from card where kind = 'budget' and state = 'open' order by id"
    ))?;
    let rows = st.query_map([], row!())?;
    let mut out = Vec::new();
    for c in rows {
        let c: Card = c?;
        let paused = c.data.as_ref().and_then(|d| d["sessions"].as_array());
        if paused.is_some_and(|s| s.iter().any(|s| s == sid)) {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::legacy_db;

    #[test]
    fn cards_come_newest_first_filtered_by_state_with_their_data() {
        let c = legacy_db();
        c.execute_batch(
            "insert into card (id, job, kind, title, data, state, at) values
               (1, 'j', 'ask', 'a', '{\"gate\":true}', 'open', 1), (2, 'j', 'rate', 'b', null, 'settled', 2),
               (3, 'k', 'ask', 'c', null, 'open', 3);",
        )
        .unwrap();
        let all = cards(&c, "j", None).unwrap();
        assert_eq!(all.iter().map(|c| c.id).collect::<Vec<_>>(), [2, 1]);
        let open = cards(&c, "j", Some("open")).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].data, Some(serde_json::json!({"gate": true})));
        assert!(card(&c, 9).unwrap().is_none());
    }

    #[test]
    fn the_open_budget_cards_of_a_session_are_the_ones_that_name_it() {
        let c = legacy_db();
        c.execute_batch(
            "insert into card (id, kind, data, state, at) values
               (1, 'budget', '{\"sessions\":[\"a\",\"b\"]}', 'open', 1),
               (2, 'budget', '{\"sessions\":[\"b\"]}', 'open', 2),
               (3, 'budget', '{\"sessions\":[\"a\"]}', 'settled', 3),
               (4, 'ask', '{\"sessions\":[\"a\"]}', 'open', 4),
               (5, 'budget', null, 'open', 5);",
        )
        .unwrap();
        let ids = |sid| -> Vec<i64> {
            let cards = budget_cards_of(&c, sid).unwrap();
            cards.iter().map(|c| c.id).collect()
        };
        assert_eq!(ids("a"), [1]);
        assert_eq!(ids("b"), [1, 2]);
        assert!(ids("c").is_empty());
    }
}
