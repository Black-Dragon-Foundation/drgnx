//! The results of builds: what each build made, under a name that stands for that one build
//! (docs/develop/forseti.md, "Results of builds"). Pure: the runner's register keeps one [`Results`] and changes it by
//! [`Results::transition`] only; the hub reads the answers and decides with [`crate::needs`]. It names no tool and no stage.
//!
//! ```text
//! begin --> Making --end--> Ready --evict (only when no job needs it)--> Gone{evicted}
//!             |               +-----lost--------> Gone{unreadable | removed by the user}
//!             |               +-----restart-----> Gone{power loss}   (another boot, and a part was not on the disk)
//!             +--cut--------> Gone{not finished}
//!             +--restart----> Gone{crashed | power loss}   (no process of the job lives)
//! ```
//!
//! A result is a list of parts, top first. A part is one folder of files that nobody writes in after its job ended. A new
//! build puts its own part on the parts of the result it started from, so no event of one result changes another one. Two
//! events touch a `Ready` result and neither changes the files that a job reads: a sync (its parts are on the disk) and
//! the flat folder, which holds the same files in one part.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// The name of a result: the job that built it, and the output.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Name {
    pub job: String,
    pub output: String,
}

impl Name {
    pub fn new(job: &str, output: &str) -> Name {
        Name {
            job: job.into(),
            output: output.into(),
        }
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.job, self.output)
    }
}

/// A result that a runner has and that a job may start from: its build passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldResult {
    pub name: Name,
    /// The whole input key of its build ([`Record::key`]).
    pub key: String,
}

/// One folder of files, by its name in the pool.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Part(pub String);

/// Who may start from a result: the PARTITION (project, trust, role, toolchain, lock files, output) and the SHARE of the
/// stages whose output is alike.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub partition: String,
    pub share: String,
}

/// Why a result is not there any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gone {
    /// The job did not end by itself: a cancel, a stop or a kill.
    NotFinished,
    /// The job's process ended while the runner was down.
    Crashed,
    /// The machine started again before the files were known to be on the disk.
    PowerLoss,
    /// The files cannot be read or mounted, or a job that ran over them had to compile: a unit is not there. One word for
    /// both, so a hub and a runner of two versions understand each other.
    Unreadable,
    /// No job needed it, and the disk plan removed it.
    Evicted,
    /// The user removed it.
    ByUser,
    /// The runner has no record of it.
    NoRecord,
    /// The machine that has it left the fleet.
    NoMachine,
    /// The machine that has it can never take the job that needs it.
    WrongMachine,
}

impl Gone {
    /// The reason in words, for `jobs why`.
    pub fn text(self) -> &'static str {
        match self {
            Gone::NotFinished => "its job did not end by itself",
            Gone::Crashed => "its job ended while the runner was down",
            Gone::PowerLoss => "the machine started again before its files were on the disk",
            Gone::Unreadable => "its files cannot be read, or a job over them had to compile",
            Gone::Evicted => "no job needed it and the disk was full",
            Gone::ByUser => "the user removed it",
            Gone::NoRecord => "the runner has no record of it",
            Gone::NoMachine => "the machine that has it is not in the fleet any more",
            Gone::WrongMachine => "the machine that has it can never take the job",
        }
    }

    /// Whether this may happen to a result that a job needs.
    pub fn may_meet_a_need(self) -> bool {
        self != Gone::Evicted
    }
}

/// How a result stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum State {
    /// Its job runs: it writes in OWN and reads the parts BELOW (top first).
    Making {
        own: Part,
        below: Vec<Part>,
    },
    /// Its job ended by itself. SOURCE names the record of the tree (the file list and the times); PASSED: the job passed.
    Ready {
        parts: Vec<Part>,
        source: String,
        passed: bool,
    },
    Gone {
        why: Gone,
    },
}

impl State {
    /// The parts that this state has, top first.
    pub fn parts(&self) -> impl Iterator<Item = &Part> {
        let (own, parts): (Option<&Part>, &[Part]) = match self {
            State::Making { own, below } => (Some(own), below),
            State::Ready { parts, .. } => (None, parts),
            State::Gone { .. } => (None, &[]),
        };
        own.into_iter().chain(parts)
    }
}

/// The record of one result. KEY is the whole input key of the job: its stage and each file of its tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: Name,
    pub place: Place,
    pub key: String,
    /// The order in which the results began.
    pub seq: u64,
    pub state: State,
}

/// The job that a mount is for: the partition it may read, and the whole input key of the tree it runs on.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    pub partition: &'a str,
    pub key: &'a str,
}

/// Why a job cannot start from the result that it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Its build runs.
    NotReady,
    /// Its build is red.
    Red,
    Gone(Gone),
    /// It is of another partition: a gate never reads what an author built.
    OtherPartition,
    /// It was built from other files.
    WrongTree,
}

