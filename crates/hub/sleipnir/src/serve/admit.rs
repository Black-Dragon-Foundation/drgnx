//! Admission on the runner: an `offer` is judged by the machine's own checks (`forseti::admit::machine_checks`) against
//! the machine as it is now, and its memory by the one room formula on the controller's `state` frame
//! ([`forseti::control::admit_room`]), so the admission and the frame the hub reads never disagree. Another program on
//! the machine counts only through the lower `MemAvailable` in that frame: no file is shared between schedulers.

use super::platform::Platform;
use forseti::control::StateFrame;
use forseti::{Grant, Job, JobId, JobSpec, JobState, Limits, Priority, RunningJob, WaitReason};

/// Why an offer is refused: the text for the hub's log, and `forseti`'s reason when it gave one.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub why: String,
    pub reason: Option<WaitReason>,
}

impl Refused {
    fn wait(reason: WaitReason) -> Refused {
        Refused {
            why: format!("{reason:?}"),
            reason: Some(reason),
        }
    }

    pub fn because(why: impl Into<String>) -> Refused {
        Refused {
            why: why.into(),
            reason: None,
        }
    }
}

/// What is offered.
pub struct Offer<'a> {
    pub id: &'a str,
    pub attempt: u32,
    pub spec: &'a JobSpec,
    pub priority: Priority,
    /// The machine's timing island and the timing job on it (`serve --island`); none: no timing lane.
    pub island: Option<forseti::Island>,
    /// The running jobs' declared disk need they have not used yet, GiB: admission counts it as taken (§4.8).
    pub disk_unused_gib: u64,
    /// The key's estimate the hub sent (all none: a key with no history).
    pub est: forseti::estimate::KeyEstimate,
    /// The guard of the job's slice, MiB: the machine's ceiling less the runaway margin ([`super::work::Ctx::guard_mib`]).
    pub guard_mib: u64,
}

/// What an admitted offer holds: the grant and the `{jobs}` the job runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Admitted {
    pub grant: Grant,
    pub jobs: u32,
}

/// The machine as an admission or a grow reads it: the caller's blocking token (the platform's reads are files and
/// processes), the PROBE that reads it, the LIMITS, the controller's last `state` FRAME, its running jobs OURS, and
/// NOW. A function at the argument limit carries the token in its context.
pub struct Here<'a> {
    pub b: &'a saman::Blocking,
    pub probe: &'a dyn Platform,
    pub limits: &'a Limits,
    pub frame: &'a StateFrame,
    pub ours: &'a [RunningJob],
    pub now: u64,
}

/// Admits OFFER on the machine HERE: the machine's own checks on the machine as it reads now, the room by the one
/// formula on the controller's frame ([`forseti::control::admit_room`]), then the grant.
pub fn admit(here: &Here<'_>, offer: &Offer) -> Result<Admitted, Refused> {
    let Here {
        b,
        probe,
        limits,
        frame,
        ours,
        now,
    } = *here;
    let mut m = probe
        .machine(b, now, limits)
        .map_err(|e| Refused::because(format!("the machine can't be read: {e}")))?;
    m.running = ours.to_vec();
    m.island = offer.island.clone();
    m.disk_unused_gib = offer.disk_unused_gib;
    let job = Job {
        id: JobId(offer.id.to_string()),
        spec: offer.spec.clone(),
        own: offer.priority,
        submitted: now,
        state: JobState::Queued,
        attempt: offer.attempt,
        evicted_once: false,
        disturbed: false,
        blocked_caller: false,
    };
    // the machine's own checks (pressure is the controller's), the room by the frame's one formula, then the grant
    forseti::admit::machine_checks(&job, &m, limits).map_err(Refused::wait)?;
    // a health check's canary (`true`, at most 256 MiB, a minute) proves that the runner runs a job: it passes the room,
    // which a loaded machine holds for long (the runner faults of 2026-12-20: every canary was turned down under load, so
    // the check could never tell); the machine's own checks (the battery, the disk) still hold it
    if offer.spec.kind != forseti::Kind::Canary {
        forseti::control::admit_room(&offer.est, offer.spec.mem_mib.min, frame)
            .map_err(Refused::wait)?;
    }
    let est_mib =
        forseti::grant::reserve_mib(&offer.est, offer.spec.mem_mib.min, frame.pause_swap_mib);
    let (grant, jobs) =
        forseti::grant::grant_for(offer.spec, est_mib, offer.guard_mib, limits.cores_usable);
    Ok(Admitted { grant, jobs })
}
