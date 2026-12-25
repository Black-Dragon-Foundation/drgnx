//! The projects the hub has open (docs/develop/hub.md, "Open projects"): one list, one entry for each project id, and
//! who holds each.
//!
//! [`OpenProjects`] is the state and [`OpenProjects::transition`] its one writer; it does no work. The search opens and
//! closes a project and reports it as an [`Event`]; whoever follows a project (its refs, its files) reads the list when
//! an entry changed, so a project that closes and opens again is followed again.
//!
//! Each opening has an epoch, a number that no other opening has. A report names the epoch it is about, so a late one (of
//! an open that was given up) is refused and changes nothing.
//!
//! A holder says who needs which checkout of a project. It is one from its hold until it ends or releases, whatever state
//! the project is in: nobody holds a second time, so a project that closes and is opened later has the holders that live.
//! While the project is open, the hub follows its main checkout and each one that has a holder. The last release does not
//! close the project, and a hold does not open it.
//!
//! A start of the hub begins with an empty list: each client asks and holds again when it connects. When the index
//! process ends on its own, each project it had is opened again ([`Event::IndexEnded`]).
//!
//! A project can be what ends the index process. The list knows which openings were sent to it
//! ([`OpenProjects::to_send`], [`Event::Sent`]). One that was sent and not open yet when the process ended is a suspect:
//! it is sent again alone, when no other opening or close is in work. A second end is then its own, and it is closed
//! ([`FailKind::EndedIndex`]) until the user asks for its index again. The other projects go on.
//!
//! When the process ends again and again, whatever it opens, its supervisor does not start it any more
//! ([`Event::IndexDown`]). The fault is then the process's own, so the projects that its ends closed since the last one
//! that opened are no longer named as the ones that ended it. When the user starts it again ([`Event::IndexUp`]), each
//! project that this closed is opened again.
//!
//! A project whose opening failed for its index, as a settings file of it that cannot be read, is opened again at each
//! change of the settings ([`Event::SettingsMoved`]) while somebody holds a checkout of it: the file can be repaired, and
//! nobody asks for the project again. One that nobody holds stays closed, as one that may open again.
//!
//! A project is also opened with nobody who waits ([`Asker::Nobody`]): a question was answered with "not now", and the ones
//! after it are to find the project open. That happens at each question of an agent, so the list lets it begin one opening
//! only, and none for a project that is closed for a reason which is still there.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// Who needs a checkout of a project.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    /// An agent's session that works in CHECKOUT.
    Session { id: String, checkout: PathBuf },
    /// An editor that shows CHECKOUT, on the connection CONN: the end of the connection releases it.
    Editor { conn: u64, checkout: PathBuf },
}

impl Holder {
    fn checkout(&self) -> &Path {
        match self {
            Holder::Session { checkout, .. } | Holder::Editor { checkout, .. } => checkout,
        }
    }
}

/// Why an open project is closed and opened again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    /// The user's deny-list moved and touches the project.
    DenyListMoved,
    /// The search engine was installed or replaced.
    EngineInstalled,
    /// The branch the index takes as its base moved to another one.
    BaseMoved,
    /// The settings say other rules for the files of its index, or turn its search off or on.
    SettingsMoved,
    /// The index process ended.
    IndexEnded,
}

/// Who asks for a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker {
    /// A question, a session or a job that needs it.
    Need,
    /// The user, who asks for its index by name: this also opens one that ended the index process.
    User,
    /// Nobody waits for it: a question was answered with "not now", and the project is opened for the ones after it. This
    /// opens nothing that failed, until the cause of the failure can be gone.
    Nobody,
}

/// Why a project is being opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWhy {
    /// Somebody asked for it.
    Asked,
    /// It was open.
    Again(Again),
}

/// Why a project is being closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseWhy {
    /// The user deleted its index.
    Deleted,
    /// The hub stops.
    HubStop,
    /// It is opened again as soon as it is closed.
    Again(Again),
}

/// Why an open failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// Its folder is not there.
    Gone,
    /// The user's deny-list, or the rule for a root, refuses the folder.
    Denied,
    /// Its index cannot be opened.
    Index,
    /// The index process ended two times in a row while it opened this project.
    EndedIndex,
}

/// Why a project is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedWhy {
    Deleted,
    HubStop,
    OpenFailed(FailKind),
    /// Its index could not be opened, and what the settings say has changed since: the cause can be gone.
    MayOpen,
    /// The index process is not started any more, until its user or a start of the hub starts it.
    IndexDown,
}