impl Refused {
    /// Why the result is lost for the job that names it, so its build must run again. None: another build of the same
    /// files does not help, since the job names a result of other files.
    pub fn lost(self) -> Option<Gone> {
        match self {
            Refused::Gone(why) => Some(why),
            // the hub offers a job only after its build passed: a runner that says otherwise lost that end
            Refused::NotReady | Refused::Red => Some(Gone::NotFinished),
            Refused::OtherPartition => Some(Gone::NoRecord),
            Refused::WrongTree => None,
        }
    }
}

/// How many parts a result may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Depth {
    /// A result of this many parts is owed a flat folder.
    pub most: usize,
    /// The most parts that one mount takes.
    pub mount: usize,
}

impl Depth {
    /// No bound: a new build has no part under it (the file system stacks nothing).
    pub const ANY: Depth = Depth {
        most: usize::MAX,
        mount: usize::MAX,
    };

    /// The depth where one mount takes MOUNT parts and the setting `disk.stack-max` is SET: the smaller one binds. One part
    /// is flat already, so the least is two.
    pub fn of(mount: usize, set: usize) -> Depth {
        Depth {
            most: mount.min(set).max(2),
            mount,
        }
    }

    /// Whether a new build may put its part on a result of PARTS parts. One of exactly `most` parts waits for its flat
    /// folder, so no chain of builds gets deeper than `most`; the result that it was built from has one part fewer and is a
    /// start until then. One that is deeper was made under a larger depth: it is a start while the mount has room, so a
    /// smaller depth makes no build cold.
    pub fn leaves_room(self, parts: usize) -> bool {
        parts < self.mount && parts != self.most
    }
}

/// What happens to the results.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The job of NAME starts to write in the new part OWN. FROM: the result it starts from (none: it starts empty).
    Begin {
        name: Name,
        place: Place,
        key: String,
        own: Part,
        from: Option<Name>,
    },
    /// The job ended by itself, with a pass or a red.
    End {
        name: Name,
        source: String,
        passed: bool,
    },
    /// The job did not end by itself.
    Cut { name: Name },
    /// The disk plan takes a result: refused when a job needs it.
    Evict { name: Name },
    /// The files are lost (`Unreadable`), or the user removes them (`ByUser`).
    Lost { name: Name, why: Gone },
    /// A sync ended that began when these PARTS were closed; a part that a job still writes stays not durable.
    Synced { parts: Vec<Part> },
    /// FLAT holds the files that the parts FROM of NAME show together, and its names are on the disk. Refused when a part
    /// is not durable: a flat folder is never half after a power cut.
    Flattened {
        name: Name,
        from: Vec<Part>,
        flat: Part,
    },
    /// The hub's whole set of the results that a job needs.
    Needed { names: BTreeSet<Name> },
    /// The runner started. LIVE: the results whose job still has a process. BOOT: the machine's boot id.
    Restart { live: BTreeSet<Name>, boot: String },
}

/// Every result of a runner, and what the hub needs of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Results {
    records: Vec<Record>,
    needed: BTreeSet<Name>,
    /// The parts that a sync covered.
    durable: BTreeSet<Part>,
    /// Each part whose files a flat folder has too, with that folder.
    #[serde(default)]
    joined: BTreeMap<Part, Part>,
    boot: String,
    seq: u64,
}

impl Results {
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn get(&self, name: &Name) -> Option<&Record> {
        self.records.iter().find(|r| r.name == *name)
    }

    pub fn needed(&self) -> &BTreeSet<Name> {
        &self.needed
    }

    /// The one writer: the results after E. An event that the state of its result has no exit for is refused, and nothing
    /// changes.
    pub fn transition(&mut self, e: &Event) -> villa::Result<()> {
        let mut n = self.clone();
        n.step(e)?;
        let named: BTreeSet<Part> = n.parts().into_iter().cloned().collect();
        n.durable.retain(|p| named.contains(p));
        n.joined
            .retain(|p, flat| named.contains(p) && named.contains(flat));
        *self = n;
        Ok(())
    }

