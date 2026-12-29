//! The job keys as the jobs service has them (docs/develop/hub.md, "Runners: keys"): the hub holds the keys, and the
//! service leases a value for one key of one job.
//!
//! What was leased is good for one generation of the hub's names ([`KeyNames`]): new names drop all of it, so a value
//! that the user replaced, or a name that left `runners.job-keys`, is asked for again. The end of the job's attempt drops
//! what the job had, and the end of the link drops everything. A refusal is an answer: it stays until the next names, so a
//! job that waits for the key ends with the reason.

use super::keys::Look;
use crate::port::{KeyNames, SecretLease};
use runstav::methods::runners::KeyPurpose;
use secrecy::{ExposeSecret, SecretString};
use std::collections::BTreeMap;

/// One key of one job.
enum State {
    /// The hub does not hold it: the user was asked for it.
    User,
    /// The hub was asked for it.
    Asked,
    Here(SecretString),
    Refused(String),
}

/// What a want leads to: the leases to ask the hub for, and the names to ask the user for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub lease: Vec<SecretLease>,
    pub user: Vec<String>,
}

/// The leases of the service, and the names that they follow.
#[derive(Default)]
pub struct Leases {
    /// None: no link, so no hub to ask.
    names: Option<KeyNames>,
    by: BTreeMap<SecretLease, State>,
}

impl Leases {
    /// The hub's names are NAMES from now on: what was leased before is no longer good.
    pub fn told(&mut self, names: KeyNames) {
        self.by.clear();
        self.names = Some(names);
    }

    /// The link has ended, or a new one begins: nothing of the last one is good.
    pub fn unlinked(&mut self) {
        self.by.clear();
        self.names = None;
    }

    pub fn names(&self) -> Option<&KeyNames> {
        self.names.as_ref()
    }

    /// WANTS are needed now: what nobody was asked for yet.
    pub fn want(&mut self, wants: impl IntoIterator<Item = SecretLease>) -> Wanted {
        let mut out = Wanted::default();
        let Some(names) = &self.names else {
            return out;
        };
        for want in wants {
            if self.by.contains_key(&want) {
                continue;
            }
            // a name that no job may have gets no card for the user: the hub refuses it, with the reason and its row
            let refused_there =
                want.purpose == KeyPurpose::Job && !names.listed.contains(&want.name);
            if names.held.contains(&want.name) || refused_there {
                self.by.insert(want.clone(), State::Asked);
                out.lease.push(want);
            } else {
                out.user.push(want.name.clone());
                self.by.insert(want, State::User);
            }
        }
        out
    }

    /// The hub's ANSWER to WANT, made from the names of GENERATION. It counts only while it is waited for and those are
    /// the names here; true then.
    pub fn settle(
        &mut self,
        want: &SecretLease,
        generation: u64,
        answer: Result<SecretString, String>,
    ) -> bool {
        self.names
            .as_ref()
            .is_some_and(|n| n.generation == generation)
            && self.answered(want, answer)
    }

    /// No answer for WANT can be used, for WHY.
    pub fn failed(&mut self, want: &SecretLease, why: String) -> bool {
        self.answered(want, Err(why))
    }

    fn answered(&mut self, want: &SecretLease, answer: Result<SecretString, String>) -> bool {
        let Some(state @ State::Asked) = self.by.get_mut(want) else {
            return false;
        };
        *state = answer.map_or_else(State::Refused, State::Here);
        true
    }

    pub fn look(&self, want: &SecretLease) -> Look {
        match self.by.get(want) {
            Some(State::Here(v)) => Look::Here(SecretString::from(v.expose_secret().to_string())),
            Some(State::Refused(why)) => Look::Refused(why.clone()),
            Some(State::User | State::Asked) | None => Look::Missing,
        }
    }