impl fmt::Display for ClosedWhy {
    /// What the user reads.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ClosedWhy::Deleted => "you deleted the index of the project",
            ClosedWhy::HubStop => "the hub stops",
            ClosedWhy::MayOpen => {
                "the index of the project could not be opened; the settings have changed since, and the next question \
                 tries again"
            }
            ClosedWhy::IndexDown => {
                "the project is not open: the search ended too often and is down. `ratatoskr services restart index` starts \
                 it again"
            }
            ClosedWhy::OpenFailed(FailKind::Gone) => "the folder of the project is not there",
            ClosedWhy::OpenFailed(FailKind::Denied) => {
                "your list of blocked files, or the rule for a root, refuses the folder"
            }
            ClosedWhy::OpenFailed(FailKind::Index) => "the index of the project cannot be opened",
            ClosedWhy::OpenFailed(FailKind::EndedIndex) => {
                "the search process ended two times while it opened this project, so the project is closed for search. \
                 `ratatoskr search index ROOT` opens it again"
            }
        })
    }
}

/// The state of one project. One that is not in the list was never asked for since the hub started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// SENT: the index process was told to open it.
    Opening {
        why: OpenWhy,
        epoch: u64,
        sent: bool,
    },
    Open {
        epoch: u64,
    },
    /// EPOCH is the opening that ends.
    Closing {
        why: CloseWhy,
        epoch: u64,
    },
    Closed {
        why: ClosedWhy,
    },
}

/// One project of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The main checkout.
    pub root: PathBuf,
    pub state: State,
    /// The index process ended while it opened this project, which was not open since.
    pub suspect: bool,
    /// Who needs which of its checkouts, in every state.
    pub holders: BTreeSet<Holder>,
}

impl Project {
    /// The checkouts to follow: the main one and each one held, while the project is open; else none.
    pub fn followed(&self) -> BTreeSet<&Path> {
        match self.state {
            State::Open { .. } => self
                .holders
                .iter()
                .map(Holder::checkout)
                .chain([self.root.as_path()])
                .collect(),
            State::Opening { .. } | State::Closing { .. } | State::Closed { .. } => BTreeSet::new(),
        }
    }
}

/// What happened. ID is a project's id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// BY needs the project, whose main checkout is ROOT.
    Asked {
        id: String,
        root: PathBuf,
        by: Asker,
    },
    /// The index process was told to open it: one of [`OpenProjects::to_send`].
    Sent { id: String, epoch: u64 },
    /// The opening EPOCH ended well.
    Opened { id: String, epoch: u64 },
    /// The opening EPOCH failed.
    OpenFailed {
        id: String,
        epoch: u64,
        kind: FailKind,
    },
    /// Somebody asked for the project, whose main checkout is ROOT, and its opening did not begin. For a project that is in
    /// the list it changes nothing.
    Unopened {
        id: String,
        root: PathBuf,
        kind: FailKind,
    },
    /// The project must be closed and opened again.
    Reopen { id: String, why: Again },
    /// The user deletes the project's index.
    Delete { id: String },
    /// The close of the opening EPOCH ended.
    Closed { id: String, epoch: u64 },
    /// HOLDER needs the project.
    Hold { id: String, holder: Holder },
    /// HOLDER needs it no longer.
    Release { id: String, holder: Holder },
    /// The connection CONN ended: every hold it made ends.
    ConnGone { conn: u64 },
    /// The session SESSION ended: every hold it made ends.
    SessionGone { session: String },
    /// The index process ended: nothing is open in it, and no report of it comes any more.
    IndexEnded,
    /// The index process ended too often and is not started any more.
    IndexDown,
    /// The index process runs. After [`Event::IndexDown`] the user had it started again (`services/restart`).
    IndexUp,
    /// What the settings say has changed: a project that did not open for its index, and that is held, is tried again.
    SettingsMoved,
    /// The hub stops.
    Stop,
}

/// An event the list does not take. Nothing changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The hub stops: nothing opens.
    Stopping,
    /// The project closes for good; it can be asked for when it is closed.
    Closing,
    /// A hold of a project that is not in the list.
    NotAsked,
    /// A report about an opening that is over.
    Late,
    /// The opening cannot be sent now ([`OpenProjects::to_send`]).
    NotNow,
    /// The project ended the index process: only the user opens it again.
    EndedIndex,
    /// The index process is not started any more: nothing opens.
    IndexDown,
    /// It is open, or being opened or closed, so nobody has to open it for the questions that come.
    Works,
    /// It is closed, and nobody waits for it: only a question opens it.
    Closed(ClosedWhy),
}

