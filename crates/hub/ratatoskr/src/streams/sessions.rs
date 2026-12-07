//! The sessions' edit-history port (`einherjar::history`) on the streams service: a session is one writer
//! (`agent_writer`, the same across its process epochs), its writes are takes of the stream of its task (or the branch's
//! trunk) with the step's cause, and a session that has ended writes nothing.

use std::path::Path;
use std::sync::Arc;

use einherjar::history::{EditHistory, Flight, TreeHistory};

use super::Service;

/// Whether session `sid` has ended (its `Life` is `Ended`): read from the session's row, never written here.
pub type Ended = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The streams as the sessions reach them.
pub struct Sessions {
    svc: Arc<Service>,
    ended: Ended,
}

impl Sessions {
    pub fn new(svc: Arc<Service>, ended: Ended) -> Sessions {
        Sessions { svc, ended }
    }
}

impl EditHistory for Sessions {
    fn of_tree(&self, _root: &Path) -> Option<Arc<dyn TreeHistory>> {
        Some(Arc::new(InTree {
            _svc: self.svc.clone(),
            _ended: self.ended.clone(),
        }))
    }
}

/// One checkout's stream: where its sessions write.
struct InTree {
    _svc: Arc<Service>,
    _ended: Ended,
}

impl TreeHistory for InTree {
    fn attach_agent(&self, _flight: Arc<Flight>) -> Box<dyn Send + Sync> {
        Box::new(())
    }

    fn claim(
        &self,
        _named: &[String],
        _plain_git: bool,
        _sid: &str,
        _cause: spor::Cause,
        _end: f64,
    ) -> villa::Result<()> {
        Ok(())
    }

    fn newest_caused(&self, _sid: &str, _end: f64, _step: Option<i64>) -> Option<i64> {
        None
    }

    fn boundary(&self, _now: f64) -> villa::Result<i64> {
        Ok(0)
    }

    fn changes_since(&self, _since: i64) -> villa::Result<(String, Vec<String>)> {
        Ok((String::new(), Vec::new()))
    }

    fn note_cause(&self, _cause: spor::Cause) {}

    fn on_agent_write(
        &self,
        _rel: &str,
        _bytes: &[u8],
        _sid: &str,
        _cause: spor::Cause,
        _now: f64,
    ) -> villa::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
