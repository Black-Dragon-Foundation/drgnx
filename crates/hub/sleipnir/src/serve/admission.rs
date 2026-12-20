//! An offer's admission and a running job's grow (serve frame loop design, item 2): the owner checks what it keeps (the
//! id, the slot holders, the ladder's stop), and the folder's and the machine's reads, the
//! admission lock and the attempt's folder run on the `serve-admit` class, one at a time and in order. A full class
//! refuses the offer at once, saying so: the hub offers it again.

use super::admit;
use super::attempts::{self, Meta};
use super::calls::{self, AttemptKey};
use super::work::{self, Ctx};
use super::{Live, Next, Serve, now_s, platform, slot};
use crate::linux::resize;
use crate::linux::result::RESULT;
use crate::proto::{Frame, JobRef};
use crate::sync::slot::SlotFamily;
use forseti::{JobId, RunningJob};
use std::io::Write;
use std::path::PathBuf;

/// An offer the owner holds until the one before it is answered: the hub's frame. What admission reads of the owner's own
/// state is taken when the offer's turn comes ([`Serve::offers_go`]), never when the frame arrives (the concurrency audit,
/// C4: a burst of offers is each weighed against the ones admitted before it).
pub(super) struct OfferAsk {
    r: JobRef,
    spec: forseti::JobSpec,
    priority: forseti::Priority,
    expected: Option<forseti::Expected>,
    input_key: String,
    sizing: Option<forseti::Basis>,
}

impl OfferAsk {
    /// Whether it is the offer of attempt R.
    pub(super) fn is(&self, r: &JobRef) -> bool {
        self.r == *r
    }
}

/// An offer as the owner hands it to its call: the hub's frame, and what the owner keeps that admission reads.
struct OfferIn {
    r: JobRef,
    spec: forseti::JobSpec,
    priority: forseti::Priority,
    expected: Option<forseti::Expected>,
    input_key: String,
    sizing: Option<forseti::Basis>,
    /// The running jobs that read a slot of the offer's family, with their input keys.
    holders: Vec<(String, String)>,
    /// The ladder stops admissions.
    stop: bool,
    island: Option<forseti::Island>,
    /// Our started attempts' records and folders.
    started: Vec<(Meta, PathBuf)>,
    probes_running: u32,
    last_start: forseti::LastStart,
}

/// What an offer's call came to.
enum OfferOut {
    /// The answer, as it is.
    Answer(Frame),
    /// The machine has no room now: the hub hears why, and offers it again.
    Waited {
        r: JobRef,
        no: admit::Refused,
        priority: forseti::Priority,
        cores_min: u32,
    },
    /// Admitted: the attempt's folder and record are made.
    Admitted {
        dir: PathBuf,
        meta: Box<Meta>,
        unit_peaks: Vec<u64>,
        /// The key's measured parallelism (`Estimate::Known::parallel`): the most tokens its job can use.
        parallel: Option<f64>,
    },
}

fn refuse(r: JobRef, why: impl Into<String>, reason: Option<forseti::WaitReason>) -> OfferOut {
    OfferOut::Answer(Frame::Refuse {
        r,
        why: why.into(),
        reason,
    })
}

/// The helpers a Linux runner bundle holds next to `sleipnir` (the list of the hub's `runners::bundle`, which a test of
/// the hub keeps equal to the bundle script's): the key helper and the file-read recorder's shim.
const BUNDLE_HELPERS: [&str; 2] = ["drgnx-key", "drgnx-njosn"];

/// The job and input key of attempt L when it reads a slot of family FAMILY, none when it does not. A started attempt
/// reads the instance it leased; an admitted one that has not started reads none yet, but it will lease one at its
/// input key once its inputs are synced, so it counts as well.
fn slot_reader(l: &Live, family: &str) -> Option<(String, String)> {
    if l.ended() || l.meta.spec.writes_tree {
        return None;
    }
    let reads = if l.meta.started().is_some() {
        l.meta
            .slot
            .as_deref()
            .and_then(slot::split_instance)
            .is_some_and(|(f, _)| f == family)
    } else {
        !l.meta.input_key.is_empty() && SlotFamily::of(&l.meta.spec).id() == family
    };
    reads.then(|| (l.meta.r.job.clone(), l.meta.input_key.clone()))
}