impl fmt::Display for Refused {
    /// What the one whose event it is reads.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::Stopping => "the hub stops",
            Refused::Closing => "the project is being closed; ask again when it is closed",
            Refused::NotAsked => "nobody asked for the project since the hub started",
            Refused::Late => "the report is about an opening that is over",
            Refused::NotNow => "another project is opened first",
            Refused::EndedIndex => {
                return ClosedWhy::OpenFailed(FailKind::EndedIndex).fmt(f);
            }
            Refused::IndexDown => return ClosedWhy::IndexDown.fmt(f),
            Refused::Works => "the project is being opened, or another call on it runs",
            Refused::Closed(why) => return why.fmt(f),
        })
    }
}

/// The list. See the module.
#[derive(Debug, Default)]
pub struct OpenProjects {
    list: BTreeMap<String, Project>,
    /// The epoch of the newest opening.
    epoch: u64,
    stopping: bool,
    /// The index process is not started any more.
    down: bool,
    /// The projects closed with [`FailKind::EndedIndex`] since the last one that opened.
    series: BTreeSet<String>,
}

impl OpenProjects {
    /// The project ID, when it was asked for since the hub started.
    pub fn get(&self, id: &str) -> Option<&Project> {
        self.list.get(id)
    }

    /// The projects that ended the index process, and that only the user opens again.
    pub fn ended_index(&self) -> impl Iterator<Item = &str> {
        let closed = State::Closed {
            why: ClosedWhy::OpenFailed(FailKind::EndedIndex),
        };
        self.iter()
            .filter(move |(_, p)| p.state == closed)
            .map(|(id, _)| id)
    }

