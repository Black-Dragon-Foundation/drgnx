//! The hub's side of the results: which results a job needs, which build a check may use in place of its own, and what
//! follows when a needed result is lost. Pure: the hub's job graph is the one store, and these read it.

use std::collections::BTreeSet;

use crate::results::{Gone, Name};

/// The set that the hub sends to a runner: the results that a job names which did not end. JOBS: each job that starts from a
/// result, with that name and whether the job ended. A build that did not start yet is in it too, so a result is needed
/// before it exists.
pub fn needed<'a>(jobs: impl IntoIterator<Item = (&'a Name, bool)>) -> BTreeSet<Name> {
    jobs.into_iter()
        .filter(|(_, ended)| !ended)
        .map(|(name, _)| name.clone())
        .collect()
}

/// A build that passed, as the hub's store has it.
#[derive(Clone, Copy, Debug)]
pub struct Past<'a> {
    pub name: &'a Name,
    /// The whole input key. The project, the role and the toolchain are in it.
    pub key: &'a str,
    pub at: u64,
}

/// The build that a check may use in place of its own: the newest one whose whole input key is KEY. The commit is no key, and
/// passes of single units say nothing here. PAST holds only what a runner says that it has.
pub fn built_whole<'a>(past: impl IntoIterator<Item = Past<'a>>, key: &str) -> Option<&'a Name> {
    past.into_iter()
        .filter(|p| p.key == key)
        .max_by_key(|p| p.at)
        .map(|p| p.name)
}

/// What a check does when the result that its jobs wait for is lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// The build runs again as a job of the check, for the Nth time.
    Again { n: u32 },
    /// It was lost too often: the check ends as infra, never as red.
    Infra { why: String },
}

/// The step after the losses LOST of one check's build (the last one included). LIMIT: how often it is built again.
pub fn after_loss(lost: &[Gone], limit: u32) -> Next {
    let n = lost.len() as u32;
    if n <= limit {
        return Next::Again { n };
    }
    let why: Vec<&str> = lost.iter().map(|g| g.text()).collect();
    Next::Infra {
        why: format!("the build was lost {n} times: {}", why.join("; ")),
    }
}

/// The id of the job that builds again what job LOST built. It is made from that id alone, so each job that named the lost
/// result names the same new build, whichever of them is refused first.
pub fn again_id(lost: &str) -> String {
    format!("{lost}b")
}
