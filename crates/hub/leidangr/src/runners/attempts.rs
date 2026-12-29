//! The attempt state machine (docs/develop/hub.md, "Runners: attempts"; design §6.9): pure, so a test runs it in every
//! order of its inputs (`tests/runners_orders.rs`).
//!
//! Every placement on a runner is an attempt with a nonce the hub made. A frame about an attempt counts only from the
//! runner it was placed on and with its nonce; anything else is ignored with a notice. An attempt with no verdict
//! whose runner's link is down, or whose runner hasn't listed it at its `hello` since the hub restarted, is
//! `detached`: a state, never a verdict. It ends in exactly one way:
//!
//! | event | becomes |
//! |---|---|
//! | the runner's `hello` lists it running or finished | `running`; its log resumes from the hub's offset (a finished one then sends its result) |
//! | the runner's `hello` doesn't list it, or lists it lost | requeued now, if restartable |
//! | the grace ends | requeued, if restartable |
//! | the cloud API says the machine is gone | requeued now |
//! | not restartable, and any of the last three | `lost` |
//!
//! The grace is the runner's ([`super::RunnerCfg::grace`]: 600 s with linger, 0 without); with none, the attempt ends
//! at once. Preemption requeues at once and is never a verdict. Only a `finished` frame gives a verdict (a cancel
//! that can't reach the runner stays owed: the runner's next hello gets it, and a grace that ends first ends the attempt
//! `cancelled`). An attempt that finishes after its job was requeued is
//! late: its result is kept as that attempt's ([`Effect::KeepLate`]), never applied. While that job has not ended, a runner
//! that lists its late attempt is told to stop it, and does not get the job again before the attempt's end or the limit of
//! that wait ([`StopSent`]); so before that limit one machine never has two live attempts of a job.

use hofr::{AttemptInfo, JobRef, Nonce};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Where an attempt is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "state")]
pub enum AttemptState {
    /// Offered to its runner; not started yet.
    Offered,
    Running,
    /// No verdict, and its runner can't be heard (`since`, `grace_until`: seconds since the epoch).
    Detached {
        since: u64,
        grace_until: u64,
    },
    /// Its verdict (or its late result) is in.
    Finished,
    /// Ended without a verdict; its job went back to the queue.
    Requeued,
    /// Ended without a verdict, and its job isn't restartable.
    Lost,
}

impl AttemptState {
    /// No verdict yet, and nothing has ended it.
    pub fn open(self) -> bool {
        matches!(
            self,
            AttemptState::Offered | AttemptState::Running | AttemptState::Detached { .. }
        )
    }

    /// The state's word (`attempt.body`'s `state.state`).
    pub fn word(self) -> &'static str {
        match self {
            AttemptState::Offered => "offered",
            AttemptState::Running => "running",
            AttemptState::Detached { .. } => "detached",
            AttemptState::Finished => "finished",
            AttemptState::Requeued => "requeued",
            AttemptState::Lost => "lost",
        }
    }
}

/// Why the hub ended an attempt that no verdict came for: a typed reason, kept with the attempt (never free text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndWhy {
    /// The runner's `hello-ok` does not name an attempt the hub holds open: "the runner does not know it".
    RunnerDoesNotKnowIt,
    /// No frame came past the attempt's wall maximum, and the runner did not answer the hub's one ask: "no word past its
    /// wall maximum".
    NoWordPastWallMax,
}

/// How long the runner has to answer the hub's one ask after an attempt's wall maximum, in seconds.
pub const ASK_WAIT_S: u64 = 60;

/// How long a job waits for the end of an attempt that the hub told its runner to stop, before that runner may get the
/// job again, in seconds. A one-shot deadline: a runner that dropped the attempt has nothing to say about it.
pub const LAST_ATTEMPT_WAIT_S: u64 = 120;

/// The stop that the hub sent for an attempt whose job went back to the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopSent {
    /// Its runner has not said that it ended: that runner does not get the job again before UNTIL (seconds since the
    /// epoch). Any other machine may take it at once.
    Waits { until: u64 },
    /// No word came in that time: the runner may get the job again. A `hello` that lists the attempt stops it again, and the
    /// runner waits again.
    Over,
}

impl StopSent {
    /// A stop sent at NOW.
    fn at(now: u64) -> StopSent {
        StopSent::Waits {
            until: now.saturating_add(LAST_ATTEMPT_WAIT_S),
        }
    }
}

/// An attempt as a runner's `hello-ok` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub r: JobRef,
    pub state: ListedState,
    pub log_offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListedState {
    Running,
    Finished,
    Lost,
}

impl From<&AttemptInfo> for Listed {
    fn from(a: &AttemptInfo) -> Listed {
        use hofr::AttemptState as S;
        Listed {
            r: a.r.clone(),
            state: match a.state {
                S::Running => ListedState::Running,
                S::Finished => ListedState::Finished,
                S::Lost | S::Unknown => ListedState::Lost,
            },
            log_offset: a.log_offset,
        }
    }
}

/// What the core hears.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The hub placed attempt ATTEMPT of JOB on RUNNER with NONCE; GRACE_S is the runner's grace.
    Placed {
        job: String,
        attempt: u32,
        nonce: Nonce,
        runner: String,
        grace_s: u64,
        restartable: bool,
    },
    /// RUNNER's `started` frame.
    Started { runner: String, r: JobRef },
    /// RUNNER's `finished` frame: the only source of a verdict.
    Finished {
        runner: String,
        r: JobRef,
        result: Value,
    },
    /// Any other job frame from RUNNER (`log`, `row`, `key-use`, `admit`).
    FrameFrom { runner: String, r: JobRef },
    /// RUNNER's `refuse` of an offer: the attempt ends before it started, and its job goes back to the queue. WAITED:
    /// the refusal names a wait (no room, a disk pass), so it came before any admission: the offer was
    /// no start and the job keeps its attempt number ([`WAITED`]).
    Refused {
        runner: String,
        r: JobRef,
        /// The runner's reason by name when the refusal names a wait.
        waited: Option<String>,
    },
    /// RUNNER's control link is down: no frame for 45 s, its master failed its check, or an EOF without `bye`.
    LinkLost { runner: String },
    /// RUNNER's `hello-ok` with the attempts it holds.
    Hello { runner: String, listed: Vec<Listed> },
    /// The grace of a detached attempt ended.
    GraceEnded { job: String, attempt: u32 },
    /// The cloud API says RUNNER's machine is gone.
    CloudGone { runner: String },
    /// RUNNER's machine is being preempted.
    Preempting { runner: String },
    /// The hub started again with these attempts from its database: every open one is detached, for its whole grace from
    /// now on (no runner could be heard while the hub was down, so that time counts against none).
    HubRestarted,
    /// The clock reached NOW: an open attempt with no frame past its wall maximum ([`Attempt::box_s`]) is asked once (an
    /// `attach`, which its runner answers with its state), and ended with [`EndWhy::NoWordPastWallMax`] when
    /// [`ASK_WAIT_S`] more pass with no frame.
    Tick,
    /// The user stopped JOB.
    Cancel { job: String },
    /// JOB leaves its runner for REASON (the user restarted it on another machine, [`MOVED`]; or a whole-machine
    /// run's drain evicted it, [`EVICTED`]): its open attempt is cancelled there and the job goes back to the queue.
    Move { job: String, reason: &'static str },
}

/// What the shell does.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// The attempt's verdict: record it, wake the starter.
    Verdict {
        job: String,
        attempt: u32,
        result: Value,
    },
    /// The job goes back to the queue (a new attempt), for REASON (`infra: runner lost`, `infra: preempted`).
    Requeue { job: String, reason: String },
    /// The job is lost (not restartable); the starter is woken with that.
    Lost { job: String },
    /// A frame that doesn't count: log NOTICE, change nothing.
    Ignore { notice: String },
    /// Send `attach` for the attempt: its log resumes from OFFSET (where the hub's copy ends).
    ResumeLog {
        job: String,
        attempt: u32,
        offset: u64,
    },
    /// A late attempt's result: keep it as that attempt's (log, patch, outputs, rows), never applied.
    KeepLate { job: String, attempt: u32 },
    /// Send `cancel` for R to RUNNER.
    SendCancel { runner: String, r: JobRef },
    /// Send `done` for R to RUNNER: an attempt it holds that the hub never gave it, ended there, so its folder may go.
    SendDone { runner: String, r: JobRef },
}