    /// Every project, by its id.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Project)> {
        self.list.iter().map(|(id, p)| (id.as_str(), p))
    }

    /// The openings that the index process can be told now, with their epochs. A suspect goes alone, after the others.
    pub fn to_send(&self) -> Vec<(String, u64)> {
        let (mut others, mut suspect, mut busy) = (Vec::new(), None, false);
        for (id, p) in &self.list {
            match p.state {
                State::Opening { sent: true, .. } if p.suspect => return Vec::new(),
                State::Opening { sent: true, .. } | State::Closing { .. } => busy = true,
                State::Opening { epoch, .. } if p.suspect => {
                    suspect = suspect.or(Some((id.clone(), epoch)));
                }
                State::Opening { epoch, .. } => others.push((id.clone(), epoch)),
                State::Open { .. } | State::Closed { .. } => {}
            }
        }
        if others.is_empty() && !busy {
            suspect.into_iter().collect()
        } else {
            others
        }
    }

    /// The one writer: takes EV and answers the ids of the projects whose entry changed, in their order.
    pub fn transition(&mut self, ev: Event) -> Result<Vec<String>, Refused> {
        match ev {
            Event::Asked { id, root, by } => self.asked(id, root, by),
            Event::Sent { id, epoch: of } => {
                let now = self.to_send().contains(&(id.clone(), of));
                self.one(&id, Refused::Late, |s, _| match s {
                    State::Opening {
                        why,
                        epoch,
                        sent: false,
                    } if epoch == of => {
                        if !now {
                            return Err(Refused::NotNow);
                        }
                        Ok(State::Opening {
                            why,
                            epoch,
                            sent: true,
                        })
                    }
                    _ => Err(Refused::Late),
                })
            }
            Event::Opened { id, epoch: of } => {
                let changed = self.one(&id, Refused::Late, |s, _| match s {
                    State::Opening {
                        epoch, sent: true, ..
                    } if epoch == of => Ok(State::Open { epoch }),
                    _ => Err(Refused::Late),
                })?;
                // the process can open a project: the ends before this one were not its own fault
                self.series.clear();
                Ok(changed)
            }
            Event::OpenFailed {
                id,
                epoch: of,
                kind,
            } => self.one(&id, Refused::Late, |s, _| match s {
                State::Opening { epoch, .. } if epoch == of => Ok(State::Closed {
                    why: ClosedWhy::OpenFailed(kind),
                }),
                _ => Err(Refused::Late),
            }),
            Event::Unopened { id, root, kind } => {
                if self.list.contains_key(&id) {
                    return Ok(Vec::new());
                }
                let closed = Project {
                    root,
                    state: State::Closed {
                        why: ClosedWhy::OpenFailed(kind),
                    },
                    suspect: false,
                    holders: BTreeSet::new(),
                };
                self.list.insert(id.clone(), closed);
                Ok(vec![id])
            }
            // an opening that was not sent opens with what is true when it is sent
            Event::Reopen { id, why } => self.known(&id, |s| match s {
                State::Opening {
                    epoch, sent: true, ..
                }
                | State::Open { epoch } => State::Closing {
                    why: CloseWhy::Again(why),
                    epoch,
                },
                same => same,
            }),
            Event::Delete { id } => self.known(&id, |s| match s {
                State::Closed { .. } => State::Closed {
                    why: ClosedWhy::Deleted,
                },
                s => close(s, CloseWhy::Deleted),
            }),
            Event::Closed { id, epoch: of } => self.one(&id, Refused::Late, |s, newest| match s {
                State::Closing { epoch, .. } if epoch == of => Ok(closed(s, newest)),
                _ => Err(Refused::Late),
            }),
            Event::Hold { id, holder } => {
                if !self.list.contains_key(&id) {
                    return Err(Refused::NotAsked);
                }
                Ok(self.each_named(|at, p, _| {
                    if at == id {
                        p.holders.insert(holder.clone());
                    }
                }))
            }
            Event::Release { id, holder } => Ok(self.each_named(|at, p, _| {
                if at == id {
                    p.holders.remove(&holder);
                }
            })),
            Event::ConnGone { conn } => {
                Ok(self.gone(|h| matches!(h, Holder::Editor { conn: c, .. } if *c == conn)))
            }
            Event::SessionGone { session } => {
                Ok(self.gone(|h| matches!(h, Holder::Session { id, .. } if *id == session)))
            }
            Event::IndexEnded => {
                let mut ended = Vec::new();
                let changed = self.each_named(|id, p, newest| {
                    p.state = match p.state {
                        State::Opening { sent: true, .. } if p.suspect => {
                            ended.push(id.to_owned());
                            State::Closed {
                                why: ClosedWhy::OpenFailed(FailKind::EndedIndex),
                            }
                        }
                        State::Opening { sent: true, .. } => {
                            p.suspect = true;
                            opening(newest, OpenWhy::Again(Again::IndexEnded))
                        }
                        State::Open { .. } => opening(newest, OpenWhy::Again(Again::IndexEnded)),
                        s @ State::Closing { .. } => closed(s, newest),
                        same @ (State::Opening { sent: false, .. } | State::Closed { .. }) => same,
                    };
                });
                self.series.extend(ended);
                Ok(changed)
            }
            Event::IndexDown => {
                self.down = true;
                let series = std::mem::take(&mut self.series);
                Ok(self.each_named(|id, p, newest| {
                    let why = ClosedWhy::OpenFailed(FailKind::EndedIndex);
                    p.state = match p.state {
                        s @ State::Closing {
                            why: CloseWhy::Deleted | CloseWhy::HubStop,
                            ..
                        } => closed(s, newest),
                        State::Closed { why: w } if w != why || !series.contains(id) => return,
                        _ => State::Closed {
                            why: ClosedWhy::IndexDown,
                        },
                    };
                }))
            }
            Event::IndexUp => {
                if self.stopping {
                    return Ok(Vec::new());
                }
                self.down = false;
                Ok(self.each(|p, newest| {
                    if let State::Closed {
                        why: ClosedWhy::IndexDown,
                    } = p.state
                    {
                        p.state = opening(newest, OpenWhy::Again(Again::IndexEnded));
                    }
                }))
            }
            Event::SettingsMoved => {
                if self.stopping || self.down {
                    return Ok(Vec::new());
                }
                Ok(self.each(|p, newest| {
                    let State::Closed {
                        why: ClosedWhy::OpenFailed(FailKind::Index) | ClosedWhy::MayOpen,
                    } = p.state
                    else {
                        return;
                    };
                    p.state = if p.holders.is_empty() {
                        State::Closed {
                            why: ClosedWhy::MayOpen,
                        }
                    } else {
                        opening(newest, OpenWhy::Again(Again::SettingsMoved))
                    };
                }))
            }
            Event::Stop => {
                self.stopping = true;
                Ok(self.each(|p, _| p.state = close(p.state, CloseWhy::HubStop)))
            }
        }
    }

    fn asked(&mut self, id: String, root: PathBuf, by: Asker) -> Result<Vec<String>, Refused> {
        if self.stopping {
            return Err(Refused::Stopping);
        }
        if self.down {
            return Err(Refused::IndexDown);
        }
        match self.list.get(&id).map(|p| &p.state) {
            // who asks has looked at the folder and at the list of blocked files: these two causes are gone
            Some(State::Closed {
                why: ClosedWhy::MayOpen | ClosedWhy::OpenFailed(FailKind::Gone | FailKind::Denied),
            }) if by == Asker::Nobody => {}
            Some(State::Closed { why }) if by == Asker::Nobody => {
                return Err(Refused::Closed(*why));
            }
            Some(_) if by == Asker::Nobody => return Err(Refused::Works),
            Some(State::Closed {
                why: ClosedWhy::OpenFailed(FailKind::EndedIndex),
            }) if by == Asker::Need => return Err(Refused::EndedIndex),
            None | Some(State::Closed { .. }) => {}
            Some(State::Closing {
                why: CloseWhy::Deleted | CloseWhy::HubStop,
                ..
            }) => return Err(Refused::Closing),
            Some(State::Opening { .. } | State::Open { .. } | State::Closing { .. }) => {
                return Ok(Vec::new());
            }
        }
        // who held a checkout before the project closed holds it still
        let holders = self.list.remove(&id).map(|p| p.holders);
        let project = Project {
            root,
            state: opening(&mut self.epoch, OpenWhy::Asked),
            suspect: false,
            holders: holders.unwrap_or_default(),
        };
        self.list.insert(id.clone(), project);
        Ok(vec![id])
    }

    /// The state of ID as F says, from the one it has; ABSENT when it is not in the list. F gets the newest epoch too.
    fn one(
        &mut self,
        id: &str,
        absent: Refused,
        f: impl FnOnce(State, &mut u64) -> Result<State, Refused>,
    ) -> Result<Vec<String>, Refused> {
        let p = self.list.get(id).ok_or(absent)?;
        let state = f(p.state, &mut self.epoch)?;
        Ok(self.each_named(|at, p, _| {
            if at == id {
                p.state = state;
            }
        }))
    }

    /// [`one`](Self::one) for an event that every state takes, and that is nothing for a project not in the list.
    fn known(&mut self, id: &str, f: impl FnOnce(State) -> State) -> Result<Vec<String>, Refused> {
        if !self.list.contains_key(id) {
            return Ok(Vec::new());
        }
        self.one(id, Refused::NotAsked, |s, _| Ok(f(s)))
    }

    /// The holders that ENDED says it of hold nothing any more.
    fn gone(&mut self, ended: impl Fn(&Holder) -> bool) -> Vec<String> {
        self.each(|p, _| p.holders.retain(|h| !ended(h)))
    }

    fn each(&mut self, mut f: impl FnMut(&mut Project, &mut u64)) -> Vec<String> {
        self.each_named(|_, p, newest| f(p, newest))
    }

    /// F on every project, with its id and the newest epoch: the ids of those that changed. One that opened or closed is
    /// no suspect any more.
    fn each_named(&mut self, mut f: impl FnMut(&str, &mut Project, &mut u64)) -> Vec<String> {
        let mut changed = Vec::new();
        for (id, p) in &mut self.list {
            let was = p.clone();
            f(id, p, &mut self.epoch);
            if matches!(p.state, State::Open { .. } | State::Closed { .. }) {
                p.suspect = false;
            }
            if *p != was {
                changed.push(id.clone());
            }
        }
        changed
    }
}

/// A new opening: NEWEST is the newest epoch, and one more after it.
fn opening(newest: &mut u64, why: OpenWhy) -> State {
    *newest += 1;
    State::Opening {
        why,
        epoch: *newest,
        sent: false,
    }
}

/// S closes for good, for WHY; one that does already, or is closed, stays as it is.
fn close(s: State, why: CloseWhy) -> State {
    match s {
        State::Opening { epoch, .. }
        | State::Open { epoch }
        | State::Closing {
            why: CloseWhy::Again(_),
            epoch,
        } => State::Closing { why, epoch },
        same @ (State::Closing { .. } | State::Closed { .. }) => same,
    }
}

/// What follows the end of the close S: a new opening, or closed with its reason. Another state stays.
fn closed(s: State, newest: &mut u64) -> State {
    match s {
        State::Closing { why, .. } => match why {
            CloseWhy::Again(again) => opening(newest, OpenWhy::Again(again)),
            CloseWhy::Deleted => State::Closed {
                why: ClosedWhy::Deleted,
            },
            CloseWhy::HubStop => State::Closed {
                why: ClosedWhy::HubStop,
            },
        },
        same => same,
    }
}

#[cfg(test)]
mod tests;