impl Ctx {
    /// Why this runner's bundle cannot run the health canary's proof, in words naming the file, or none. Only a Linux
    /// runner that runs from a bundle (its binary is `sleipnir`, next to the helpers) is held to the list: a Mac bundle is
    /// `sleipnir` alone, and a binary of another name (a test's) is no bundle.
    fn bundle_lacks(&self, b: &saman::Blocking) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let exe = self.cfg.exe_path().ok()?;
        if exe.file_name()? != "sleipnir" {
            return None;
        }
        let dir = exe.parent()?;
        BUNDLE_HELPERS
            .iter()
            .find(|h| !eitri::fs::present(b, dir.join(h)))
            .map(|h| format!("the runner bundle in {} lacks `{h}`", dir.display()))
    }

    /// The work of offer O, in the order the checks have always run: the slot family's holders, the same offer again,
    /// the output pool, the ladder's stop, the disk, then the admission under the machine's lock.
    fn offer(&self, b: &saman::Blocking, o: OfferIn) -> OfferOut {
        let family = SlotFamily::of(&o.spec).id();
        if !o.input_key.is_empty() {
            let holders: Vec<(&str, &str)> = o
                .holders
                .iter()
                .map(|(j, k)| (j.as_str(), k.as_str()))
                .collect();
            if let Some(holder) = slot::wait_for(&holders, &o.input_key, self.slot_limit(b)) {
                let reason = forseti::WaitReason::State {
                    dir: self.cfg.root.join("slots").join(&family),
                    holder: JobId(holder.to_string()),
                };
                let why = format!(
                    "every checkout slot of its family is in use by jobs at other inputs ({holder} first)"
                );
                return refuse(o.r, why, Some(reason));
            }
        }
        let dir = attempts::dir(&self.cfg.root, &o.r.job, o.r.attempt);
        if let Ok(meta) = attempts::read_meta(b, &dir) {
            // the same offer again (a lost answer): the same answer; anything else in that folder stays
            if meta.hub_id == self.cfg.hub_id && meta.r == o.r {
                return OfferOut::Answer(Frame::Admit {
                    r: o.r,
                    grant: meta.grant,
                });
            }
            let why = "this runner already holds that job's attempt from another placement";
            return refuse(o.r, why, None);
        }
        // the health canary proves the bundle: a bundle that lacks a helper of the list fails the check now, by the
        // file's name, and not at the first keyed or traced job (audit A9)
        if o.spec.kind == forseti::Kind::Canary
            && let Some(why) = self.bundle_lacks(b)
        {
            return refuse(o.r, why, None);
        }
        if let Some(reason) = self.outputs_busy(b, &o.spec) {
            let why = match &reason {
                forseti::WaitReason::MergeWaiting { output } => {
                    format!("the folder of its `{output}` output waits for a merge")
                }
                forseti::WaitReason::OutputBusy { output } => {
                    format!("every build folder of its `{output}` output is held by running jobs")
                }
                _ => "its output folders are not free".to_string(),
            };
            return refuse(o.r, why, Some(reason));
        }
        // the hub's health canary is never refused for it: its end is the runner's proof, and the runner frozen by one job
        // could never prove itself (proof run 10j2)
        if o.stop && o.spec.kind != forseti::Kind::Canary {
            return refuse(
                o.r,
                "the runner's memory ladder stops admissions",
                Some(forseti::WaitReason::LadderStop),
            );
        }
        // the one floor is the policy's stop floor: admission reads the measured free space, and no pass that runs holds a job
        let mut limits = self.limits;
        // a job the user or an agent started past its soft holds (`jobs start --force`): the battery, the pressure and
        // the start gap are passed, and a probe waits for no probe slot. Memory, cores and the disk floor stay.
        let forced = o.spec.derived.forced;
        if forced {
            limits = limits.forced();
        }
        if let Ok(df) = self.platform.df(b, &self.cfg.root) {
            limits.disk.stop_below_gb = self
                .disk_policy_for(b, df.total)
                .stop_floor
                .div_ceil(crate::sync::guard::GB);
        }
        let metas: Vec<Meta> = o.started.iter().map(|(m, _)| m.clone()).collect();
        let ours: Vec<RunningJob> = work::running_of(
            &metas,
            |id| self.platform.current_mib(b, id),
            |m| work::peak_told(b, &self.cfg.root, m),
        );
        let disk_unused_gib = o
            .started
            .iter()
            .filter(|(_, dir)| !eitri::fs::present(b, dir.join(RESULT)))
            .map(|(m, dir)| {
                u64::from(m.spec.disk_gib).saturating_sub(super::disk::gib(
                    crate::sync::register::blocks_bytes(b, dir),
                ))
            })
            .sum();
        let offer = admit::Offer {
            id: &o.r.job,
            attempt: o.r.attempt,
            spec: &o.spec,
            priority: o.priority,
            expected: o.expected,
            island: o.island.clone(),
            disk_unused_gib,
            basis: o.sizing.clone(),
            probes_running: if forced { 0 } else { o.probes_running },
        };
        let unit_peaks: Vec<u64> = match &offer.basis {
            Some(forseti::Basis {
                estimate: forseti::Estimate::Known { units, .. },
                ..
            }) => units.iter().map(|u| u.1).collect(),
            _ => vec![],
        };
        let parallel = match &offer.basis {
            Some(forseti::Basis {
                estimate: forseti::Estimate::Known { parallel, .. },
                ..
            }) => *parallel,
            _ => None,
        };
        let here = admit::Here {
            b,
            probe: &*self.platform,
            limits: &limits,
            scheduler: &self.scheduler,
            ours: &ours,
            now: now_s(),
        };
        let admitted = admit::admit(b, &here, o.last_start, &offer);
        let admitted = match admitted {
            Err(no) => {
                return OfferOut::Waited {
                    cores_min: o.spec.cores.min,
                    r: o.r,
                    no,
                    priority: o.priority,
                };
            }
            Ok(a) => a,
        };
        // the hub's settings of what a running job holds ride in the offer's basis
        let hold = offer
            .basis
            .as_ref()
            .map_or_else(Default::default, |b| b.settings.hold());
        let need_mib = o.spec.mem_mib.min;
        let takes_part = o.spec.derived.jobserver;
        let meta = Meta {
            hub_id: self.cfg.hub_id.clone(),
            r: o.r.clone(),
            spec: o.spec,
            priority: o.priority,
            grant: admitted.grant,
            jobs: admitted.jobs,
            probe: admitted.probe,
            hold,
            expected: o.expected,
            bundle: self.bundle.clone(),
            unit: None,
            record: forseti::attempt::Attempt::admitted(
                &o.r.job,
                o.r.attempt,
                need_mib,
                admitted.grant.reserve_mib,
                now_s(),
            ),
            input_key: o.input_key,
            slot: None,
            pool_base_mib: takes_part.then_some(admitted.grant.mem_cap_mib),
            no_trace: None,
        };
        // R1: the register entry first, then the folder; an entry that cannot be written refuses the offer
        if let Err(e) = self.register_job(b, &dir, &meta.spec) {
            self.unreserve(b, &o.r);
            return refuse(o.r, format!("the disk register: {e}"), None);
        }
        let made = ["src", platform::OUTPUTS_DIR]
            .iter()
            .try_for_each(|d| eitri::fs::create_dir_all(b, dir.join(d)))
            .and_then(|()| attempts::write_meta(b, &dir, &meta));
        if let Err(e) = made {
            self.unreserve(b, &o.r);
            return refuse(o.r, format!("the attempt's folder: {e}"), None);
        }
        OfferOut::Admitted {
            dir,
            meta: Box::new(meta),
            unit_peaks,
            parallel,
        }
    }
}