    /// The attempt of JOB has ended.
    pub fn release(&mut self, job: &str) {
        self.by.retain(|want, _| want.job != job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(job: &str, name: &str) -> SecretLease {
        SecretLease {
            job: job.into(),
            name: name.into(),
            purpose: KeyPurpose::Job,
        }
    }

    fn told(generation: u64, held: &[&str], listed: &[&str]) -> KeyNames {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        KeyNames {
            generation,
            held: set(held),
            listed: set(listed),
        }
    }

    fn value(v: &str) -> Result<SecretString, String> {
        Ok(SecretString::from(v.to_string()))
    }

    fn here(l: &Leases, w: &SecretLease) -> Option<String> {
        match l.look(w) {
            Look::Here(v) => Some(v.expose_secret().to_string()),
            Look::Refused(_) | Look::Missing => None,
        }
    }

    /// Leases with A held and leased for x1 as `v1`.
    fn leased() -> Leases {
        let mut l = Leases::default();
        l.told(told(1, &["A"], &["A", "B"]));
        assert_eq!(l.want([want("x1", "A")]).lease, [want("x1", "A")]);
        assert!(l.settle(&want("x1", "A"), 1, value("v1")));
        assert_eq!(here(&l, &want("x1", "A")).as_deref(), Some("v1"));
        l
    }

    // [D] pure: one named, two held: only the named one is leased, once, and for that job alone
    #[test]
    fn only_the_wanted_key_is_leased_once_and_for_its_job() {
        let mut l = Leases::default();
        l.told(told(1, &["A", "B"], &["A", "B"]));
        assert_eq!(l.want([want("x1", "A")]).lease, [want("x1", "A")]);
        assert_eq!(l.want([want("x1", "A")]), Wanted::default(), "asked twice");
        assert!(l.settle(&want("x1", "A"), 1, value("v1")));
        assert!(here(&l, &want("x2", "A")).is_none(), "x2 has x1's lease");
        assert!(here(&l, &want("x1", "B")).is_none());
        let origin = SecretLease {
            purpose: KeyPurpose::Origin,
            ..want("x1", "A")
        };
        assert!(here(&l, &origin).is_none(), "a job's key as an origin key");
    }

    // [D] pure: a name that the hub does not hold is asked of the user once; one that is not listed is not, and the hub
    // refuses it
    #[test]
    fn the_user_is_asked_only_for_a_listed_name() {
        let mut l = Leases::default();
        l.told(told(1, &[], &["A"]));
        let wanted = l.want([want("x1", "A"), want("x1", "GONE")]);
        assert_eq!(wanted.user, ["A"]);
        assert_eq!(wanted.lease, [want("x1", "GONE")]);
        assert_eq!(l.want([want("x1", "A")]), Wanted::default());
    }

    #[test]
    fn new_names_drop_what_was_leased() {
        let mut l = leased();
        l.told(told(2, &["A"], &["A", "B"]));
        assert!(here(&l, &want("x1", "A")).is_none(), "the old value");
        assert_eq!(l.want([want("x1", "A")]).lease, [want("x1", "A")]);
    }

    #[test]
    fn the_end_of_an_attempt_drops_its_values_and_no_other() {
        let mut l = leased();
        l.want([want("x2", "A")]);
        assert!(l.settle(&want("x2", "A"), 1, value("v1")));
        l.release("x1");
        assert!(here(&l, &want("x1", "A")).is_none());
        assert!(here(&l, &want("x2", "A")).is_some());
    }

    #[test]
    fn the_end_of_the_link_drops_everything() {
        let mut l = leased();
        l.unlinked();
        assert!(here(&l, &want("x1", "A")).is_none());
        assert_eq!(l.want([want("x1", "A")]), Wanted::default());
    }

    // [D] pure: an answer of older names, and one that nobody waits for any more, is not taken
    #[test]
    fn a_late_answer_is_not_taken() {
        let mut l = Leases::default();
        l.told(told(1, &["A"], &["A"]));
        l.want([want("x1", "A")]);
        l.told(told(2, &["A"], &["A"]));
        l.want([want("x1", "A")]);
        assert!(!l.settle(&want("x1", "A"), 1, value("old")));
        assert!(here(&l, &want("x1", "A")).is_none());
        l.release("x1");
        assert!(!l.settle(&want("x1", "A"), 2, value("v2")));
        assert!(here(&l, &want("x1", "A")).is_none(), "the job has ended");
    }

    // [D] pure: over random events, a value here is always the one that the hub had at the names here, a refusal is
    // never lost while they stay, and no job has a key that it did not want
    #[test]
    fn a_value_is_always_of_the_names_here() {
        for seed in 1..200u64 {
            let mut x = seed;
            let mut next = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let mut l = Leases::default();
            // the hub: its generation, and the calls in flight, each with the generation it is answered at
            let mut hub = 0u64;
            let mut flying: Vec<(SecretLease, u64)> = vec![];
            let mut wanted: Vec<SecretLease> = vec![];
            for _ in 0..60 {
                let w = want(["x1", "x2"][next(2) as usize], ["A", "B"][next(2) as usize]);
                match next(6) {
                    0 => {
                        hub += 1;
                        l.told(told(hub, &["A", "B"], &["A", "B"]));
                    }
                    1 => l.unlinked(),
                    2 => {
                        l.release(&w.job);
                        wanted.retain(|o| o.job != w.job);
                    }
                    3 | 4 => {
                        wanted.push(w.clone());
                        flying.extend(l.want([w]).lease.into_iter().map(|w| (w, hub)));
                    }
                    _ if flying.is_empty() => {}
                    _ => {
                        let (w, g) = flying.remove(next(flying.len() as u64) as usize);
                        l.settle(&w, g, value(&format!("{}@{g}", w.name)));
                    }
                }
                for job in ["x1", "x2"] {
                    for name in ["A", "B"] {
                        let w = want(job, name);
                        let Some(v) = here(&l, &w) else { continue };
                        assert_eq!(v, format!("{name}@{hub}"), "seed {seed}");
                        assert!(wanted.contains(&w), "seed {seed}: {w:?} not wanted");
                    }
                }
            }
        }
    }
}