    fn step(&mut self, e: &Event) -> villa::Result<()> {
        match e {
            Event::Begin {
                name,
                place,
                key,
                own,
                from,
            } => {
                let runs = self
                    .get(name)
                    .is_some_and(|r| matches!(r.state, State::Making { .. }));
                if runs || self.parts().contains(own) {
                    return Err(villa::Error::refused(format!(
                        "{name} is being made, or its folder {} is on record already",
                        own.0
                    )));
                }
                let below = match from {
                    None => vec![],
                    Some(from) => self.start_parts(from, place)?,
                };
                // the next attempt of a job takes the place of what the last one left
                self.records.retain(|r| r.name != *name);
                self.seq += 1;
                self.records.push(Record {
                    name: name.clone(),
                    place: place.clone(),
                    key: key.clone(),
                    seq: self.seq,
                    state: State::Making {
                        own: own.clone(),
                        below,
                    },
                });
            }
            Event::End {
                name,
                source,
                passed,
            } => {
                let r = self.making(name)?;
                if let State::Making { own, below } = &r.state {
                    let parts = std::iter::once(own).chain(below).cloned().collect();
                    r.state = State::Ready {
                        parts,
                        source: source.clone(),
                        passed: *passed,
                    };
                }
            }
            Event::Cut { name } => {
                self.making(name)?.state = State::Gone {
                    why: Gone::NotFinished,
                };
            }
            Event::Evict { name } => {
                if self.needed.contains(name) {
                    return Err(villa::Error::refused(format!("a job needs {name}")));
                }
                self.ready(name)?.state = State::Gone { why: Gone::Evicted };
            }
            Event::Lost { name, why } => {
                if !matches!(why, Gone::Unreadable | Gone::ByUser) {
                    return Err(villa::Error::refused(format!(
                        "{name} cannot be lost this way: {}",
                        why.text()
                    )));
                }
                self.ready(name)?.state = State::Gone { why: *why };
            }
            Event::Synced { parts } => {
                // a sync says nothing of a part that a job still writes
                let owed: BTreeSet<Part> = self.owed_sync().into_iter().cloned().collect();
                self.durable
                    .extend(parts.iter().filter(|p| owed.contains(p)).cloned());
            }
            Event::Flattened { name, from, flat } => {
                let known = self.parts().contains(flat);
                // the flat folder links the files of its parts: they must be on the disk before it can be
                let whole = from.iter().all(|p| self.durable.contains(p));
                let r = self.ready(name)?;
                match &mut r.state {
                    State::Ready { parts, .. } if parts == from && whole && !known => {
                        *parts = vec![flat.clone()];
                    }
                    _ => {
                        return Err(villa::Error::refused(format!(
                            "the flat folder {} is not of the durable parts that {name} has",
                            flat.0
                        )));
                    }
                }
                self.durable.insert(flat.clone());
                let from = from.iter().cloned();
                self.joined.extend(from.map(|p| (p, flat.clone())));
            }
            Event::Needed { names } => {
                self.needed.clone_from(names);
                // the hub keeps the reason of an end with its job; here it stays only for a need that asks for it
                self.records
                    .retain(|r| !matches!(r.state, State::Gone { .. }) || names.contains(&r.name));
            }
            Event::Restart { live, boot } => {
                let rebooted = *boot != self.boot;
                self.boot.clone_from(boot);
                for r in &mut self.records {
                    let why = match &r.state {
                        State::Making { .. } if rebooted => Gone::PowerLoss,
                        State::Making { .. } if !live.contains(&r.name) => Gone::Crashed,
                        State::Ready { parts, .. }
                            if rebooted && parts.iter().any(|p| !self.durable.contains(p)) =>
                        {
                            Gone::PowerLoss
                        }
                        _ => continue,
                    };
                    r.state = State::Gone { why };
                }
            }
        }
        Ok(())
    }

    /// The parts of FROM, for a new build of PLACE.
    fn start_parts(&self, from: &Name, place: &Place) -> villa::Result<Vec<Part>> {
        match self.get(from) {
            Some(Record {
                place: p,
                state: State::Ready { parts, .. },
                ..
            }) if p == place => Ok(parts.clone()),
            _ => Err(villa::Error::refused(format!(
                "a build cannot start from {from}: it is not ready in this partition and share"
            ))),
        }
    }

    fn making(&mut self, name: &Name) -> villa::Result<&mut Record> {
        self.in_state(name, "being made", |s| matches!(s, State::Making { .. }))
    }

    fn ready(&mut self, name: &Name) -> villa::Result<&mut Record> {
        self.in_state(name, "ready", |s| matches!(s, State::Ready { .. }))
    }

    fn in_state(
        &mut self,
        name: &Name,
        word: &str,
        is: impl Fn(&State) -> bool,
    ) -> villa::Result<&mut Record> {
        self.records
            .iter_mut()
            .find(|r| r.name == *name && is(&r.state))
            .ok_or_else(|| villa::Error::refused(format!("{name} is not {word}")))
    }

    /// Every part that a record names. A folder of the pool that is not here, and whose lock is free, is removed.
    pub fn parts(&self) -> BTreeSet<&Part> {
        self.records.iter().flat_map(|r| r.state.parts()).collect()
    }

    /// The parts of ended builds that no sync covered.
    pub fn owed_sync(&self) -> BTreeSet<&Part> {
        self.records
            .iter()
            .filter_map(|r| match &r.state {
                State::Ready { parts, .. } => Some(parts),
                _ => None,
            })
            .flatten()
            .filter(|p| !self.durable.contains(p))
            .collect()
    }

