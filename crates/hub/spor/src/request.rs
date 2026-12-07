//! Commands with a request key and the hub's notices.

use std::collections::BTreeSet;

use skra::StreamId;

use crate::db;
use crate::store::Store;
use crate::stream_state::{STORE, StreamEvent, parse_kept};
use crate::types::Kept;

impl Store {
    /// The first outcome of the command `(actor, req)`, when the store has done it; otherwise the next change of the store
    /// (`fork`, `merge`, `close`, a take, a resolve, an undo) is done under that key, and its outcome is kept with it.
    pub fn request(&mut self, actor: &str, req: &str) -> villa::Result<Option<Kept>> {
        self.armed = None;
        if req.is_empty() {
            return Ok(None);
        }
        if let Some(body) = urdr::req::seen(&self.conn, STORE, actor, req).map_err(db)? {
            let (stream, state) = parse_kept(&body)?;
            return Ok(Some(Kept { stream, state }));
        }
        self.armed = Some((actor.to_owned(), req.to_owned()));
        Ok(None)
    }

    /// Drops a key that [`Store::request`] armed and no change used (a command that was refused).
    pub fn disarm(&mut self) {
        self.armed = None;
    }

    /// Tells the user `text` once for each `key` at a time: one `Notice` effect on stream `s`.
    pub fn notice(&mut self, s: StreamId, key: &str, text: &str) -> villa::Result<()> {
        self.run(
            s,
            &StreamEvent::Notice {
                key: key.to_owned(),
                text: text.to_owned(),
            },
            &[s],
            BTreeSet::new(),
        )?;
        Ok(())
    }
}