/// One attempt (as the job store's `attempt` table keeps it, written through at every step).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub runner: String,
    pub nonce: Nonce,
    pub state: AttemptState,
    pub grace_s: u64,
    /// How many bytes of its log the hub holds.
    pub log_offset: u64,
    /// The time box the runner was offered it with, in seconds: the job's own, at most three times its p95 there. A
    /// time out ends the job naming this one, not the job's own box. 0: none was kept (an older row, a canary).
    #[serde(default)]
    pub box_s: u64,
    /// Its runner said, on this link, that it holds the attempt started: a `started` frame, or a `hello-ok` that lists it
    /// running. Never kept: a new link or a restarted hub learns it again from the runner's `hello-ok`. An attempt ends
    /// only by an event of its own (`finished`, `refuse`, the link's end, a `hello-ok` that does not name it), never by
    /// what a `ready` frame lacks.
    #[serde(skip)]
    pub held: bool,
    /// Why the hub ended it without a verdict (none: it did not, or its runner said so).
    #[serde(default)]
    pub why: Option<EndWhy>,
    /// When a frame about it last came, or the hub started again (seconds). Never kept.
    #[serde(skip)]
    pub heard: u64,
    /// When the hub asked its runner past its wall maximum (once). Never kept.
    #[serde(skip)]
    pub asked: Option<u64>,
    /// The stop that the hub sent its runner when the job went back to the queue (none: it sent none). Kept, so a hub
    /// that starts again waits only for what is left.
    #[serde(default)]
    pub stop: Option<StopSent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct JobRow {
    current: u32,
    restartable: bool,
    /// The attempt a cancel was owed to (audit D4: a cancel is the attempt's, never the job's next attempt's); none: no
    /// cancel.
    cancelled: Option<u32>,
}

impl JobRow {
    /// Whether a cancel is owed to ATTEMPT.
    fn cancels(&self, attempt: u32) -> bool {
        self.cancelled == Some(attempt)
    }
}

/// The attempts of every job placed on a runner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Core {
    attempts: BTreeMap<(String, u32), Attempt>,
    jobs: BTreeMap<String, JobRow>,
}

/// What an attempt waits for in time ([`Core::deadlines`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// A detached attempt's grace ends.
    Grace,
    /// A running attempt's silence passes its wall maximum.
    WallMax,
    /// An attempt that was asked for its log gets no word.
    Ask,
    /// An offer gets no answer ([`OFFER_WAIT_S`]).
    Offer,
    /// A stopped attempt's runner does not say that it ended ([`LAST_ATTEMPT_WAIT_S`]).
    LastAttempt,
}

/// How long an offer waits for its runner's word (a `refuse`, a `started`, any frame of it: a sync's ask is one) before
/// the hub takes it back. A one-shot deadline per offer, from its last word: a runner that drops an offer sends no event.
/// Long enough for the slowest admission and sync step between two frames.
pub const OFFER_WAIT_S: u64 = 600;

/// The reason a requeue for a lost runner carries.
pub const RUNNER_LOST: &str = "infra: runner lost";
/// The reason a requeue for a preemption carries.
pub const PREEMPTED: &str = "infra: preempted";
/// The reason a requeue for a refused offer carries.
pub const REFUSED: &str = "refused";
/// The reason a requeue for an offer refused with a wait (before any admission: no start, no attempt number) carries.
pub const WAITED: &str = "refused: waits";
/// The reason a requeue for the user's move carries.
pub const MOVED: &str = "moved by you";
/// The reason a requeue for a job frozen for other programs' load, which another runner has room for, carries.
pub const MOVED_FROZEN: &str = "moved: frozen on its runner for another program's load";
/// Why a job a whole-machine run's drain evicted goes back to the queue (design §5.6).
pub const EVICTED: &str = "evicted for a whole-machine run";

/// The result an attempt ends with when it is cancelled and its runner can't say so itself.
fn cancelled() -> Value {
    json!({"verdict": "Cancelled"})
}