    /// The results that the disk plan may take: ended, and no job needs them.
    pub fn evictable(&self) -> impl Iterator<Item = &Record> {
        self.records
            .iter()
            .filter(|r| matches!(r.state, State::Ready { .. }) && !self.needed.contains(&r.name))
    }

    /// The results that have PART: a build that runs over it too.
    pub fn users<'a>(&'a self, part: &'a Part) -> impl Iterator<Item = &'a Record> {
        self.records
            .iter()
            .filter(move |r| r.state.parts().any(|p| p == part))
    }

    /// The parts that the disk plan may take: each result that has one is ended, and no job needs it.
    pub fn spare(&self) -> BTreeSet<&Part> {
        let free: BTreeSet<&Name> = self.evictable().map(|r| &r.name).collect();
        let kept: BTreeSet<&Part> = self
            .records
            .iter()
            .filter(|r| !free.contains(&r.name))
            .flat_map(|r| r.state.parts())
            .collect();
        self.parts().difference(&kept).copied().collect()
    }

    /// The parts that only joined results have: a flat folder that a result of today has holds the files of every part of
    /// theirs. No next build is colder without them.
    pub fn taken_over(&self) -> BTreeSet<&Part> {
        let mut out = self.parts();
        for r in &self.records {
            if r.state.parts().any(|p| !self.joined.contains_key(p)) {
                out.retain(|p| !r.state.parts().any(|x| x == *p));
            }
        }
        out
    }

    /// The results that are owed a flat folder, the newest first: all their parts are on the disk, and they have MOST parts.
    /// Of the deeper ones (made under a larger depth) only the newest of its place is owed one: the next builds start from it,
    /// and the older ones go with their parts by the disk plan.
    pub fn owed_flat(&self, most: usize) -> Vec<&Record> {
        let ready = || {
            let all = self.records.iter();
            all.filter(|r| matches!(r.state, State::Ready { .. }))
        };
        let newest = |r: &Record| !ready().any(|o| o.place == r.place && o.seq > r.seq);
        let mut owed: Vec<&Record> = ready()
            .filter(|r| {
                let deep = r.state.parts().count();
                (deep == most || deep > most && newest(r))
                    && r.state.parts().all(|p| self.durable.contains(p))
            })
            .collect();
        owed.sort_by_key(|r| std::cmp::Reverse(r.seq));
        owed
    }

    /// The results that a job may start from, the oldest first: what the runner tells the hub. One with no key (its job came
    /// from a hub that sent none) is left out: no job can name it.
    pub fn held(&self) -> Vec<HeldResult> {
        let ready =
            |r: &&Record| matches!(r.state, State::Ready { passed: true, .. }) && !r.key.is_empty();
        let mut held: Vec<&Record> = self.records.iter().filter(ready).collect();
        held.sort_by_key(|r| r.seq);
        held.into_iter()
            .map(|r| HeldResult {
                name: r.name.clone(),
                key: r.key.clone(),
            })
            .collect()
    }

    /// The parts to mount for READER, a job that names NAME: top first.
    pub fn mount(&self, name: &Name, reader: Reader<'_>) -> Result<&[Part], Refused> {
        let r = self.get(name).ok_or(Refused::Gone(Gone::NoRecord))?;
        if r.place.partition != reader.partition {
            return Err(Refused::OtherPartition);
        }
        if r.key != reader.key {
            return Err(Refused::WrongTree);
        }
        match &r.state {
            State::Making { .. } => Err(Refused::NotReady),
            State::Gone { why } => Err(Refused::Gone(*why)),
            State::Ready { passed: false, .. } => Err(Refused::Red),
            State::Ready { parts, .. } => Ok(parts),
        }
    }

    /// The result that the first stage of a check starts from: of PLACE, the closest by DISTANCE (of a source record; none:
    /// it cannot be read), then the one with fewer parts, then the newest. DEPTH says which of them leave room for the new
    /// build's own part.
    pub fn closest(
        &self,
        place: &Place,
        depth: Depth,
        distance: impl Fn(&str) -> Option<usize>,
    ) -> Option<&Record> {
        self.records
            .iter()
            .filter(|r| r.place == *place)
            .filter_map(|r| match &r.state {
                State::Ready { parts, source, .. } if depth.leaves_room(parts.len()) => {
                    Some((distance(source)?, parts.len(), std::cmp::Reverse(r.seq), r))
                }
                _ => None,
            })
            .min_by_key(|(far, parts, seq, _)| (*far, *parts, *seq))
            .map(|(.., r)| r)
    }
}

#[cfg(test)]
mod depth_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod stories_tests;
#[cfg(test)]
mod tests;
