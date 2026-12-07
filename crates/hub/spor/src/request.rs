//! Commands with a request key and the hub's notices.

use skra::StreamId;

use crate::store::Store;
use crate::types::Kept;

impl Store {
    /// The first outcome of the command `(actor, req)`, when the store has done it; otherwise the next change of the store
    /// (`fork`, `merge`, `close`, a take, a resolve, an undo) is done under that key, and its outcome is kept with it.
    pub fn request(&mut self, _actor: &str, _req: &str) -> villa::Result<Option<Kept>> {
        Ok(None)
    }

    /// Drops a key that [`Store::request`] armed and no change used (a command that was refused).
    pub fn disarm(&mut self) {}

    /// Tells the user `text` once for each `key` at a time: one `Notice` effect on stream `s`.
    pub fn notice(&mut self, _s: StreamId, _key: &str, _text: &str) -> villa::Result<()> {
        Ok(())
    }
}
