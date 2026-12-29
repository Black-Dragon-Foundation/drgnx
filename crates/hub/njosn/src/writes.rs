//! The write log: every path or socket name that a unit made, with its writer. Units share one container, one `/tmp`
//! and one loopback, so a unit can read what another unit made. A read by another writer is `CrossUnit`
//! (docs/develop/njosn.md, "Data between units"). Pure data; the reducer owns the one log of a recording.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use forseti::recorded::LossReason;

/// What a write or a read is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WriteSite {
    /// A canonical path.
    Path(PathBuf),
    /// An abstract `AF_UNIX` name.
    Abstract(Vec<u8>),
}

/// Who wrote or reads: a unit (a test), or the stage (the build, nextest).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Writer {
    Unit(String),
    Stage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteLog {
    by: BTreeMap<WriteSite, BTreeSet<Writer>>,
}

impl WriteLog {
    pub fn new() -> WriteLog {
        WriteLog::default()
    }

    /// `by` made `key`.
    pub fn wrote(&mut self, key: WriteSite, by: Writer) {
        self.by.entry(key).or_default().insert(by);
    }

    /// Whether `by` may read `key` as an input: `Some(CrossUnit)` when another writer made it, else `None`.
    pub fn read(&self, key: &WriteSite, by: &Writer) -> Option<LossReason> {
        let writers = self.by.get(key)?;
        writers
            .iter()
            .any(|w| w != by)
            .then_some(LossReason::CrossUnit)
    }

    /// Whether anyone made `key` in this job.
    pub fn made(&self, key: &WriteSite) -> bool {
        self.by.contains_key(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn w(i: u8) -> Writer {
        if i == 0 {
            Writer::Stage
        } else {
            Writer::Unit(format!("u{i}"))
        }
    }

    fn key(i: u8, abstract_name: bool) -> WriteSite {
        if abstract_name {
            WriteSite::Abstract(vec![i])
        } else {
            WriteSite::Path(PathBuf::from(format!("/tmp/f{i}")))
        }
    }

    proptest! {
        /// Property test 3: a path or name that another writer made is never read as complete, and one that only the
        /// reader made, or that nobody made, is.
        #[test]
        fn a_job_made_path_read_by_another_unit_is_never_complete(
            writes in proptest::collection::vec((0u8..4, 0u8..4, any::<bool>()), 0..20),
            reads in proptest::collection::vec((0u8..4, 0u8..4, any::<bool>()), 1..20),
        ) {
            let mut log = WriteLog::new();
            let mut model: BTreeMap<WriteSite, BTreeSet<Writer>> = BTreeMap::new();
            for (k, who, abs) in &writes {
                log.wrote(key(*k, *abs), w(*who));
                model.entry(key(*k, *abs)).or_default().insert(w(*who));
            }
            for (k, who, abs) in reads {
                let want = model
                    .get(&key(k, abs))
                    .is_some_and(|ws| ws.iter().any(|x| *x != w(who)));
                let got = log.read(&key(k, abs), &w(who));
                prop_assert_eq!(got.is_some(), want);
                if want {
                    prop_assert_eq!(got, Some(LossReason::CrossUnit));
                }
            }
        }
    }

    /// The bind of one unit and the connect of another: a path and an abstract name.
    #[test]
    fn a_bind_then_a_connect_from_another_unit_is_cross_unit() {
        let mut log = WriteLog::new();
        let sock = WriteSite::Path("/tmp/s.sock".into());
        let name = WriteSite::Abstract(b"njos-test".to_vec());
        log.wrote(sock.clone(), Writer::Unit("a".into()));
        log.wrote(name.clone(), Writer::Unit("a".into()));
        for k in [&sock, &name] {
            assert_eq!(log.read(k, &Writer::Unit("a".into())), None);
            assert_eq!(
                log.read(k, &Writer::Unit("b".into())),
                Some(LossReason::CrossUnit)
            );
            assert_eq!(log.read(k, &Writer::Stage), Some(LossReason::CrossUnit));
        }
        assert_eq!(
            log.read(&WriteSite::Path("/tmp/other".into()), &Writer::Stage),
            None
        );
        assert!(log.made(&sock));
    }
}
