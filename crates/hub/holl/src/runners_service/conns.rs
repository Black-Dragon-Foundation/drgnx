//! The clients' connections of the hub's that have calls open here. A connection can close while its call to follow a log
//! still runs, and that call would follow it after the close; so what the connection follows ends at the close, and again
//! at the end of its last open call.

use super::compose::Inner;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Open {
    calls: usize,
    closed: bool,
}

/// The connections with an open call, by id.
#[derive(Default)]
pub(super) struct Conns(Mutex<BTreeMap<u64, Open>>);

/// An open call of a connection.
pub(super) struct Call {
    inner: Arc<Inner>,
    conn: u64,
}

impl Inner {
    /// A call of connection CONN is open until the guard drops.
    pub(super) fn call_of(self: &Arc<Self>, conn: u64) -> Call {
        saman::lock(&self.conns.0).entry(conn).or_default().calls += 1;
        Call {
            inner: self.clone(),
            conn,
        }
    }

    /// Connection CONN has closed: what it follows ends.
    pub(super) fn conn_closed(&self, conn: u64) {
        if let Some(open) = saman::lock(&self.conns.0).get_mut(&conn) {
            open.closed = true;
        }
        self.runner.conn_closed(conn);
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let last_of_closed = {
            let mut conns = saman::lock(&self.inner.conns.0);
            let Some(open) = conns.get_mut(&self.conn) else {
                return;
            };
            open.calls -= 1;
            let (last, closed) = (open.calls == 0, open.closed);
            if last {
                conns.remove(&self.conn);
            }
            last && closed
        };
        if last_of_closed {
            self.inner.runner.conn_closed(self.conn);
        }
    }
}
