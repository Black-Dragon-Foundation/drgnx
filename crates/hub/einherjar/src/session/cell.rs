//! A session's cell: the one in-memory owner of its row ([`life::Row`], kept in `asession`), the watch its waiters
//! look at, and the process that serves it now (a [`Session`], the process half: it holds no row state).  The hub's
//! table holds the cells; a launch lands its process on the cell, an end drops the cell.
//!
//! Lock order: the cell (its row, then its process slot), then the process's `State`; no `.await` while either is
//! held.

use super::*;

pub struct SessionCell {
    pub id: String,
    /// Changed only by [`life::transition`], through [`Session::locked`] (or the cell's own steps when no process
    /// serves it).
    row: Mutex<life::Row>,
    /// Moves at every event applied to the row, and when the process serving it changes: what a joiner waits on.
    life_tx: tokio::sync::watch::Sender<u64>,
    /// The process serving the session now (none: none was launched yet, or it is gone).
    process: Mutex<Option<Arc<Session>>>,
}

impl SessionCell {
    /// Session ID's cell, its row ROW.
    pub fn new(id: &str, row: life::Row) -> Arc<SessionCell> {
        Arc::new(SessionCell {
            id: id.to_owned(),
            row: Mutex::new(row),
            life_tx: tokio::sync::watch::channel(0).0,
            process: Mutex::new(None),
        })
    }

    /// The row as it stands.
    pub fn row(&self) -> life::Row {
        lock(&self.row).clone()
    }

    /// Where the session is now.
    pub fn life(&self) -> life::Life {
        lock(&self.row).life.clone()
    }

    /// The row, locked: first in the lock order.
    pub(super) fn lock_row(&self) -> MutexGuard<'_, life::Row> {
        lock(&self.row)
    }

    /// Whoever waits on this session's life looks again.
    pub fn changed(&self) {
        self.life_tx.send_modify(|n| *n += 1);
    }

    /// Changes of this session's life: an event applied, its process replaced.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.life_tx.subscribe()
    }

    /// The process serving the session now.
    pub fn process(&self) -> Option<Arc<Session>> {
        lock(&self.process).clone()
    }

    /// S serves the session from now on, unless a newer launch of it does (a launch of an older epoch that lands late
    /// is not the session's): false then.
    pub fn install(&self, s: Arc<Session>) -> bool {
        {
            let mut slot = lock(&self.process);
            if let Some(o) = slot.as_ref()
                && o.epoch() > s.epoch()
            {
                tracing::warn!(
                    sid = self.id,
                    kept = o.epoch(),
                    late = s.epoch(),
                    "a late launch is not installed"
                );
                return false;
            }
            *slot = Some(s);
        }
        self.changed();
        true
    }

    /// S serves the session no more (a newer process in the slot stays).
    pub fn uninstall(&self, s: &Arc<Session>) {
        let mut slot = lock(&self.process);
        if slot.as_ref().is_some_and(|o| Arc::ptr_eq(o, s)) {
            *slot = None;
        }
    }
}

/// A process's `State` locked with its cell's row, in the lock order (the row first): what a step of the session's
/// life holds.  It reads as the `State`.
pub(super) struct Locked<'a> {
    pub(super) row: MutexGuard<'a, life::Row>,
    st: MutexGuard<'a, State>,
}

impl std::ops::Deref for Locked<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.st
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.st
    }
}

impl Locked<'_> {
    /// EV through the turn core ([`State::turn_step`]).
    pub(super) fn turn_step(&mut self, ev: TurnEvent) -> Stepped {
        let row = &mut *self.row;
        self.st.turn_step(row, ev)
    }

    /// EV through the session's one writer ([`State::life_step`]).
    pub(super) fn life_step(&mut self, ev: life::Event) -> Stepped {
        let row = &mut *self.row;
        self.st.life_step(row, ev)
    }
}

impl Session {
    /// This process's `State` with its cell's row, both locked (the row first).
    pub(super) fn locked(&self) -> Locked<'_> {
        // lock order: the cell's row, then the process's State
        let row = self.cell.lock_row();
        let st = lock(&self.state);
        Locked { row, st }
    }

    /// The session's cell.
    pub fn cell(&self) -> &Arc<SessionCell> {
        &self.cell
    }
}
