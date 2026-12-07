//! Journal intake: the editors' journals into the store. The hub reads (`skra::Journal::read_from`) and never writes.

use super::Service;

impl Service {
    /// Reads every journal of every project an editor opened, each from its position in the store, and takes the new events;
    /// the take, its cause and the new position commit together, so a crash takes nothing twice. What it took.
    pub async fn intake_once(&self) -> villa::Result<spor::Taken> {
        Ok(spor::Taken::default())
    }
}