impl Core {
    /// Steps the core at NOW (seconds since the epoch).
    pub fn step(&mut self, now: u64, ev: Event) -> Vec<Effect> {
        let mut out = Vec::new();
        match ev {
            Event::Placed {
                job,
                attempt,
                nonce,
                runner,
                grace_s,
                restartable,
            } => {
                self.attempts.insert(
                    (job.clone(), attempt),
                    Attempt {
                        runner,
                        nonce,
                        state: AttemptState::Offered,
                        grace_s,
                        log_offset: 0,
                        box_s: 0,
                        held: false,
                        why: None,
                        heard: now,
                        asked: None,
                        stop: None,
                    },
                );
                // a cancel owed to an earlier attempt stays that attempt's: the new one starts with none
                let cancelled = self.jobs.get(&job).and_then(|j| j.cancelled);
                self.jobs.insert(
                    job,
                    JobRow {
                        current: attempt,
                        restartable,
                        cancelled,
                    },
                );
            }
            Event::Started { runner, r } => match self.frame_ok(&runner, &r) {
                None => out.push(ignore(&runner, &r, "started")),
                Some(_) => {
                    if let Some(a) = self.get_mut(&r) {
                        a.held = true;
                        a.heard = now;
                        a.asked = None;
                        if matches!(a.state, AttemptState::Offered) {
                            a.state = AttemptState::Running;
                        }
                    }
                }
            },
            Event::FrameFrom { runner, r } => {
                if self.frame_ok(&runner, &r).is_none() {
                    out.push(ignore(&runner, &r, "a frame"));
                } else if let Some(a) = self.get_mut(&r) {
                    // any frame of it is word from its runner: the ask past its wall maximum is answered
                    a.heard = now;
                    a.asked = None;
                }
            }
            Event::Refused { runner, r, waited } => match self.frame_ok(&runner, &r) {
                None => out.push(ignore(&runner, &r, "refuse")),
                // never ran, so never lost: back to the queue whatever the job is, unless it was stopped (then the
                // refusal is its end)
                Some(late) => {
                    let stopped = self.jobs.get(&r.job).is_some_and(|j| j.cancels(r.attempt));
                    if let Some(a) = self.get_mut(&r)
                        && a.state == AttemptState::Offered
                    {
                        if stopped && !late {
                            a.state = AttemptState::Finished;
                            out.push(Effect::Verdict {
                                job: r.job,
                                attempt: r.attempt,
                                result: cancelled(),
                            });
                            return out;
                        }
                        a.state = AttemptState::Requeued;
                        if !late {
                            out.push(Effect::Requeue {
                                job: r.job,
                                reason: match waited {
                                    Some(name) => format!("{WAITED}: {name}"),
                                    None => REFUSED.into(),
                                },
                            });
                        }
                    } else if let Some(a) = self.get_mut(&r)
                        && a.state == AttemptState::Requeued
                        && a.stop.is_some()
                    {
                        // the hub took the offer back before: its runner says now that it does not have it
                        a.state = AttemptState::Lost;
                    }
                }
            },
            Event::Finished { runner, r, result } => {
                let Some(late) = self.frame_ok(&runner, &r) else {
                    out.push(ignore(&runner, &r, "finished"));
                    return out;
                };
                let a = self.get_mut(&r).expect("frame_ok found it");
                let was = a.state;
                if was == AttemptState::Finished {
                    out.push(ignore(&runner, &r, "a second finished"));
                    return out;
                }
                a.state = AttemptState::Finished;
                if late || !was.open() {
                    out.push(Effect::KeepLate {
                        job: r.job,
                        attempt: r.attempt,
                    });
                } else {
                    out.push(Effect::Verdict {
                        job: r.job,
                        attempt: r.attempt,
                        result,
                    });
                }
            }
            Event::LinkLost { runner } => {
                for key in self.on(&runner, |s| {
                    matches!(s, AttemptState::Offered | AttemptState::Running)
                }) {
                    self.detach(now, &key, &mut out);
                }
            }
            Event::HubRestarted => {
                let keys: Vec<_> = self
                    .attempts
                    .iter()
                    .filter(|(_, a)| a.state.open())
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in keys {
                    self.detach(now, &key, &mut out);
                }
            }
            Event::Hello { runner, listed } => self.hello(now, &runner, &listed, &mut out),
            Event::GraceEnded { job, attempt } => {
                let key = (job, attempt);
                if self
                    .attempts
                    .get(&key)
                    .is_some_and(|a| matches!(a.state, AttemptState::Detached { .. }))
                {
                    self.end(&key, RUNNER_LOST, &mut out);
                }
            }
            Event::CloudGone { runner } => {
                for key in self.on(&runner, AttemptState::open) {
                    self.end(&key, RUNNER_LOST, &mut out);
                }
            }
            Event::Preempting { runner } => {
                for key in self.on(&runner, AttemptState::open) {
                    self.end(&key, PREEMPTED, &mut out);
                }
            }
            Event::Tick => {
                // a running attempt with no frame past its wall maximum is asked once; with no word ASK_WAIT_S later it
                // ends. The hub does not wait for its runner's retry: the attempt reaches an end on the hub's own clock.
                let keys: Vec<_> = self
                    .attempts
                    .iter()
                    .filter(|(_, a)| a.state == AttemptState::Running && a.box_s > 0)
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in keys {
                    let a = self.attempts.get_mut(&key).expect("an attempt");
                    match a.asked {
                        None if now > a.heard.saturating_add(a.box_s) => {
                            a.asked = Some(now);
                            out.push(Effect::ResumeLog {
                                job: key.0.clone(),
                                attempt: key.1,
                                offset: a.log_offset,
                            });
                        }
                        Some(t) if now >= t.saturating_add(ASK_WAIT_S) => {
                            self.end_why(
                                &key,
                                RUNNER_LOST,
                                Some(EndWhy::NoWordPastWallMax),
                                &mut out,
                            );
                            // the link may live and the attempt too: its runner is told to stop it, and does not get the
                            // job again beside it
                            let a = self.attempts.get_mut(&key).expect("an attempt");
                            if a.state == AttemptState::Requeued {
                                a.stop = Some(StopSent::at(now));
                                out.push(Effect::SendCancel {
                                    runner: a.runner.clone(),
                                    r: JobRef {
                                        job: key.0.clone(),
                                        attempt: key.1,
                                        nonce: a.nonce,
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
                // an offer with no word from its runner (no `started`, no `refuse`, no frame of it) for OFFER_WAIT_S: the
                // runner dropped it, and the hub takes it back as a refusal (review L2). Its runner is told, so a late
                // start there ends; a stopped job ends cancelled, as at a refusal
                // timer: peer-may-vanish (a runner that drops an offer sends nothing)
                let offers: Vec<_> = self
                    .attempts
                    .iter()
                    .filter(|(_, a)| {
                        a.state == AttemptState::Offered
                            && now >= a.heard.saturating_add(OFFER_WAIT_S)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in offers {
                    let stopped = self.jobs.get(&key.0).is_some_and(|j| j.cancels(key.1));
                    let a = self.attempts.get_mut(&key).expect("an attempt");
                    out.push(Effect::SendCancel {
                        runner: a.runner.clone(),
                        r: JobRef {
                            job: key.0.clone(),
                            attempt: key.1,
                            nonce: a.nonce,
                        },
                    });
                    if stopped {
                        a.state = AttemptState::Finished;
                        out.push(Effect::Verdict {
                            job: key.0,
                            attempt: key.1,
                            result: cancelled(),
                        });
                    } else {
                        a.state = AttemptState::Requeued;
                        a.stop = Some(StopSent::at(now));
                        out.push(Effect::Requeue {
                            job: key.0,
                            reason: REFUSED.into(),
                        });
                    }
                }
            }
            Event::Cancel { job } => {
                let Some(row) = self.jobs.get_mut(&job) else {
                    return out;
                };
                row.cancelled = Some(row.current);
                let key = (job, row.current);
                let Some(a) = self.attempts.get(&key) else {
                    return out;
                };
                let r = JobRef {
                    job: key.0.clone(),
                    attempt: key.1,
                    nonce: a.nonce,
                };
                match a.state {
                    // its runner holds it: told now, and its end (a `finished`, or the `refuse` of an offer not yet
                    // admitted) is the verdict
                    AttemptState::Running | AttemptState::Offered => out.push(Effect::SendCancel {
                        runner: a.runner.clone(),
                        r,
                    }),
                    // detached, its runner can't be heard: the cancel stays owed (the job's row says `cancelled`, kept with the
                    // attempts), and the runner's next hello that lists it sends it; a grace that ends first ends it
                    // cancelled ([`Core::end_why`]). The attempt stays here until then: a verdict now would end the job and
                    // forget the attempt, and the runner, never told, would run it on (fault of 2026-12-19, a stop while
                    // `runner bench` held the link down). The other states have nothing to tell.
                    _ => {}
                }
            }
            Event::Move { job, reason } => {
                let Some(row) = self.jobs.get(&job) else {
                    return out;
                };
                let key = (job, row.current);
                let Some(a) = self.attempts.get_mut(&key).filter(|a| a.state.open()) else {
                    return out;
                };
                // a runner that may hold it is told; its late result is kept as this attempt's, never applied
                if matches!(a.state, AttemptState::Running | AttemptState::Offered) {
                    out.push(Effect::SendCancel {
                        runner: a.runner.clone(),
                        r: JobRef {
                            job: key.0.clone(),
                            attempt: key.1,
                            nonce: a.nonce,
                        },
                    });
                }
                a.state = AttemptState::Requeued;
                a.stop = Some(StopSent::at(now));
                out.push(Effect::Requeue {
                    job: key.0,
                    reason: reason.into(),
                });
            }
        }
        out
    }

    /// RUNNER's open attempts take GRACE_S from now on: its `hello` said whether its jobs outlive the link. A detached
    /// one keeps the deadline it has.
    pub fn set_grace(&mut self, runner: &str, grace_s: u64) {
        for a in self.attempts.values_mut() {
            if a.runner == runner && a.state.open() {
                a.grace_s = grace_s;
            }
        }
    }

    fn get_mut(&mut self, r: &JobRef) -> Option<&mut Attempt> {
        self.attempts.get_mut(&(r.job.clone(), r.attempt))
    }

    /// The attempts on RUNNER whose state passes WHICH.
    fn on(&self, runner: &str, which: impl Fn(AttemptState) -> bool) -> Vec<(String, u32)> {
        self.attempts
            .iter()
            .filter(|(_, a)| a.runner == runner && which(a.state))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// KEY's runner can't be heard: detached for its grace from NOW on, or ended now when it has none. One that is detached
    /// already (a hub restart) keeps the time since when.
    fn detach(&mut self, now: u64, key: &(String, u32), out: &mut Vec<Effect>) {
        let a = self.attempts.get_mut(key).expect("an attempt");
        a.held = false;
        if a.grace_s == 0 {
            self.end(key, RUNNER_LOST, out);
            return;
        }
        let since = match a.state {
            AttemptState::Detached { since, .. } => since,
            _ => now,
        };
        a.state = AttemptState::Detached {
            since,
            grace_until: now + a.grace_s,
        };
    }

    /// KEY ends without a verdict from its runner: cancelled if its job is, else requeued if restartable, else lost.
    /// A late attempt (not its job's current one) ends lost, saying nothing: its job has moved on.
    fn end(&mut self, key: &(String, u32), reason: &str, out: &mut Vec<Effect>) {
        self.end_why(key, reason, None, out);
    }

    /// [`Self::end`], keeping WHY, the typed reason the hub ended it on its own account (none: its runner's loss).
    fn end_why(
        &mut self,
        key: &(String, u32),
        reason: &str,
        why: Option<EndWhy>,
        out: &mut Vec<Effect>,
    ) {
        let row = self.jobs.get(&key.0).cloned();
        let a = self.attempts.get_mut(key).expect("an attempt");
        a.why = why;
        let current = row.as_ref().is_some_and(|j| j.current == key.1);
        match row {
            Some(j) if current && j.cancels(key.1) => {
                a.state = AttemptState::Finished;
                out.push(Effect::Verdict {
                    job: key.0.clone(),
                    attempt: key.1,
                    result: cancelled(),
                });
            }
            Some(j) if current && j.restartable => {
                a.state = AttemptState::Requeued;
                out.push(Effect::Requeue {
                    job: key.0.clone(),
                    reason: reason.into(),
                });
            }
            Some(_) if current => {
                a.state = AttemptState::Lost;
                out.push(Effect::Lost { job: key.0.clone() });
            }
            _ => a.state = AttemptState::Lost,
        }
    }

    /// RUNNER's `hello-ok`: each attempt it lists running or finished reattaches (its log resumes); each open one it
    /// doesn't list, or lists lost, ends. A listed attempt the hub never gave it is ignored, and nothing is sent for it:
    /// the hub's `named` frame ([`Core::named`]) does not list it, so its runner holds one that runs for its grace and
    /// then ends it, and closes one that ended (the hub never floods a runner with `done` and `cancel` for what an old
    /// hub left in its folders).
    fn hello(&mut self, now: u64, runner: &str, listed: &[Listed], out: &mut Vec<Effect>) {
        let mut alive = Vec::new();
        let mut running = Vec::new();
        for l in listed {
            if self.frame_ok(runner, &l.r).is_none() {
                out.push(ignore(runner, &l.r, "a listed attempt"));
                continue;
            }
            if l.state != ListedState::Lost {
                alive.push((l.r.job.clone(), l.r.attempt));
            }
            // a finished one is not held: its `finished` frame follows its attach, and its runner lists no such attempt
            // in `ready` before
            if l.state == ListedState::Running {
                running.push((l.r.job.clone(), l.r.attempt));
            }
        }
        let mine = self.on(runner, |s| {
            s.open() || matches!(s, AttemptState::Requeued | AttemptState::Finished)
        });
        for key in mine {
            let cancelled = self.jobs.get(&key.0).is_some_and(|j| j.cancels(key.1));
            let a = self.attempts.get_mut(&key).expect("an attempt");
            let listed_alive = alive.contains(&key);
            match a.state {
                s if s.open() && listed_alive => {
                    a.state = AttemptState::Running;
                    a.held = running.contains(&key);
                    // the runner names it: word from its runner
                    a.heard = now;
                    a.asked = None;
                    out.push(Effect::ResumeLog {
                        job: key.0.clone(),
                        attempt: key.1,
                        offset: a.log_offset,
                    });
                    if cancelled {
                        out.push(Effect::SendCancel {
                            runner: runner.into(),
                            r: JobRef {
                                job: key.0.clone(),
                                attempt: key.1,
                                nonce: a.nonce,
                            },
                        });
                    }
                }
                // the hub holds it open and its runner does not know it: the typed reason says so
                s if s.open() => {
                    self.end_why(&key, RUNNER_LOST, Some(EndWhy::RunnerDoesNotKnowIt), out)
                }
                // a late attempt still running there: its log and result are kept as that attempt's
                AttemptState::Requeued if listed_alive => out.push(Effect::ResumeLog {
                    job: key.0.clone(),
                    attempt: key.1,
                    offset: a.log_offset,
                }),
                AttemptState::Requeued => a.state = AttemptState::Lost,
                // cancelled while its link was down, and it runs on: told now
                AttemptState::Finished if listed_alive && cancelled => {
                    out.push(Effect::SendCancel {
                        runner: runner.into(),
                        r: JobRef {
                            job: key.0.clone(),
                            attempt: key.1,
                            nonce: a.nonce,
                        },
                    })
                }
                _ => {}
            }
        }
    }

    /// Attempt ATTEMPT of JOB.
    pub fn attempt(&self, job: &str, attempt: u32) -> Option<&Attempt> {
        self.attempts.get(&(job.to_string(), attempt))
    }

    /// JOB's current attempt: its number and state.
    pub fn current(&self, job: &str) -> Option<(u32, &Attempt)> {
        let n = self.jobs.get(job)?.current;
        Some((n, self.attempt(job, n)?))
    }

    /// Whether the log of attempt ATTEMPT of JOB is a late one's (`log.N`): the job has another attempt, or went back to
    /// the queue. Only the current attempt that its job still has writes `log`.
    pub fn late_log(&self, job: &str, attempt: u32) -> bool {
        self.current(job)
            .is_none_or(|(n, a)| n != attempt || a.state == AttemptState::Requeued)
    }

    /// Whether a frame about R from RUNNER counts: `Some(false)` for the job's current attempt, `Some(true)` for a
    /// late one, `None` when the hub never gave RUNNER that attempt with that nonce.
    pub fn frame_ok(&self, runner: &str, r: &JobRef) -> Option<bool> {
        let a = self.attempt(&r.job, r.attempt)?;
        if a.runner != runner || a.nonce != r.nonce {
            return None;
        }
        let current = self
            .jobs
            .get(&r.job)
            .is_some_and(|j| j.current == r.attempt);
        Some(!current)
    }

    /// The attempts the hub holds on RUNNER (open, or a late one it keeps the log of), by whole reference: what the
    /// hub's `named` frame tells the runner, so it ends nothing the hub may still want.
    pub fn named(&self, runner: &str) -> Vec<JobRef> {
        self.attempts
            .iter()
            .filter(|(_, a)| {
                a.runner == runner && (a.state.open() || a.state == AttemptState::Requeued)
            })
            .map(|((job, attempt), a)| JobRef {
                job: job.clone(),
                attempt: *attempt,
                nonce: a.nonce,
            })
            .collect()
    }

    /// The attempts RUNNER said it holds started and that run now: what a truthful `ready` of RUNNER lists.
    pub fn held(&self, runner: &str) -> Vec<JobRef> {
        self.attempts
            .iter()
            .filter(|(_, a)| a.runner == runner && a.held && a.state == AttemptState::Running)
            .map(|((job, attempt), a)| JobRef {
                job: job.clone(),
                attempt: *attempt,
                nonce: a.nonce,
            })
            .collect()
    }

    /// The hub sends the runner of late attempt R, which it still lists, a stop at NOW. The first stop starts the wait. While
    /// a wait runs, a later one does not move its limit; after a wait that is over, the attempt lives still, and the wait
    /// starts again.
    pub fn stop_sent(&mut self, r: &JobRef, now: u64) {
        if let Some(a) = self.get_mut(r)
            && a.nonce == r.nonce
            && a.state == AttemptState::Requeued
            && !matches!(a.stop, Some(StopSent::Waits { .. }))
        {
            a.stop = Some(StopSent::at(now));
        }
    }

    /// The attempt of JOB that RUNNER was told to stop and has not ended yet, with the limit of that wait: RUNNER does not
    /// get JOB before.
    pub fn stopping_on(&self, job: &str, runner: &str) -> Option<(u32, u64)> {
        self.attempts
            .range((job.to_string(), 0)..=(job.to_string(), u32::MAX))
            .filter(|(_, a)| a.runner == runner && a.state == AttemptState::Requeued)
            .filter_map(|((_, n), a)| match a.stop {
                Some(StopSent::Waits { until }) => Some((*n, until)),
                _ => None,
            })
            .max_by_key(|(_, until)| *until)
    }

    /// The waits for a stopped attempt whose limit has come at NOW end here; their jobs.
    pub fn stops_over(&mut self, now: u64) -> Vec<String> {
        self.attempts
            .iter_mut()
            .filter(|(_, a)| {
                a.state == AttemptState::Requeued
                    && matches!(a.stop, Some(StopSent::Waits { until }) if until <= now)
            })
            .map(|((job, _), a)| {
                a.stop = Some(StopSent::Over);
                job.clone()
            })
            .collect()
    }

    /// Every time an attempt waits for, each with its kind: a detached attempt's grace ends, a running one's silence passes
    /// its wall maximum (the hub asks), an ask gets no word (the hub ends it), an offer gets no word (the hub takes it
    /// back), a stopped one's runner does not say that it ended (the runner may get the job again). What [`Event::Tick`]
    /// and [`Self::stops_over`] look at, as times.
    pub fn deadlines(&self) -> Vec<(Due, u64)> {
        self.attempts
            .values()
            .filter_map(|a| match a.state {
                AttemptState::Detached { grace_until, .. } => Some((Due::Grace, grace_until)),
                AttemptState::Running if a.box_s > 0 => Some(match a.asked {
                    None => (
                        Due::WallMax,
                        a.heard.saturating_add(a.box_s).saturating_add(1),
                    ),
                    Some(t) => (Due::Ask, t.saturating_add(ASK_WAIT_S)),
                }),
                AttemptState::Offered => Some((Due::Offer, a.heard.saturating_add(OFFER_WAIT_S))),
                // timer: peer-may-vanish (a runner that dropped the attempt sends nothing about it)
                AttemptState::Requeued => match a.stop {
                    Some(StopSent::Waits { until }) => Some((Due::LastAttempt, until)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The detached attempts whose grace has ended at NOW.
    pub fn graces_due(&self, now: u64) -> Vec<(String, u32)> {
        self.attempts
            .iter()
            .filter(|(_, a)| {
                matches!(a.state, AttemptState::Detached { grace_until, .. } if grace_until <= now)
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The time box R's attempt was offered with is BOX_S seconds.
    pub fn boxed(&mut self, r: &JobRef, box_s: u64) {
        if let Some(a) = self.get_mut(r) {
            a.box_s = box_s;
        }
    }

    /// Word came from R's runner about R at NOW (its log grew): the silence past its wall maximum starts again, and an
    /// ask that was open is answered.
    pub fn heard_from(&mut self, r: &JobRef, now: u64) {
        if let Some(a) = self.get_mut(r)
            && a.nonce == r.nonce
        {
            a.heard = now;
            a.asked = None;
        }
    }

    /// The hub's copy of R's log now ends at UPTO.
    pub fn logged(&mut self, r: &JobRef, upto: u64) {
        if let Some(a) = self.get_mut(r)
            && a.nonce == r.nonce
        {
            a.log_offset = upto;
        }
    }

    /// Puts back an attempt the database kept (a hub restart), before [`Event::HubRestarted`] detaches the open ones.
    pub fn restore(
        &mut self,
        job: &str,
        attempt: u32,
        a: Attempt,
        current: bool,
        restartable: bool,
        cancelled: bool,
    ) {
        self.attempts.insert((job.to_string(), attempt), a);
        if current {
            self.jobs.insert(
                job.to_string(),
                JobRow {
                    current: attempt,
                    restartable,
                    cancelled: cancelled.then_some(attempt),
                },
            );
        }
    }

    /// Drops every attempt of JOB, open or not: its job left them (requeued or ended by the job store), so a frame
    /// about one is ignored from now on.
    pub fn drop_job(&mut self, job: &str) {
        self.attempts.retain(|(j, _), _| j != job);
        self.jobs.remove(job);
    }

    /// JOB's attempts, by number.
    pub fn of(&self, job: &str) -> Vec<(u32, Attempt)> {
        self.attempts
            .iter()
            .filter(|((j, _), _)| j == job)
            .map(|((_, n), a)| (*n, a.clone()))
            .collect()
    }

    /// Forgets JOB once its verdict is recorded and no late attempt is open.
    pub fn forget(&mut self, job: &str) {
        let open = self
            .attempts
            .iter()
            .any(|((j, _), a)| j == job && (a.state.open() || a.state == AttemptState::Requeued));
        if !open {
            self.attempts.retain(|(j, _), _| j != job);
            self.jobs.remove(job);
        }
    }

    /// Late attempt ATTEMPT of JOB is of no more use to the hub, and no word of its end will come: it is lost, and JOB is
    /// forgotten with its last open one. The hub's next list to its runner does not name it.
    pub fn drop_late(&mut self, job: &str, attempt: u32) {
        if let Some(a) = self.attempts.get_mut(&(job.to_string(), attempt))
            && a.state == AttemptState::Requeued
        {
            a.state = AttemptState::Lost;
        }
        self.forget(job);
    }

    /// Every attempt, by job and number.
    pub fn attempts(&self) -> impl Iterator<Item = (&(String, u32), &Attempt)> {
        self.attempts.iter()
    }
}

/// One row's result as the hub keeps it (`rq_rows`): its verdict (`pass`, `fail`, `skip`, `crash`), and the attempt
/// and machine that gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowResult {
    pub verdict: String,
    pub attempt: u32,
    pub machine: String,
}

/// The rows a job's attempts gave, by row and attempt. The union holds each row once, from its latest attempt, in
/// whatever order the attempts' rows came in (design §6.9, "Partial results").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    by: BTreeMap<String, BTreeMap<u32, (String, String)>>,
}

impl Rows {
    /// ATTEMPT on MACHINE gave ROW the result VERDICT.
    pub fn record(&mut self, attempt: u32, row: &str, verdict: &str, machine: &str) {
        self.by
            .entry(row.to_string())
            .or_default()
            .insert(attempt, (verdict.to_string(), machine.to_string()));
    }

    pub fn is_empty(&self) -> bool {
        self.by.is_empty()
    }

    /// Each row once, from its latest attempt.
    pub fn union(&self) -> BTreeMap<String, RowResult> {
        self.by
            .iter()
            .filter_map(|(row, by)| {
                let (&attempt, (verdict, machine)) = by.last_key_value()?;
                Some((
                    row.clone(),
                    RowResult {
                        verdict: verdict.clone(),
                        attempt,
                        machine: machine.clone(),
                    },
                ))
            })
            .collect()
    }

    /// The rows with a result, as `forseti::split::remaining_rows` reads them.
    pub fn done(&self) -> Vec<forseti::split::RowResult> {
        self.union()
            .into_iter()
            .map(|(row, r)| forseti::split::RowResult {
                row,
                pass: !matches!(r.verdict.as_str(), "fail" | "crash"),
            })
            .collect()
    }

    /// The latest attempt that gave a row that counts, and its machine; none with no rows.
    pub fn latest(&self) -> Option<(u32, String)> {
        self.union()
            .into_values()
            .map(|r| (r.attempt, r.machine))
            .max_by_key(|(attempt, _)| *attempt)
    }

    /// Whether an attempt before ATTEMPT gave a row.
    pub fn before(&self, attempt: u32) -> bool {
        self.by
            .values()
            .any(|by| by.keys().next().is_some_and(|&a| a < attempt))
    }
}

/// LATEST, the `result.json` of a job's last attempt, with the counts, rows and failing names of the union of its
/// attempts' rows. A pass is judged again over the union under EXPECT (a row an earlier attempt failed stays failed);
/// any other verdict stands.
pub fn union_result(latest: &Value, rows: &Rows, expect: &forseti::Expect) -> Value {
    use sleipnir::jobs::parse::{Parsed, RowVerdict, judge};
    if rows.is_empty() {
        return latest.clone();
    }
    let mut p = Parsed {
        counts_rows: true,
        ..Parsed::default()
    };
    let (mut listed, mut failing) = (vec![], vec![]);
    for (name, r) in rows.union() {
        let Ok(v) = serde_json::from_value::<RowVerdict>(Value::String(r.verdict.clone())) else {
            continue;
        };
        let c = &mut p.counts;
        match v {
            RowVerdict::Pass => c.passed += 1,
            RowVerdict::Fail => c.failed += 1,
            RowVerdict::Skip => c.skipped += 1,
            RowVerdict::Crash => c.crashed += 1,
        }
        if v != RowVerdict::Skip {
            c.ran += 1;
        }
        if matches!(v, RowVerdict::Fail | RowVerdict::Crash) {
            failing.push(name.clone());
        }
        listed.push(
            json!({"name": name, "verdict": r.verdict, "attempt": r.attempt, "machine": r.machine}),
        );
    }
    let mut out = latest.clone();
    let Some(o) = out.as_object_mut() else {
        return out;
    };
    if latest["verdict"] == "Pass" {
        o.insert("verdict".into(), json!(judge(&p, expect)));
    }
    o.insert("counts".into(), json!(p.counts));
    o.insert("rows".into(), Value::Array(listed));
    o.insert("failing".into(), json!(failing));
    out
}

/// The notice of a frame that doesn't count.
fn ignore(runner: &str, r: &JobRef, what: &str) -> Effect {
    Effect::Ignore {
        notice: format!(
            "runner {runner}: {what} about {} attempt {} ({:?}), which the hub never gave it: ignored",
            r.job, r.attempt, r.nonce
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::RunnerCfg;

    const A: &str = "desktop";
    const N1: Nonce = Nonce([1; 16]);

    fn r1() -> JobRef {
        JobRef {
            job: "j1".into(),
            attempt: 1,
            nonce: N1,
        }
    }

    /// j1's attempt 1 running on A with GRACE_S.
    fn running(grace_s: u64, restartable: bool) -> Core {
        let mut c = Core::default();
        c.step(
            100,
            Event::Placed {
                job: "j1".into(),
                attempt: 1,
                nonce: N1,
                runner: A.into(),
                grace_s,
                restartable,
            },
        );
        c.step(
            100,
            Event::Started {
                runner: A.into(),
                r: r1(),
            },
        );
        c.logged(&r1(), 7);
        c
    }

    fn state(c: &Core) -> AttemptState {
        c.attempt("j1", 1).expect("attempt 1").state
    }

    fn hello(c: &mut Core, listed: Vec<Listed>) -> Vec<Effect> {
        c.step(
            200,
            Event::Hello {
                runner: A.into(),
                listed,
            },
        )
    }

    fn listed(state: ListedState) -> Vec<Listed> {
        vec![Listed {
            r: r1(),
            state,
            log_offset: 30,
        }]
    }

    fn placed(c: &mut Core, attempt: u32, nonce: Nonce, at: u64) {
        c.step(
            at,
            Event::Placed {
                job: "j1".into(),
                attempt,
                nonce,
                runner: A.into(),
                grace_s: 600,
                restartable: true,
            },
        );
    }

    // [D] pure (review L2): an offer whose answer never comes is not held until the link ends: past OFFER_WAIT_S with no
    // word its runner is told to drop it and the job goes back to the queue, as a refusal
    #[test]
    fn an_offer_with_no_answer_ends_as_a_refusal() {
        let mut c = Core::default();
        placed(&mut c, 1, N1, 100);
        assert!(c.step(100 + OFFER_WAIT_S - 1, Event::Tick).is_empty());
        assert!(
            c.deadlines().contains(&(Due::Offer, 100 + OFFER_WAIT_S)),
            "{:?}",
            c.deadlines()
        );
        let out = c.step(100 + OFFER_WAIT_S, Event::Tick);
        assert!(
            out.contains(&Effect::SendCancel {
                runner: A.into(),
                r: r1()
            }),
            "{out:?}"
        );
        assert!(
            out.contains(&Effect::Requeue {
                job: "j1".into(),
                reason: REFUSED.into()
            }),
            "{out:?}"
        );
        assert_eq!(state(&c), AttemptState::Requeued);
    }

    // [D] pure: the hub stops an attempt whose job goes back to the queue (an offer with no answer, a move): that runner is
    // told to stop, and the attempt is waited for there and nowhere else, until its runner says that it ended, a hello
    // does not name it, or the limit comes. A second stop does not move the limit
    #[test]
    fn a_stopped_attempt_is_waited_for_on_its_runner_until_its_end_or_the_limit() {
        let offered = |c: &mut Core| {
            c.step(100 + OFFER_WAIT_S, Event::Tick);
            100 + OFFER_WAIT_S
        };
        let moved = |c: &mut Core| {
            let job = "j1".into();
            c.step(150, Event::Move { job, reason: MOVED });
            150
        };
        let stops: [&dyn Fn(&mut Core) -> u64; 2] = [&offered, &moved];
        for stop in stops {
            let stopped = || {
                let mut c = Core::default();
                placed(&mut c, 1, N1, 100);
                let at = stop(&mut c);
                (c, at + LAST_ATTEMPT_WAIT_S)
            };
            let (mut c, until) = stopped();
            assert_eq!(c.stopping_on("j1", A), Some((1, until)));
            assert_eq!(c.stopping_on("j1", "other"), None);
            assert_eq!(c.stopping_on("j2", A), None);
            c.stop_sent(&r1(), until - 1);
            assert_eq!(c.stopping_on("j1", A), Some((1, until)), "the same limit");
            assert_eq!(c.deadlines(), [(Due::LastAttempt, until)]);
            assert!(c.stops_over(until - 1).is_empty());
            assert_eq!(c.stops_over(until), ["j1"]);
            assert_eq!(c.stopping_on("j1", A), None);
            assert_eq!(c.deadlines(), [], "no time is waited for again");
            assert!(c.stops_over(until + 1).is_empty(), "said once");

            let ends = [
                Event::Finished {
                    runner: A.into(),
                    r: r1(),
                    result: cancelled(),
                },
                Event::Refused {
                    runner: A.into(),
                    r: r1(),
                    waited: None,
                },
                Event::Hello {
                    runner: A.into(),
                    listed: vec![],
                },
            ];
            for end in ends {
                let (mut c, until) = stopped();
                let said = format!("{end:?}");
                let out = c.step(until - 1, end);
                assert!(
                    !out.iter().any(|e| matches!(e, Effect::Requeue { .. })),
                    "{said}: {out:?}"
                );
                assert_eq!(c.stopping_on("j1", A), None, "{said}");
                assert_eq!(c.deadlines(), [], "{said}");
            }
        }
    }

    // [D] pure: an attempt ended for its silence on a link that is up: its runner may run it still, so it is told to stop it,
    // and the job waits for that end there
    #[test]
    fn an_attempt_ended_for_its_silence_is_stopped_on_its_runner() {
        let mut c = boxed_running(true);
        c.step(701, Event::Tick);
        let at = 701 + ASK_WAIT_S;
        let out = c.step(at, Event::Tick);
        let stop = Effect::SendCancel {
            runner: A.into(),
            r: r1(),
        };
        assert!(out.contains(&stop), "{out:?}");
        assert_eq!(
            c.stopping_on("j1", A),
            Some((1, at + LAST_ATTEMPT_WAIT_S)),
            "{out:?}"
        );
    }

    // [D] pure: the limit of the wait has passed, and then the runner lists the attempt: it lives, the hub stops it again, and
    // the wait starts again. While it waits, one more stop does not move the limit
    #[test]
    fn a_stopped_attempt_that_is_listed_after_the_limit_is_waited_for_again() {
        let mut c = Core::default();
        placed(&mut c, 1, N1, 100);
        let job = "j1".into();
        c.step(150, Event::Move { job, reason: MOVED });
        let over = 150 + LAST_ATTEMPT_WAIT_S;
        assert_eq!(c.stops_over(over), ["j1"]);
        c.stop_sent(&r1(), over + 5);
        let again = Some((1, over + 5 + LAST_ATTEMPT_WAIT_S));
        assert_eq!(c.stopping_on("j1", A), again);
        c.stop_sent(&r1(), over + 9);
        assert_eq!(c.stopping_on("j1", A), again, "the same limit");
    }

    // [D] pure (audit D4): a cancel is owed to the attempt it was sent to: the job's next attempt is not cancelled by it
    #[test]
    fn a_cancel_belongs_to_its_attempt() {
        let mut c = Core::default();
        placed(&mut c, 1, N1, 100);
        c.step(101, Event::Cancel { job: "j1".into() });
        let out = c.step(
            102,
            Event::Refused {
                runner: A.into(),
                r: r1(),
                waited: None,
            },
        );
        assert!(
            out.iter().any(|e| matches!(e, Effect::Verdict { .. })),
            "{out:?}"
        );
        let n2 = Nonce([2; 16]);
        placed(&mut c, 2, n2, 103);
        let out = c.step(
            104,
            Event::Refused {
                runner: A.into(),
                r: JobRef {
                    job: "j1".into(),
                    attempt: 2,
                    nonce: n2,
                },
                waited: None,
            },
        );
        assert!(
            out.iter().any(|e| matches!(e, Effect::Requeue { .. })),
            "{out:?}"
        );
    }

    fn requeue() -> Effect {
        Effect::Requeue {
            job: "j1".into(),
            reason: RUNNER_LOST.into(),
        }
    }

    // [D] pure: a hello that does not name an attempt the hub holds open ends it with the typed reason "the runner does
    // not know it": requeued when its job restarts, lost when it does not
    #[test]
    fn a_hello_that_lacks_an_open_attempt_ends_it_with_a_typed_reason() {
        for restartable in [true, false] {
            let mut c = running(600, restartable);
            hello(&mut c, vec![]);
            let a = c.attempt("j1", 1).expect("attempt 1");
            assert_eq!(
                a.state,
                if restartable {
                    AttemptState::Requeued
                } else {
                    AttemptState::Lost
                }
            );
            assert_eq!(a.why, Some(EndWhy::RunnerDoesNotKnowIt));
        }
        // an attempt it does name keeps no reason
        let mut c = running(600, true);
        hello(&mut c, listed(ListedState::Running));
        assert_eq!(c.attempt("j1", 1).expect("attempt 1").why, None);
    }

    /// j1's attempt 1, running, offered with a wall maximum of 600 s; the last frame came at 100.
    fn boxed_running(restartable: bool) -> Core {
        let mut c = running(600, restartable);
        c.boxed(&r1(), 600);
        c
    }

    // [D] pure: past its wall maximum with no frame, the hub asks its runner once (an `attach`, which the runner answers
    // with its state); a frame answers; with none, 60 s later the attempt ends "no word past its wall maximum"
    #[test]
    fn an_attempt_silent_past_its_wall_maximum_is_asked_once_and_then_ended() {
        let mut c = boxed_running(true);
        assert_eq!(c.step(700, Event::Tick), [], "not past the maximum yet");
        let ask = Effect::ResumeLog {
            job: "j1".into(),
            attempt: 1,
            offset: 7,
        };
        assert_eq!(
            c.step(701, Event::Tick),
            std::slice::from_ref(&ask),
            "asked"
        );
        assert_eq!(c.step(702, Event::Tick), [], "asked once");
        assert_eq!(state(&c), AttemptState::Running);
        // no word after the wait: ended, with its reason, back to the queue
        assert_eq!(c.step(701 + ASK_WAIT_S - 1, Event::Tick), []);
        let e = c.step(701 + ASK_WAIT_S, Event::Tick);
        assert_eq!(e[0], requeue_for(EndWhy::NoWordPastWallMax));
        let a = c.attempt("j1", 1).expect("attempt 1");
        assert_eq!(a.state, AttemptState::Requeued);
        assert_eq!(a.why, Some(EndWhy::NoWordPastWallMax));
        // a frame after the ask is the answer: it is asked again only past a new silence
        let mut c = boxed_running(true);
        assert_eq!(c.step(701, Event::Tick), [ask]);
        c.step(
            710,
            Event::FrameFrom {
                runner: A.into(),
                r: r1(),
            },
        );
        assert_eq!(c.step(701 + ASK_WAIT_S, Event::Tick), []);
        assert_eq!(state(&c), AttemptState::Running);
        // a job that does not restart is lost with the same reason
        let mut c = boxed_running(false);
        c.step(701, Event::Tick);
        let e = c.step(701 + ASK_WAIT_S, Event::Tick);
        assert_eq!(e, [Effect::Lost { job: "j1".into() }]);
        assert_eq!(
            c.attempt("j1", 1).expect("attempt 1").why,
            Some(EndWhy::NoWordPastWallMax)
        );
    }

    fn requeue_for(_why: EndWhy) -> Effect {
        requeue()
    }

    /// One step of a random order: what the core hears next.
    #[derive(Clone, Debug)]
    enum Step {
        Frame,
        Finished,
        HelloNamed,
        HelloEmpty,
        Cancel,
        Tick(u64),
    }

    fn step_strategy() -> impl proptest::strategy::Strategy<Value = Step> {
        use proptest::prelude::*;
        prop_oneof![
            Just(Step::Frame),
            Just(Step::Finished),
            Just(Step::HelloNamed),
            Just(Step::HelloEmpty),
            Just(Step::Cancel),
            (1u64..2000).prop_map(Step::Tick),
        ]
    }

    /// Runs STEPS from a running, boxed attempt (the clock only goes forward).
    fn drive(restartable: bool, steps: &[Step]) -> (Core, u64) {
        let mut c = boxed_running(restartable);
        let mut now = 100u64;
        for s in steps {
            let ev = match s {
                Step::Frame => Event::FrameFrom {
                    runner: A.into(),
                    r: r1(),
                },
                Step::Finished => Event::Finished {
                    runner: A.into(),
                    r: r1(),
                    result: json!({"verdict": "Pass"}),
                },
                Step::HelloNamed => Event::Hello {
                    runner: A.into(),
                    listed: listed(ListedState::Running),
                },
                Step::HelloEmpty => Event::Hello {
                    runner: A.into(),
                    listed: vec![],
                },
                Step::Cancel => Event::Cancel { job: "j1".into() },
                Step::Tick(d) => {
                    now += d;
                    Event::Tick
                }
            };
            c.step(now, ev);
        }
        (c, now)
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig { cases: 128, ..Default::default() })]

        // [D] property (the state rule, hub side): over random orders of frames, hellos, stops and clocks, an attempt that
        // is open and heard from nothing more ends within its wall maximum plus the ask's wait, with a typed reason, and a
        // hello that lacks it ends it at once; a stop (Cancel) never leaves it open once its runner is silent.
        #[test]
        fn an_open_attempt_reaches_an_end_with_a_reason_when_its_runner_goes_silent(
            restartable in proptest::prelude::any::<bool>(),
            steps in proptest::collection::vec(step_strategy(), 0..30),
        ) {
            let (mut c, now) = drive(restartable, &steps);
            let open = |c: &Core| c.attempt("j1", 1).is_some_and(|a| a.state.open());
            // the runner says nothing more: two ticks, a wall maximum and an ask's wait apart, end it
            if open(&c) {
                c.step(now + 601 + 1, Event::Tick);
                c.step(now + 601 + 1 + ASK_WAIT_S, Event::Tick);
                c.step(now + 2 * (601 + 1 + ASK_WAIT_S), Event::Tick);
                proptest::prop_assert!(!open(&c), "still open: {:?}", c.attempt("j1", 1));
                let why = c.attempt("j1", 1).and_then(|a| a.why);
                proptest::prop_assert_eq!(why, Some(EndWhy::NoWordPastWallMax));
            }
            // a hello that does not name it ends an open attempt at once, with its reason
            let (mut c, now) = drive(restartable, &steps);
            if open(&c) {
                c.step(now + 1, Event::Hello { runner: A.into(), listed: vec![] });
                proptest::prop_assert!(!open(&c));
                let why = c.attempt("j1", 1).and_then(|a| a.why);
                proptest::prop_assert_eq!(why, Some(EndWhy::RunnerDoesNotKnowIt));
            }
            // a restart is idempotent: a second restart at the same clock changes nothing
            let (mut c, now) = drive(restartable, &steps);
            c.step(now, Event::HubRestarted);
            let once = c.clone();
            c.step(now, Event::HubRestarted);
            proptest::prop_assert_eq!(c, once);
        }
    }

    // [D] pure: each way into `detached`, and each row of the design's table out of it
    #[test]
    fn detached_is_exactly_the_designs() {
        // in: the link down, or the hub restarted; neither is a verdict
        let mut c = running(600, true);
        let e = c.step(150, Event::LinkLost { runner: A.into() });
        assert_eq!(e, []);
        assert_eq!(
            state(&c),
            AttemptState::Detached {
                since: 150,
                grace_until: 750
            }
        );
        let mut c = running(600, true);
        assert_eq!(c.step(160, Event::HubRestarted), []);
        assert_eq!(
            state(&c),
            AttemptState::Detached {
                since: 160,
                grace_until: 760
            }
        );
        let detached = || {
            let mut c = running(600, true);
            c.step(150, Event::LinkLost { runner: A.into() });
            c
        };
        // a restart of the hub gives one that is detached already its whole grace again: no runner could be heard while no
        // hub ran. It is unreachable since the first loss
        let mut c = detached();
        assert_eq!(c.step(700, Event::HubRestarted), []);
        assert_eq!(
            state(&c),
            AttemptState::Detached {
                since: 150,
                grace_until: 1300
            }
        );
        // hello lists it running: running, the log resumes from the hub's offset
        let mut c = detached();
        let e = hello(&mut c, listed(ListedState::Running));
        assert_eq!(
            e,
            [Effect::ResumeLog {
                job: "j1".into(),
                attempt: 1,
                offset: 7
            }]
        );
        assert_eq!(state(&c), AttemptState::Running);
        // hello lists it finished: running until its `finished` frame, which is the verdict
        let mut c = detached();
        hello(&mut c, listed(ListedState::Finished));
        assert_eq!(state(&c), AttemptState::Running);
        let result = json!({"verdict": "Pass"});
        let e = c.step(
            210,
            Event::Finished {
                runner: A.into(),
                r: r1(),
                result: result.clone(),
            },
        );
        assert_eq!(
            e,
            [Effect::Verdict {
                job: "j1".into(),
                attempt: 1,
                result
            }]
        );
        assert_eq!(state(&c), AttemptState::Finished);
        // hello doesn't list it, or lists it lost: requeued now
        for l in [vec![], listed(ListedState::Lost)] {
            let mut c = detached();
            assert_eq!(hello(&mut c, l), [requeue()]);
            assert_eq!(state(&c), AttemptState::Requeued);
        }
        // the grace ends: requeued; a grace end for an attempt that reattached changes nothing
        let mut c = detached();
        assert_eq!(c.graces_due(749), []);
        assert_eq!(c.graces_due(750), [("j1".to_string(), 1)]);
        let e = c.step(
            750,
            Event::GraceEnded {
                job: "j1".into(),
                attempt: 1,
            },
        );
        assert_eq!(e, [requeue()]);
        let mut c = detached();
        hello(&mut c, listed(ListedState::Running));
        let e = c.step(
            750,
            Event::GraceEnded {
                job: "j1".into(),
                attempt: 1,
            },
        );
        assert_eq!(e, []);
        assert_eq!(state(&c), AttemptState::Running);
        // the cloud API says the machine is gone: requeued now, detached or not
        for mut c in [detached(), running(600, true)] {
            assert_eq!(
                c.step(300, Event::CloudGone { runner: A.into() }),
                [requeue()]
            );
        }
        // not restartable: the last three end it lost
        let lost = || {
            let mut c = running(600, false);
            c.step(150, Event::LinkLost { runner: A.into() });
            c
        };
        let want = [Effect::Lost { job: "j1".into() }];
        let mut c = lost();
        assert_eq!(hello(&mut c, vec![]), want);
        assert_eq!(state(&c), AttemptState::Lost);
        let mut c = lost();
        let e = c.step(
            750,
            Event::GraceEnded {
                job: "j1".into(),
                attempt: 1,
            },
        );
        assert_eq!(e, want);
        let mut c = lost();
        assert_eq!(c.step(300, Event::CloudGone { runner: A.into() }), want);
        // a requeued attempt that finishes later is late: kept, never a verdict
        let mut c = detached();
        hello(&mut c, vec![]);
        let e = c.step(
            400,
            Event::Finished {
                runner: A.into(),
                r: r1(),
                result: json!({"verdict": "Red"}),
            },
        );
        assert_eq!(
            e,
            [Effect::KeepLate {
                job: "j1".into(),
                attempt: 1
            }]
        );
    }

    // [D] pure (fault 2026-12-19T20:03:58Z: `jobs stop` of a job on a runner whose link was down, while `runner bench` ran;
    // the hub ended the job at once and forgot the attempt, so the runner was never told and its later hellos listed the
    // attempt as one "the hub never gave it"): a cancel while detached keeps the attempt open and cancelled, the cancel
    // goes to the runner at its hello, and a grace that ends first ends it cancelled, never requeued
    #[test]
    fn a_cancel_while_detached_is_sent_at_the_runners_hello() {
        let detached = || {
            let mut c = running(600, true);
            c.step(150, Event::LinkLost { runner: A.into() });
            c
        };
        let mut c = detached();
        let e = c.step(160, Event::Cancel { job: "j1".into() });
        assert_eq!(e, [], "no verdict while the runner can't be told");
        assert!(
            matches!(state(&c), AttemptState::Detached { .. }),
            "{:?}",
            state(&c)
        );
        let e = hello(&mut c, listed(ListedState::Running));
        assert!(
            e.contains(&Effect::SendCancel {
                runner: A.into(),
                r: r1()
            }),
            "the runner hears the cancel at its hello: {e:?}"
        );
        let mut c = detached();
        c.step(160, Event::Cancel { job: "j1".into() });
        let e = c.step(
            750,
            Event::GraceEnded {
                job: "j1".into(),
                attempt: 1,
            },
        );
        assert_eq!(
            e,
            [Effect::Verdict {
                job: "j1".into(),
                attempt: 1,
                result: cancelled()
            }],
            "a grace that ends first ends it cancelled"
        );
    }

    // [D] pure: rows from two attempts, the later one's results winning; the counts are the union's
    #[test]
    fn union_with_latest_attempt_winning() {
        let mut rows = Rows::default();
        // attempt 2 reran b and c (a requeue), attempt 1's late result came after it
        rows.record(2, "b", "pass", "laptop");
        rows.record(2, "c", "fail", "laptop");
        for (row, v) in [("a", "pass"), ("b", "fail"), ("c", "pass"), ("d", "skip")] {
            rows.record(1, row, v, "desktop");
        }
        let u = rows.union();
        let got: Vec<(&str, &str, u32, &str)> = u
            .iter()
            .map(|(n, r)| {
                (
                    n.as_str(),
                    r.verdict.as_str(),
                    r.attempt,
                    r.machine.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("a", "pass", 1, "desktop"),
                ("b", "pass", 2, "laptop"),
                ("c", "fail", 2, "laptop"),
                ("d", "skip", 1, "desktop"),
            ]
        );
        assert!(rows.before(2) && !rows.before(1));
        let done: Vec<String> = rows.done().into_iter().map(|d| d.row).collect();
        assert_eq!(done, ["a", "b", "c", "d"]);
        // attempt 2's own result passed with its two rows; the union has four, one failed
        let latest = json!({
            "verdict": "Pass",
            "counts": {"ran": 2, "passed": 2, "failed": 0, "skipped": 0, "crashed": 0},
            "rows": [],
            "failing": [],
            "wall_s": 3.0,
        });
        let v = union_result(&latest, &rows, &forseti::Expect::default());
        assert_eq!(
            v["counts"],
            json!({"ran": 3, "passed": 2, "failed": 1, "skipped": 1, "crashed": 0})
        );
        assert_eq!(v["verdict"], "Red", "{v}");
        assert_eq!(v["failing"], json!(["c"]));
        assert_eq!(
            v["rows"][1],
            json!({"name": "b", "verdict": "pass", "attempt": 2, "machine": "laptop"})
        );
        assert_eq!(v["wall_s"], 3.0, "the rest is the latest attempt's");
        // a verdict other than a pass stands; no rows: the result as it came
        let timed_out = json!({"verdict": "Timeout"});
        assert_eq!(
            union_result(&timed_out, &rows, &forseti::Expect::default())["verdict"],
            "Timeout"
        );
        assert_eq!(
            union_result(&latest, &Rows::default(), &forseti::Expect::default()),
            latest
        );
    }

    // [D] pure (the stale attempts of 2026-12-08, and proof run 9's flood of `done` frames): an attempt the hub never gave
    // the runner is ignored by the hello, running or ended: no `done`, no `cancel`. The runner decides by the hub's `named`
    // frame (it holds a running one for its grace and then ends it; it closes an ended one)
    #[test]
    fn a_listed_attempt_the_hub_never_gave_is_ignored_and_never_told_anything() {
        let stale = |n: u8, state| Listed {
            r: JobRef {
                job: format!("old{n}"),
                attempt: 1,
                nonce: Nonce([n; 16]),
            },
            state,
            log_offset: 0,
        };
        let mut c = running(600, true);
        let mut list = listed(ListedState::Running);
        list.push(stale(2, ListedState::Lost));
        list.push(stale(3, ListedState::Finished));
        list.push(stale(4, ListedState::Running));
        let e = hello(&mut c, list);
        // proof run 9: a hello that told `done` for every old folder filled the runner's control class; the hub says
        // nothing for what it does not hold (its `named` frame does not list them, and the runner closes them itself)
        assert!(
            e.iter()
                .all(|x| !matches!(x, Effect::SendDone { .. } | Effect::SendCancel { .. })),
            "{e:?}"
        );
        assert_eq!(
            e.iter()
                .filter(|x| matches!(x, Effect::Ignore { .. }))
                .count(),
            3,
            "{e:?}"
        );
        // the hub names what it holds, by whole reference
        assert_eq!(c.named(A), [r1()]);
    }

    // [D] pure: after a hello, a listed running attempt is held, a listed finished one is not (its `finished` follows its
    // attach). No frame but the attempt's own ends it
    #[test]
    fn a_hello_marks_a_listed_running_attempt_held_and_a_finished_one_not() {
        let mut c = running(600, true);
        c.step(150, Event::LinkLost { runner: A.into() });
        assert!(matches!(state(&c), AttemptState::Detached { .. }));
        hello(&mut c, listed(ListedState::Running));
        assert_eq!(c.held(A), [r1()]);

        let mut c = running(600, true);
        c.step(150, Event::LinkLost { runner: A.into() });
        hello(&mut c, listed(ListedState::Finished));
        assert_eq!(state(&c), AttemptState::Running);
        assert_eq!(c.held(A), []);
    }

    // [D] pure: the grace comes from the runner's config; without linger a lost link ends the attempt at once
    #[test]
    fn grace_is_0_without_linger() {
        let mut cfg = crate::runners::tests::ssh_runner("desktop", "desktop");
        cfg.linger = false;
        let grace = |cfg: &RunnerCfg| cfg.grace().as_secs();
        let mut c = running(grace(&cfg), true);
        let e = c.step(150, Event::LinkLost { runner: A.into() });
        assert_eq!(e, [requeue()]);
        assert_eq!(state(&c), AttemptState::Requeued);
        cfg.linger = true;
        let mut c = running(grace(&cfg), true);
        assert_eq!(c.step(150, Event::LinkLost { runner: A.into() }), []);
        assert_eq!(
            state(&c),
            AttemptState::Detached {
                since: 150,
                grace_until: 750
            }
        );
    }

    // [D] pure: the time box an attempt was offered with is kept on it, in the row the database keeps, and a row an older
    // hub wrote has none
    #[test]
    fn an_attempt_keeps_the_box_it_was_offered() {
        let mut c = running(0, false);
        c.boxed(&r1(), 30);
        let (_, a) = c.current("j1").expect("the attempt");
        assert_eq!(a.box_s, 30);
        let back: Attempt = serde_json::from_str(&serde_json::to_string(a).unwrap()).unwrap();
        assert_eq!(back.box_s, 30, "the row round trip");
        let mut old = serde_json::to_value(a).unwrap();
        old.as_object_mut().unwrap().remove("box_s");
        let old: Attempt = serde_json::from_value(old).unwrap();
        assert_eq!(old.box_s, 0, "an older row");
    }
}