impl<W: Write + 'static> Serve<W> {
    pub(super) fn offer(
        &mut self,
        r: JobRef,
        spec: forseti::JobSpec,
        priority: forseti::Priority,
        expected: Option<forseti::Expected>,
        input_key: String,
        sizing: Option<forseti::Basis>,
    ) -> Next {
        if r.job.is_empty() || !r.job.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return self.refuse(r, "a job id is letters and digits");
        }
        self.offers_wait.push_back(OfferAsk {
            r,
            spec,
            priority,
            expected,
            input_key,
            sizing,
        });
        self.offers_go()
    }

    /// The next waiting offer, when none is being admitted: its slot holders, started attempts and probes are read now,
    /// so it counts every offer admitted before it. The end of its call asks for the next one (an event, no timer).
    pub(super) fn offers_go(&mut self) -> Next {
        if self.running("offer") {
            return Next::Go;
        }
        let Some(OfferAsk {
            r,
            spec,
            priority,
            expected,
            input_key,
            sizing,
        }) = self.offers_wait.pop_front()
        else {
            return Next::Go;
        };
        // a slot instance moves to new inputs only once no running job reads it at others (a writer reads its own
        // copy); with the family at its limit and every instance read at other inputs, the job waits and holds nothing
        let family = SlotFamily::of(&spec).id();
        let holders: Vec<(String, String)> = self
            .live
            .values()
            .filter_map(|l| slot_reader(l, &family))
            .collect();
        let o = OfferIn {
            r,
            spec,
            priority,
            expected,
            input_key,
            sizing,
            holders,
            stop: self.stop_admitting,
            island: self.island_state(),
            started: self
                .live
                .values()
                .filter(|l| l.meta.started().is_some() || !l.ended())
                .map(|l| (l.meta.clone(), l.dir.clone()))
                .collect(),
            probes_running: u32::try_from(self.live.values().filter(|l| l.meta.probe).count())
                .unwrap_or(u32::MAX),
            last_start: self.last_start,
        };
        self.admit_call(o)
    }

    /// Grows each running job of CANDIDATES (the platform said it runs near its cap) while the machine has room
    /// ([`admit::grow`], on the admission class, holding the attempt), OURS our running jobs at the sample. The grown
    /// grant is recorded in the attempt's folder there, and here when the call ends.
    pub(super) fn grow(
        &mut self,
        candidates: Vec<(AttemptKey, resize::Sized)>,
        ours: &[RunningJob],
    ) {
        for (key, job) in candidates {
            if self.busy(&key) {
                continue;
            }
            let Some(l) = self.live.get(&key) else {
                continue;
            };
            let id = l.meta.r.job.clone();
            if l.ended() || self.paused.contains(&id) {
                continue;
            }
            let g = admit::Grow {
                job,
                reservation: admit::reservation_job(&id, l.meta.r.attempt),
                head: self.head,
            };
            let (ctx, ours) = (self.ctx(), ours.to_vec());
            let (dir, mut meta) = (l.dir.clone(), l.meta.clone());
            let k = key.clone();
            let work = move |b: &saman::Blocking| {
                let p = &ctx.platform;
                let here = admit::Here {
                    b,
                    probe: &**p,
                    limits: &ctx.limits,
                    scheduler: &ctx.scheduler,
                    ours: &ours,
                    now: now_s(),
                };
                let grown = admit::grow(b, &here, &g, |r| p.resize(b, r));
                match grown {
                    Ok(Some(r)) => {
                        annall::eline!(
                            "sleipnir serve: {id} grows from {} to {} MiB",
                            r.from_mib,
                            r.to_mib
                        );
                        meta.grant.mem_cap_mib = r.to_mib;
                        meta.grant.reserve_mib += r.delta_mib();
                        if let Err(e) = attempts::write_meta(b, &dir, &meta) {
                            annall::eline!("sleipnir serve: {id}'s grown grant: {e}");
                        }
                        Some((r.to_mib, r.delta_mib()))
                    }
                    Ok(None) => None,
                    Err(e) => {
                        annall::eline!("sleipnir serve: {id} can't grow: {}", e.why);
                        None
                    }
                }
            };
            let then = move |s: &mut Serve<W>,
                             _b: &saman::Blocking,
                             done: villa::Result<Option<(u64, u64)>>| {
                match done {
                    Ok(Some((to, delta))) => {
                        if let Some(l) = s.live.get_mut(&k) {
                            l.meta.grant.mem_cap_mib = to;
                            l.meta.grant.reserve_mib += delta;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => annall::eline!("sleipnir serve: {}'s grow: {e}", k.0),
                }
                Next::Go
            };
            self.call(&calls::ADMIT, "grow", Some(key), work, then);
        }
    }

    /// Offer O on the admission class. A guard pass that runs holds nothing: admission reads the measured free space only.
    fn admit_call(&mut self, o: OfferIn) -> Next {
        let r = o.r.clone();
        let key: AttemptKey = (r.job.clone(), r.attempt);
        let ctx = self.ctx();
        self.call(
            &calls::ADMIT,
            "offer",
            Some(key),
            move |b| ctx.offer(b, o),
            move |s, _b, done| {
                let answered = match done {
                    Ok(out) => s.offered(out),
                    // the class is full (a grow holds its places): the hub hears so, and offers it again when this runner
                    // answers another offer or finishes an attempt
                    Err(e) => s.send(&Frame::Refuse {
                        r,
                        why: e.to_string(),
                        reason: Some(forseti::WaitReason::Busy),
                    }),
                };
                if answered == Next::Stop {
                    return Next::Stop;
                }
                s.offers_go()
            },
        )
    }

    /// What an offer's call came to: the hub's answer, and on an admission the attempt's record here.
    fn offered(&mut self, out: OfferOut) -> Next {
        match out {
            OfferOut::Answer(f) => {
                // refused for the ladder's stop: the room says it is stopped (the next read finds it) and, when the
                // stop is over, says that too
                if matches!(
                    &f,
                    Frame::Refuse {
                        reason: Some(forseti::WaitReason::LadderStop),
                        ..
                    }
                ) {
                    self.ready_due = true;
                }
                self.send(&f)
            }
            OfferOut::Waited {
                r,
                no,
                priority,
                cores_min,
            } => {
                // a P1–P2 job waiting for CPU: the running P4–P5 jobs yield at the next `ready`
                if no.reason == Some(forseti::WaitReason::Threads)
                    && matches!(priority, forseti::Priority::P1 | forseti::Priority::P2)
                {
                    self.p12_waiting = true;
                    self.p12_cores = self.p12_cores.max(cores_min);
                }
                // a refusal for a pressure over its limit: `ready` is read on the beat until that figure is under it
                if let Some(forseti::WaitReason::Pressure { what, limit, .. }) = &no.reason {
                    self.pressure_over.refused(what, *limit);
                }
                // once per wait: the offer comes again until it is admitted
                if self.waited.insert(r.job.clone()) {
                    self.mark(&r.job, "waited", &no.why);
                }
                // a refusal for room is followed by the room as the admission counted it, with a newer version: the hub
                // offers no job that needs more until a later room says there is more
                let room = match &no.reason {
                    Some(forseti::WaitReason::NoRoom { need_mib, free_mib }) => {
                        Some(self.room.refused(&r.job, *need_mib, *free_mib))
                    }
                    // the same for disk: what the job needs there with what admitted jobs reserve, and the disk as read
                    Some(forseti::WaitReason::DiskNeed {
                        free_mib,
                        need_mib,
                        reserved_mib,
                        stop_mib,
                    }) => Some(self.room.refused_disk(
                        &r.job,
                        need_mib + reserved_mib,
                        forseti::attempt::DiskRoom {
                            free_mib: *free_mib,
                            stop_mib: *stop_mib,
                        },
                    )),
                    Some(forseti::WaitReason::DiskFloorStop { free_mib, stop_mib }) => {
                        Some(self.room.refused_disk(
                            &r.job,
                            0,
                            forseti::attempt::DiskRoom {
                                free_mib: *free_mib,
                                stop_mib: *stop_mib,
                            },
                        ))
                    }
                    _ => None,
                };
                // a disk that is low may need a pass: an event of the wait, never a hold of the job
                let disk_wait = matches!(
                    &no.reason,
                    Some(
                        forseti::WaitReason::DiskNeed { .. }
                            | forseti::WaitReason::DiskFloorStop { .. }
                    )
                );
                // the disk's own state (read-only, btrfs with no space to allocate): no pass can end it, so the disk is
                // reported now and at every disk event after, until an offer is admitted: the hub holds the job until a
                // report says the disk is fine
                let health_wait = matches!(
                    &no.reason,
                    Some(forseti::WaitReason::DiskReadOnly | forseti::WaitReason::DiskAlloc)
                );
                if self.send(&Frame::Refuse {
                    r,
                    why: no.why,
                    reason: no.reason,
                }) == Next::Stop
                {
                    return Next::Stop;
                }
                if health_wait {
                    self.health_owed = true;
                    return self.disk_report();
                }
                let sent = match room {
                    Some(room) => self.send_room(room),
                    None => Next::Go,
                };
                if sent == Next::Stop {
                    return Next::Stop;
                }
                if disk_wait {
                    return self.disk_event();
                }
                Next::Go
            }
            OfferOut::Admitted {
                dir,
                meta,
                unit_peaks,
                parallel,
            } => {
                let r = meta.r.clone();
                let grant = meta.grant;
                let takes_part = meta.spec.derived.jobserver;
                self.live
                    .insert((r.job.clone(), r.attempt), Live::new(dir, *meta));
                self.waited.remove(&r.job);
                self.health_owed = false;
                if takes_part {
                    // what the pool knows of the job from its admission to its end: its units, its first cap, its bound
                    self.pool_jobs.insert(
                        r.job.clone(),
                        super::pool::Entry::admitted(unit_peaks, grant.mem_cap_mib, parallel),
                    );
                }
                self.mark(&r.job, "admitted", "");
                self.room.admitted(&r.job);
                // what it holds is a change of the room: the next loop reads the machine and says so
                self.ready_due = true;
                self.send(&Frame::Admit { r, grant })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Nonce;
    use forseti::{Grant, Priority};

    /// An attempt of job JOB at input key KEY: started on instance 0 of the test spec's family, or only admitted.
    fn live(job: &str, key: &str, started: bool) -> Live {
        let spec = super::super::tests_spec();
        let slot = SlotFamily::of(&spec).instance_id(0);
        Live::new(
            PathBuf::from(format!("/r/jobs/{job}.1")),
            Meta {
                hub_id: "hubA".into(),
                r: JobRef {
                    job: job.into(),
                    attempt: 1,
                    nonce: Nonce([1; 16]),
                },
                spec,
                priority: Priority::P3,
                grant: Grant {
                    cores: 1,
                    mem_cap_mib: 256,
                    reserve_mib: 128,
                },
                jobs: 1,
                probe: false,
                hold: Default::default(),
                expected: None,
                bundle: "v1".into(),
                unit: None,
                record: forseti::attempt::Attempt::restored("j", 1, 0, 0, started.then_some(0)),
                input_key: key.into(),
                slot: started.then_some(slot),
                pool_base_mib: None,
                no_trace: None,
            },
        )
    }

    // [D] pure: an attempt that has its result holds nothing and reads no slot: a launched one is collecting (and was
    // launched), one that never launched is collecting too, and was not
    #[test]
    fn an_ended_attempt_holds_nothing() {
        use forseti::attempt::{Cause, Event, Phase};
        let family = SlotFamily::of(&live("j0", "k0", true).meta.spec).id();
        let end = |l: &mut Live| {
            l.meta
                .record
                .step(Event::Ended {
                    at: 20,
                    cause: Cause::Finished,
                })
                .unwrap();
        };
        let mut launched = live("j1", "k1", true);
        assert!(
            slot_reader(&launched, &family).is_some(),
            "it reads its slot"
        );
        end(&mut launched);
        assert!(launched.meta.record.ended());
        assert!(matches!(
            launched.meta.record.phase,
            Phase::Collecting {
                launched: Some(0),
                ..
            }
        ));
        assert_eq!(forseti::attempt::held_mib([&launched.meta.record]), 0);
        assert!(
            slot_reader(&launched, &family).is_none(),
            "an ended attempt reads no slot"
        );
        let mut waiting = live("j2", "k2", false);
        end(&mut waiting);
        assert!(matches!(
            waiting.meta.record.phase,
            Phase::Collecting { launched: None, .. }
        ));
        assert!(waiting.meta.started().is_none());
    }

    // [D] pure (the switch's proof 10: "every slot of its family is in use by jobs at other inputs" ended an attempt): two
    // offers at other inputs that arrive before either has started both read the family's one slot. The second waits at
    // its offer, as a queue wait with the first as its holder.
    #[test]
    fn an_admitted_attempt_that_has_not_started_holds_its_place_in_the_slot_family() {
        let first = live("j1", "k1", false);
        let family = SlotFamily::of(&first.meta.spec).id();
        let held = [slot_reader(&first, &family)];
        let holders: Vec<(&str, &str)> = held
            .iter()
            .flatten()
            .map(|(j, k)| (j.as_str(), k.as_str()))
            .collect();
        assert_eq!(
            slot::wait_for(&holders, "k2", 1),
            Some("j1"),
            "an admitted attempt holds no place: {held:?}"
        );
        assert_eq!(
            slot::wait_for(&holders, "k1", 1),
            None,
            "the same inputs share"
        );
        // once it has ended, the place is free again
        let mut ended = live("j1", "k1", false);
        ended
            .meta
            .record
            .step(forseti::attempt::Event::Cancel { at: 20 })
            .unwrap();
        assert_eq!(
            slot_reader(&ended, &family),
            None,
            "an ended one holds none"
        );
    }

    // [D] pure: a started attempt holds its place as before; a writer (it reads its own copy), a job with no input key
    // (it syncs nothing) and an attempt of another family hold none
    #[test]
    fn only_attempts_that_read_a_slot_of_the_family_hold_a_place() {
        let started = live("j1", "k1", true);
        let family = SlotFamily::of(&started.meta.spec).id();
        assert_eq!(
            slot_reader(&started, &family),
            Some(("j1".into(), "k1".into()))
        );
        let mut writer = live("j2", "k2", false);
        writer.meta.spec.writes_tree = true;
        assert_eq!(slot_reader(&writer, &family), None);
        assert_eq!(slot_reader(&live("j3", "", false), &family), None);
        assert_eq!(slot_reader(&started, &"0".repeat(32)), None);
    }
}
