//! The cleanup `serve` runs when it starts, at every hello, at every attempt's end and at the hub's drop (never on a
//! timer: each leak has an event). It removes only what is this hub's:
//! containers with both its prefix and its `drgnx.runner=<hub id>` label whose attempt has ended or whose slice is
//! gone, its own units that no longer run, and the slices of its attempts that it read as ended (systemd keeps an
//! empty slice up until it is stopped), and the runner's own layer mounts under the folders of those attempts. Each
//! attempt's slice, containers and cgroups carry its run id (`<job>_<n>`), so they are never shared by two attempts of
//! a job. It stops only what it saw ended, never an attempt whose folder it did not read, and never what the serve's
//! live map holds ([`Owner::held`]). Anything of another hub, another prefix or another scheduler stays, whatever it
//! looks like. Job folders and runner bundles are the disk engine's (runner disk spec §12): they are register items
//! ([`register_bundles`]; a job folder's hold is [`super::disk::job_folder_holds`]) and go by the disk plan.

use super::attempts::Found;
use jord::linux::run;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A unit as `systemctl --user list-units` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub active: bool,
}

/// What the cleanup reads.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    /// `podman ps -a --format json` of the containers labelled with this hub (`jobs::sweep::leftovers` reads it).
    pub containers: serde_json::Value,
    pub units: Vec<Unit>,
    /// Every attempt folder under the root, of any hub.
    pub folders: Vec<Found>,
    /// The run ids whose attempt slice is up (`<root>-work-<id>.slice` active); none: the slices couldn't be listed.
    pub slices: Option<HashSet<String>>,
    /// The run ids whose timing slice (`<root>-timing-<id>.slice`) is up.
    pub timing: HashSet<String>,
    /// The failed `libpod-conmon-<id>.scope` units under one of our job slices.
    pub scopes: Vec<Scope>,
    /// The cgroup folders that exist under each job slice of ours, up or not.
    pub cgroups: Vec<SliceTree>,
    /// The runner's own layer mounts ([`jord::linux::ownmount`]) that podman's mount namespace holds, by mount point.
    pub mounts: Vec<PathBuf>,
}

/// A failed `libpod-conmon-<id>.scope` unit: podman made it for a container; it keeps its slice loaded until it is reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    /// The `Slice` property of the unit.
    pub slice: String,
    /// `podman container exists <id>` said no (any other answer: the container may exist).
    pub container_gone: bool,
}

/// The cgroup folders under one job slice (work or timing) of ours: podman makes them, systemd does not remove them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceTree {
    /// The run id of the slice's attempt.
    pub job: String,
    /// Deepest first, the slice's own folder last.
    pub dirs: Vec<PathBuf>,
}

/// A `bin/<name>` folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub name: String,
    /// A running process's executable is in it.
    pub in_use: bool,
    /// When it was put there.
    pub mtime: SystemTime,
}

/// What the cleanup removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remove {
    Container(String),
    /// A unit that ended but is still loaded (failed): reset so it unloads.
    Unit(String),
    /// The job slice (its unit name) of an attempt of ours that ended: no job runs in it, but systemd keeps it up.
    Slice(String),
    /// A failed conmon scope of a container that is gone: reset so it unloads (and lets its slice unload).
    Scope(String),
    /// An empty cgroup folder under a job slice of an ended job: `rmdir` (the kernel refuses one that holds a process).
    Cgroup(PathBuf),
    /// The runner's own layer mount (its mount point) of an attempt of ours that ended: unmounted.
    Mount(PathBuf),
}

/// The machine as the cleanup reads and changes it: systemd, podman and the cgroup tree. The real one is
/// `SystemHost`; tests use a fake world.
pub trait Host {
    /// Everything the plan needs, read fresh.
    fn seen(&self, b: &saman::Blocking, owner: &Owner) -> Seen;
    /// One removal of PLAN.
    fn remove(&self, b: &saman::Blocking, r: &Remove) -> villa::Result<()>;
}

/// One cleanup pass of OWNER on HOST: read, plan, remove; and once more when a slice was stopped (its cgroups can go only
/// after it is down). What can't be removed is reported on stderr and left; the next trigger tries again.
pub fn pass(b: &saman::Blocking, host: &dyn Host, owner: &Owner) {
    for round in 0..2 {
        let plan = plan(owner, &host.seen(b, owner));
        for r in &plan {
            if let Err(e) = host.remove(b, r) {
                annall::eline!("sleipnir serve: cleanup {r:?}: {e}");
            }
        }
        // a stopped slice leaves its cgroups for the next read; with no slice stopped, there is nothing more to read
        if round == 1 || !plan.iter().any(|r| matches!(r, Remove::Slice(_))) {
            return;
        }
    }
}

/// Who is cleaning: the hub and its container prefix.
pub struct Owner<'a> {
    pub hub_id: &'a str,
    pub prefix: &'a str,
    /// The run ids ([`hofr::JobRef::run_id`]) of the attempts the serve's live map holds: the owner of whether
    /// an attempt is alive. Nothing of theirs is stopped or removed, whatever the pass reads.
    pub held: &'a [String],
}

/// An [`Owner`] that owns its words, for a pass on a thread of its own.
#[derive(Clone, Debug)]
pub struct OwnerBuf {
    pub hub_id: String,
    pub prefix: String,
    pub held: Vec<String>,
}

impl OwnerBuf {
    pub fn of(o: &Owner) -> OwnerBuf {
        OwnerBuf {
            hub_id: o.hub_id.into(),
            prefix: o.prefix.into(),
            held: o.held.to_vec(),
        }
    }

    pub fn owner(&self) -> Owner<'_> {
        Owner {
            hub_id: &self.hub_id,
            prefix: &self.prefix,
            held: &self.held,
        }
    }
}

/// The removals for OWNER over SEEN, in a fixed order: containers, units, folders, bundles.
pub fn plan(owner: &Owner, seen: &Seen) -> Vec<Remove> {
    let ours = |f: &&Found| f.meta.hub_id == owner.hub_id;
    // An attempt owns its job's slice and containers in every state but an ended one: its result is written, or its unit
    // is named in its record and gone. A starting attempt (its folder and slice exist, its record names no unit yet or its
    // unit has just started) is not `Running` for the scan, and is not ended: a cleanup that another job's end runs must
    // never stop it (install proof of 2026-12-15: two jobs lost their units 40 ms after their start).
    // The record's phase says it (batch 6 part 2): an attempt holds while its phase counts (admitted, started, held,
    // cancelling); a kept or closed one is ended, whatever the files and the units say.
    //
    // Every name is an attempt's run id (`<job>_<n>`, [`hofr::JobRef::run_id`]): its slice, its containers and
    // its cgroups are its own, never shared with another attempt of the job. Two rules (gate c47-all2, 2026-12-21: the
    // reads of one pass are seconds apart, so a pass can see a slice whose folder it did not see):
    // - stop only what was seen ended: a slice goes only when its attempt's folder was read and is ended;
    // - what the serve's live map holds ([`Owner::held`]) is never stopped, whatever the reads say.
    let alive = |f: &&Found| f.meta.record.counts();
    let held = |id: &str| owner.held.iter().any(|h| h == id);
    let pfx = format!("{}-", owner.prefix);
    let mut out = vec![];
    // the slice of run id ID is up (work or timing); `None`: the slices couldn't be listed
    let slice_up = |id: &str| {
        seen.slices
            .as_ref()
            .map(|s| s.contains(id) || seen.timing.contains(id))
    };
    // a container (the job's, or its sidecar) is the attempt's while its unit runs: the shared sweep picks those of our
    // label whose attempt isn't running, the job's containers before the sidecars (S11), and only names of our prefix
    // go. The owner of a container is the record of its attempt, from before the container is made: it is read here, and no
    // age or order of times decides. An attempt keeps its containers while the live map holds it; while its folder of ours,
    // read, is alive and names no unit yet (the listing of its units makes a container before its slice is up); while that folder is alive and its
    // slice is up (a slice that is gone has no unit left to own them: orphans, design §5.7); and, with no folder of ours
    // read, while its slice is up or the slices couldn't be listed. The containers were read before the slices, so a
    // slice that is down was down after the container was seen.
    let keep: std::collections::HashSet<String> = seen
        .containers
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["Labels"]["drgnx.job"].as_str())
        .filter(|id| {
            let read: Vec<&Found> = seen
                .folders
                .iter()
                .filter(ours)
                .filter(|f| f.meta.r.run_id() == *id)
                .collect();
            let starting = read.iter().any(|f| alive(f) && f.meta.unit.is_none());
            held(id)
                || starting
                || ((read.is_empty() || read.iter().any(alive)) && slice_up(id) != Some(false))
        })
        .map(str::to_string)
        .collect();
    let left = crate::jobs::sweep::leftovers(
        &seen.containers,
        None,
        ("drgnx.runner", owner.hub_id),
        &keep,
    );
    for name in left.jobs.into_iter().chain(left.sidecars) {
        if name.starts_with(&pfx) {
            out.push(Remove::Container(name));
        }
    }
    // a unit is ours only when one of our folders names it
    for u in &seen.units {
        let named = seen
            .folders
            .iter()
            .filter(ours)
            .any(|f| f.meta.unit.as_deref() == Some(u.name.as_str()));
        if named && !u.active && u.name.starts_with(&pfx) {
            out.push(Remove::Unit(u.name.clone()));
        }
    }
    // the attempt's unit (`<prefix>-<job>-<n>`) that runs keeps its slice and its cgroups, whatever the folders say
    let unit_up = |id: &str| {
        let Some((job, n)) = hofr::run_id_parts(id) else {
            return false;
        };
        let unit = format!("{pfx}{job}-{n}");
        seen.units.iter().any(|u| {
            u.active
                && u.name
                    .strip_prefix(&unit)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
    };
    // a held attempt, or one of any hub that is not ended, holds its slice, cgroups and scopes
    let run_alive = |id: &str| {
        held(id)
            || seen
                .folders
                .iter()
                .any(|f| f.meta.r.run_id() == id && alive(&f))
    };
    // a failed conmon scope (podman's; systemd keeps it until reset) of a container that is gone, under a slice of ours
    // whose attempt nothing holds: reset, so that the dead slice unloads
    for s in &seen.scopes {
        if s.container_gone && slice_job(&s.slice).is_some_and(|id| !run_alive(id)) {
            out.push(Remove::Scope(s.name.clone()));
        }
    }
    // an attempt's slice (work or timing) that is up while its folder of ours, read, says it ended (serve frame loop
    // design, 7a): systemd keeps an empty slice up until it is stopped. A slice whose folder was not read stays.
    let work: Vec<&String> = seen.slices.iter().flatten().collect();
    let timing: Vec<&String> = seen.timing.iter().collect();
    for (kind, ids) in [("work", work), ("timing", timing)] {
        let mut ended: Vec<&str> = ids
            .into_iter()
            .map(String::as_str)
            .filter(|id| {
                seen.folders
                    .iter()
                    .any(|f| f.meta.r.run_id() == *id && ours(&f))
                    && !run_alive(id)
                    && !unit_up(id)
            })
            .collect();
        ended.sort_unstable();
        for id in ended {
            out.push(Remove::Slice(format!(
                "{}-{kind}-{id}.slice",
                crate::serve::SLICE_ROOT
            )));
        }
    }
    // the cgroup folders under the slice of an attempt whose slice is down and that nothing holds: podman made them and
    // systemd does not remove them (`rmdir` fails on one in use). Not decided while the slices could not be listed.
    if let Some(up) = &seen.slices {
        for t in &seen.cgroups {
            if !up.contains(&t.job)
                && !seen.timing.contains(&t.job)
                && !run_alive(&t.job)
                && !unit_up(&t.job)
            {
                out.extend(t.dirs.iter().cloned().map(Remove::Cgroup));
            }
        }
    }
    // the runner's own layer mounts under the folder of an attempt of ours that it read as ended (its job-exec died
    // before its unmount): unmounted. A mount under no folder it read is not decided here (a pool layer's: the folder's
    // record decides, at its release and at a restart)
    for m in &seen.mounts {
        let ended = seen.folders.iter().filter(ours).any(|f| {
            m.starts_with(&f.dir) && !run_alive(&f.meta.r.run_id()) && !unit_up(&f.meta.r.run_id())
        });
        if ended {
            out.push(Remove::Mount(m.clone()));
        }
    }
    // job folders and bundles are the disk engine's (runner disk spec §12): items in the register, removed by value
    out
}

/// The runner's own layer mounts ([`jord::linux::ownmount`]) under the runner folder ROOT in MOUNTINFO (podman's mount
/// namespace's `/proc/self/mountinfo`): each mount point (the fifth field) that is a work folder's `.mnt`.
pub fn own_mount_points(mountinfo: &str, root: &Path) -> Vec<PathBuf> {
    mountinfo
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(PathBuf::from)
        .filter(|p| p.starts_with(root) && p.extension().is_some_and(|e| e == "mnt"))
        .collect()
}

/// The run id in the name of an attempt's slice of ours (`<root>-work-<id>.slice` or `<root>-timing-<id>.slice`).
fn slice_job(slice: &str) -> Option<&str> {
    let rest = slice
        .strip_prefix(crate::serve::SLICE_ROOT)?
        .strip_prefix('-')?;
    let id = rest
        .strip_prefix("work-")
        .or_else(|| rest.strip_prefix("timing-"))?;
    id.strip_suffix(".slice")
}

/// The containers podman lists with our prefix and HUB's label, whatever their state, as `podman ps -a --format json`.
pub fn containers(b: &saman::Blocking, prefix: &str, hub: &str) -> serde_json::Value {
    let out = run::limited(
        b,
        Path::new("podman"),
        &[
            "ps",
            "-a",
            "--filter",
            &format!("name=^{prefix}-"),
            "--filter",
            &format!("label=drgnx.runner={hub}"),
            "--format",
            "json",
        ],
        &[],
        run::SYSTEMCTL_LIMIT,
    );
    let out = match out {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            annall::eline!(
                "sleipnir serve: podman ps: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return serde_json::Value::Null;
        }
        Err(e) => {
            annall::eline!("sleipnir serve: podman ps: {e}");
            return serde_json::Value::Null;
        }
    };
    serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
}

/// The run ids of ROOT's active attempt slices of KIND (`work` or `timing`) in LIST (`systemctl list-units --plain
/// --no-legend` lines).
pub fn live_slices(root: &str, kind: &str, list: &str) -> HashSet<String> {
    let pfx = format!("{root}-{kind}-");
    jord::linux::unit::parse_list(list)
        .into_iter()
        .filter(|u| u.active == "active")
        .filter_map(|u| {
            Some(
                u.unit
                    .strip_prefix(&pfx)?
                    .strip_suffix(".slice")?
                    .to_string(),
            )
        })
        .collect()
}

/// ROOT's run ids whose attempt slice of KIND (`work` or `timing`) is up, from systemd; none when it can't be asked (then no
/// container goes for lack of its slice).
pub fn slices(b: &saman::Blocking, root: &str, kind: &str) -> Option<HashSet<String>> {
    let out = run::systemctl(
        b,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--full",
            "--type=slice",
            &format!("{root}-{kind}-*"),
        ],
    )
    .ok()
    .filter(|o| o.status.success())?;
    Some(live_slices(
        root,
        kind,
        &String::from_utf8_lossy(&out.stdout),
    ))
}

/// Our prefix's units, loaded or not.
pub fn units(b: &saman::Blocking, prefix: &str) -> Vec<Unit> {
    jord::linux::unit::list(b, &format!("{prefix}-"))
        .into_iter()
        .map(|u| Unit {
            active: matches!(u.active.as_str(), "active" | "activating" | "reloading"),
            name: u.unit,
        })
        .collect()
}

/// The folders under `<root>/bin`, each with whether a running process's executable is in it.
pub fn bundles(b2: &saman::Blocking, root: &Path) -> Vec<Bundle> {
    let bin = root.join("bin");
    let Ok(rd) = eitri::fs::read_dir(b2, &bin) else {
        return vec![];
    };
    let exes: Vec<PathBuf> = eitri::fs::read_dir(b2, "/proc")
        .map(|d| {
            d.flatten()
                .filter_map(|e| eitri::fs::read_link(b2, e.path().join("exe")).ok())
                .collect()
        })
        .unwrap_or_default();
    let mut out: Vec<Bundle> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let dir = bin.join(&name);
            Bundle {
                in_use: exes.iter().any(|x| x.starts_with(&dir)),
                mtime: e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH),
                name,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Each bundle of BUNDLES in REG's register, kind `version` (`version:<name>`, at `bin/<name>`), made at its mtime: the
/// disk engine removes the older ones ([`forseti::disk::plan::versions_to_drop`]).
pub fn register_bundles(
    b2: &saman::Blocking,
    reg: &mut crate::sync::register::Register,
    bundles: &[Bundle],
) -> villa::Result<()> {
    for b in bundles {
        let at = b
            .mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let item = forseti::disk::DiskItem {
            id: format!("version:{}", b.name),
            kind: forseti::disk::ItemKind::Version,
            owner: String::new(),
            machine: String::new(),
            bytes: 0,
            last_used: at,
            created: at,
            name: Some("bundle".into()),
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: forseti::JobTrust::Private,
        };
        reg.add(b2, item, &Path::new("bin").join(&b.name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::attempts::Meta;
    use forseti::{Grant, Priority};
    use hofr::{AttemptState, JobRef, Nonce};

    /// The record an attempt shows for its scan STATE: an ended one (its result written, or its unit named and gone) is
    /// kept for the hub, a collected one is closed, the others hold their memory.
    fn folder(hub: &str, job: &str, state: AttemptState, collected: bool, age_s: u64) -> Found {
        use forseti::attempt::{Cause, Phase, Release};
        let mut record = forseti::attempt::Attempt::restored("j", 1, 0, 0, Some(0));
        record.phase = match (state, collected) {
            (_, true) => Phase::Closed {
                why: Release::Collected,
            },
            (AttemptState::Finished | AttemptState::Lost, false) => Phase::Kept {
                cause: Cause::Finished,
            },
            _ => record.phase,
        };
        Found {
            frozen: None,
            control: Default::default(),
            dir: PathBuf::from(format!("/r/jobs/{hub}-{job}.1")),
            meta: Meta {
                hub_id: hub.into(),
                r: JobRef {
                    job: job.into(),
                    attempt: 1,
                    nonce: Nonce([1; 16]),
                },
                spec: crate::serve::tests_spec(),
                priority: Priority::P3,
                grant: Grant {
                    cores: 1,
                    mem_cap_mib: 256,
                    reserve_mib: 128,
                },
                jobs: 1,
                expected: None,
                est: Default::default(),
                bundle: "v1".into(),
                unit: Some(format!("run-{job}-1")),
                record,
                input_key: String::new(),
                slot: None,
                no_trace: None,
                test_job: false,
            },
            state,
            log_len: 0,
            age_s,
        }
    }

    /// F with no unit named: a lost one is then a starting one (admitted), the others are as they were.
    fn unnamed(mut f: Found) -> Found {
        f.meta.unit = None;
        if f.state == AttemptState::Lost {
            f.meta.record.phase = forseti::attempt::Phase::Admitted { at: 0 };
        }
        f
    }

    /// [D] (batch 6 part 2) The record's phase says whether an attempt holds its job's slice, not the folder's files or
    /// the unit's state: a kept one frees it though no result was read, a started one keeps it though its unit was not
    /// seen.
    #[test]
    fn the_phase_of_the_record_says_whether_an_attempt_is_alive_for_the_cleanup() {
        let mut kept = folder("hubA", "k1", AttemptState::Running, false, 10);
        kept.meta.record.phase = forseti::attempt::Phase::Kept {
            cause: forseti::attempt::Cause::Failed,
        };
        let mut closed = folder("hubA", "c1", AttemptState::Running, false, 10);
        closed.meta.record.phase = forseti::attempt::Phase::Closed {
            why: forseti::attempt::Release::HubDropped,
        };
        let started = folder("hubA", "s1", AttemptState::Lost, false, 10);
        let mut started = unnamed(started);
        started.meta.record.phase = forseti::attempt::Phase::Started { at: 0 };
        let seen = Seen {
            folders: vec![kept, closed, started],
            slices: Some(HashSet::from(["k1_1".into(), "c1_1".into(), "s1_1".into()])),
            ..Seen::default()
        };
        let p = plan(&A, &seen);
        let slice = |j: &str| Remove::Slice(format!("drgnx-runner-work-{j}_1.slice"));
        assert!(p.contains(&slice("k1")), "a kept attempt is ended: {p:?}");
        assert!(p.contains(&slice("c1")), "a closed attempt is ended: {p:?}");
        assert!(
            !p.contains(&slice("s1")),
            "a started attempt holds its slice: {p:?}"
        );
    }

    /// [D] job-exec was killed and its unit is gone, while the job's container still runs in the attempt's slice. No time
    /// limit of systemd ends that container: the attempt's end does. `serve` wrote its record, and the cleanup of that end
    /// takes the container, its sidecar and the slice with all that is in it.
    #[test]
    fn the_container_of_a_job_exec_that_was_killed_goes_with_the_attempts_end() {
        let seen = |state| Seen {
            containers: serde_json::json!([
                ctr("run-k1_1", Some("hubA")),
                ctr("run-px-k1_1", Some("hubA")),
            ]),
            folders: vec![folder("hubA", "k1", state, false, 10)],
            slices: Some(HashSet::from(["k1_1".into()])),
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen(AttemptState::Finished)),
            vec![
                Remove::Container("run-k1_1".into()),
                Remove::Container("run-px-k1_1".into()),
                Remove::Slice("drgnx-runner-work-k1_1.slice".into()),
            ]
        );
        assert_eq!(plan(&A, &seen(AttemptState::Running)), vec![], "it runs");
    }

    fn bundle(name: &str, in_use: bool, at_s: u64) -> Bundle {
        Bundle {
            name: name.into(),
            in_use,
            mtime: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at_s),
        }
    }

    /// A container as `podman ps --format json` lists it: HUB's `drgnx.runner` label and the job id its name ends
    /// with as `drgnx.job`.
    fn ctr(name: &str, hub: Option<&str>) -> serde_json::Value {
        let job = name.rsplit('-').next().unwrap_or("");
        match hub {
            Some(h) => {
                serde_json::json!({"Names": [name], "Labels": {"drgnx.runner": h, "drgnx.job": job}})
            }
            None => serde_json::json!({"Names": [name], "Labels": {}}),
        }
    }

    /// [D] Only what carries this hub's id and prefix goes: another hub's ended container, its collected and old
    /// folders, its failed unit, a container of ours with another label or none, and one of another prefix all
    /// stay; a running attempt keeps its container, folder and bundle.
    #[test]
    fn cleanup_matches_prefix_and_label_only() {
        let seen = Seen {
            containers: serde_json::json!([
                ctr("run-a1_1", Some("hubA")),    // A's, running
                ctr("run-a2_1", Some("hubA")),    // A's, ended
                ctr("run-b1_1", Some("hubB")),    // B's, ended
                ctr("run-x9_1", None),            // our prefix, no label
                ctr("run-a3_1", Some("hubB")),    // our prefix and an A job's name, B's label
                ctr("other-a2_1", Some("hubA")),  // another prefix
                ctr("run-px-a2_1", Some("hubA")), // A's ended job's sidecar
                ctr("run-px-a1_1", Some("hubA")), // A's running job's sidecar
            ]),
            units: vec![
                Unit {
                    name: "run-a2-1".into(),
                    active: false,
                },
                Unit {
                    name: "run-b1-1".into(),
                    active: false,
                },
                Unit {
                    name: "run-a1-1".into(),
                    active: true,
                },
                Unit {
                    name: "run-zz-1".into(),
                    active: false,
                },
            ],
            folders: vec![
                folder("hubA", "a1", AttemptState::Running, false, 90_000),
                folder("hubA", "a2", AttemptState::Finished, true, 10),
                folder("hubA", "a4", AttemptState::Finished, false, 90_000),
                folder("hubA", "a5", AttemptState::Lost, false, 10),
                folder("hubB", "b1", AttemptState::Finished, true, 90_000),
                folder("hubB", "b2", AttemptState::Lost, false, 90_000),
            ],
            slices: None,
            ..Seen::default()
        };
        let owner = A;
        assert_eq!(
            plan(&owner, &seen),
            vec![
                Remove::Container("run-a2_1".into()),
                Remove::Container("run-px-a2_1".into()),
                Remove::Unit("run-a2-1".into()),
            ]
        );
        // hub B, same prefix and root: only B's. B's label on an attempt with no folder of B's read (`run-a3_1`): not
        // seen ended, so it stays while the slices aren't listed
        let b = Owner {
            hub_id: "hubB",
            ..A
        };
        assert_eq!(
            plan(&b, &seen),
            vec![
                Remove::Container("run-b1_1".into()),
                Remove::Unit("run-b1-1".into()),
            ]
        );
        // another prefix of the same hub sees none of these containers or units
        let other = Owner { prefix: "flt", ..A };
        assert_eq!(plan(&other, &seen), vec![]);
    }

    // [D] pure (runner disk spec §12): job folders and bundles are the disk engine's now: the cleanup removes neither,
    // however old or collected (containers and units stay its; `Remove` has no folder or bundle)
    #[test]
    fn cleanup_no_longer_removes_job_folders_or_bundles() {
        let seen = Seen {
            folders: vec![
                folder("hubA", "a2", AttemptState::Finished, true, 10),
                folder("hubA", "a4", AttemptState::Finished, false, 9 * 86_400),
            ],
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
    }

    // [D] pure (spec §12): an uncollected job folder is a queued job's pin until `keep-uncollected` (3 days); then only
    // its kind's rules hold it; a collected one goes by `keep`; a running one is active
    #[test]
    fn an_uncollected_job_folder_stays_until_keep_uncollected() {
        let keep = 3 * 86_400;
        let folders = [
            folder("hubA", "a1", AttemptState::Running, false, 9 * 86_400),
            folder("hubA", "a2", AttemptState::Finished, false, 2 * 86_400),
            folder("hubA", "a3", AttemptState::Finished, false, 4 * 86_400),
            folder("hubA", "a4", AttemptState::Finished, true, 10),
        ];
        let (active, queued) =
            crate::serve::disk::job_folder_holds(Path::new("/r"), &folders, keep);
        assert_eq!(active.into_iter().collect::<Vec<_>>(), ["jobs/hubA-a1.1"]);
        assert_eq!(queued.into_iter().collect::<Vec<_>>(), ["jobs/hubA-a2.1"]);
    }

    // [D] pure (audit item 8): a kept result the hub's list stops naming closes as dropped (`Attempt::step`, the step
    // `serve`'s `named` gives it at every list); the disk engine's pin of an uncollected folder then ends at once, and the
    // folder goes by its kind's `keep` like a collected one, never held for `keep-uncollected`
    #[test]
    fn a_kept_result_the_hub_dropped_is_no_pin_for_the_disk_engine() {
        let mut f = folder("hubA", "d1", AttemptState::Finished, false, 10);
        let holds = |f: &Found| {
            let (_, queued) = crate::serve::disk::job_folder_holds(
                Path::new("/r"),
                std::slice::from_ref(f),
                3 * 86_400,
            );
            queued.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(holds(&f), ["jobs/hubA-d1.1"], "kept: a queued job's pin");
        let list = |named| forseti::attempt::Event::Named {
            named,
            now: 50,
            grace_s: 60,
        };
        f.meta.record.step(list(true)).unwrap();
        assert_eq!(
            holds(&f),
            ["jobs/hubA-d1.1"],
            "named by the hub: still pinned"
        );
        f.meta.record.step(list(false)).unwrap();
        assert!(f.collected(), "closed: the folder may go");
        assert!(f.settled_with_hub(), "the hub has nothing to hear of it");
        assert!(holds(&f).is_empty(), "no pin for the disk engine");
    }

    // [D] pure (spec §12, two hubs on one root as in `cleanup_matches_prefix_and_label_only`): the disk is the runner's,
    // so another hub's uncollected folder is held the same way, read from its own attempt record; its collected one is not
    #[test]
    fn another_hubs_uncollected_folder_stays() {
        let folders = [
            folder("hubB", "b1", AttemptState::Finished, true, 10),
            folder("hubB", "b2", AttemptState::Lost, false, 10),
        ];
        let (active, queued) =
            crate::serve::disk::job_folder_holds(Path::new("/r"), &folders, 3 * 86_400);
        assert!(active.is_empty());
        assert_eq!(queued.into_iter().collect::<Vec<_>>(), ["jobs/hubB-b2.1"]);
    }

    // [D] pure (spec §12, kind `version`): the bundle `serve` runs from, every newer one, one a process runs from and one a
    // running attempt started from stay; of the older ones the newest stays; the rest go, oldest first
    #[test]
    fn a_newer_bundle_and_a_held_bundle_stay() {
        let bundles = [
            bundle("v0", true, 0),
            bundle("v1", false, 1),
            bundle("v2", false, 2),
            bundle("v2b", false, 3),
            bundle("v3", false, 4),
            bundle("v5", false, 5),
            bundle("v6", false, 6),
        ];
        // a running attempt of another hub started from v1
        let mut running = folder("hubB", "b1", AttemptState::Running, false, 10);
        running.meta.bundle = "v1".into();
        let drop = crate::serve::disk::old_bundles("v5", &bundles, &[running], 1);
        assert_eq!(drop, ["v2", "v2b"]);
        assert!(crate::serve::disk::old_bundles("", &bundles, &[], 1).is_empty());
    }

    fn running_a1() -> Seen {
        Seen {
            containers: serde_json::json!([
                ctr("run-a1_1", Some("hubA")),
                ctr("run-px-a1_1", Some("hubA")),
            ]),
            folders: vec![folder("hubA", "a1", AttemptState::Running, false, 10)],
            ..Seen::default()
        }
    }

    const A: Owner = Owner {
        hub_id: "hubA",
        prefix: "run",
        held: &[],
    };

    /// The run id of attempt N of JOB.
    fn rid(job: &str, n: u32) -> String {
        JobRef {
            job: job.into(),
            attempt: n,
            nonce: Nonce([1; 16]),
        }
        .run_id()
    }

    /// F as attempt N of its job.
    fn nth(mut f: Found, n: u32) -> Found {
        f.meta.r.attempt = n;
        f.meta.unit = f.meta.unit.map(|_| format!("run-{}-{n}", f.meta.r.job));
        f
    }

    fn work_slice(id: &str) -> Remove {
        Remove::Slice(format!("drgnx-runner-work-{id}.slice"))
    }

    /// [D] (gate c47-all2 of 2026-12-21: attempt 1's end ran a cleanup whose reads were seconds apart; it listed the units
    /// before attempt 2's unit started and the job folders before attempt 2's folder was made, then the slices after
    /// attempt 2's slice was up, and stopped that slice with attempt 2 running in it) Each attempt has its own slice and
    /// container, and the cleanup stops only what it saw ended: never the slice or container of an attempt whose folder
    /// it did not see.
    #[test]
    fn a_snapshot_out_of_order_never_stops_an_attempt_it_did_not_see() {
        let seen = Seen {
            containers: serde_json::json!([ctr(&format!("run-{}", rid("x1", 2)), Some("hubA"))]),
            folders: vec![nth(
                folder("hubA", "x1", AttemptState::Finished, true, 1),
                1,
            )],
            slices: Some(HashSet::from([rid("x1", 1), rid("x1", 2)])),
            ..Seen::default()
        };
        let p = plan(&A, &seen);
        assert!(
            !p.contains(&work_slice(&rid("x1", 2))),
            "attempt 2's slice stays: {p:?}"
        );
        assert!(
            !p.contains(&Remove::Container(format!("run-{}", rid("x1", 2)))),
            "attempt 2's container stays: {p:?}"
        );
        assert!(
            p.contains(&work_slice(&rid("x1", 1))),
            "the slice of attempt 1, seen ended, goes: {p:?}"
        );
    }

    /// [D] The serve's live map owns whether an attempt is alive: what it holds keeps its slice, its container and its
    /// cgroups, whatever the folders read say.
    #[test]
    fn what_the_live_map_holds_is_never_stopped() {
        let held = [rid("x1", 1)];
        let owner = Owner { held: &held, ..A };
        let seen = Seen {
            containers: serde_json::json!([ctr(&format!("run-{}", rid("x1", 1)), Some("hubA"))]),
            folders: vec![nth(
                folder("hubA", "x1", AttemptState::Finished, true, 1),
                1,
            )],
            slices: Some(HashSet::from([rid("x1", 1)])),
            ..Seen::default()
        };
        assert_eq!(plan(&owner, &seen), vec![]);
        assert!(
            !plan(&A, &seen).is_empty(),
            "not held, the same reads stop it"
        );
    }

    /// [D] An attempt's run id is its job and its number with `_` between them: one systemd slice name (a `-` there
    /// would make it a child of a job slice) and one container name.
    #[test]
    fn a_run_id_names_one_attempt_as_a_flat_slice() {
        assert_eq!(rid("a3f", 2), "a3f_2");
        assert_eq!(
            jord::linux::slices::job_slice("drgnx-runner", &rid("a3f", 2))
                .ok()
                .as_deref(),
            Some("drgnx-runner-work-a3f_2.slice")
        );
        assert_eq!(
            jord::linux::slices::timing_job_slice("drgnx-runner", &rid("a3f", 2))
                .ok()
                .as_deref(),
            Some("drgnx-runner-timing-a3f_2.slice")
        );
        assert_eq!(slice_job("drgnx-runner-work-a3f_2.slice"), Some("a3f_2"));
    }

    /// [D] A labelled container of ours whose job's slice is gone is an orphan (its unit died, or it started outside
    /// any job) and goes, even while its folder still says running; with its slice up it stays; when the slices
    /// couldn't be listed nothing is removed for that reason.
    #[test]
    fn a_labelled_container_without_its_slice_is_removed() {
        let mut seen = running_a1();
        seen.slices = Some(HashSet::new());
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Container("run-a1_1".into()),
                Remove::Container("run-px-a1_1".into()),
            ]
        );
        seen.slices = Some(HashSet::from(["a1_1".to_string()]));
        assert_eq!(plan(&A, &seen), vec![]);
        seen.slices = None;
        assert_eq!(plan(&A, &seen), vec![]);
    }

    /// [D] (serve frame loop design, 7a: the desktop kept 16 empty job slices up) The job slice of a job of ours whose
    /// attempts all ended (finished or lost) is stopped, after the containers and units.
    #[test]
    fn the_cleanup_stops_an_empty_job_slice_of_an_ended_attempt() {
        let seen = Seen {
            folders: vec![
                folder("hubA", "a2", AttemptState::Finished, true, 10),
                folder("hubA", "a5", AttemptState::Lost, false, 10),
            ],
            slices: Some(HashSet::from(["a5_1".to_string(), "a2_1".to_string()])),
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Slice("drgnx-runner-work-a2_1.slice".into()),
                Remove::Slice("drgnx-runner-work-a5_1.slice".into()),
            ]
        );
    }

    /// [D] (fix/c53-volatile) The runner's own layer mount under the folder of an attempt of ours that ended (its
    /// job-exec died before its unmount) is unmounted; a running attempt's stays, and so does a mount under no attempt
    /// folder that the pass read (a pool layer's: its folder's record decides).
    #[test]
    fn the_cleanup_unmounts_the_own_mounts_of_an_ended_attempt() {
        let ended = folder("hubA", "a2", AttemptState::Finished, true, 10);
        let running = folder("hubA", "a1", AttemptState::Running, false, 10);
        let gone = ended.dir.join("stage.work.mnt");
        let seen = Seen {
            mounts: vec![
                gone.clone(),
                ended.dir.join("cow/deps/work.mnt"),
                ended.dir.join("ro/0.mnt"),
                running.dir.join("stage.work.mnt"),
                running.dir.join("ro/0.mnt"),
                PathBuf::from("/r/pool/p/o1/layers/l1/work.mnt"),
            ],
            folders: vec![ended.clone(), running],
            slices: Some(HashSet::new()),
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Mount(gone),
                Remove::Mount(ended.dir.join("cow/deps/work.mnt")),
                Remove::Mount(ended.dir.join("ro/0.mnt")),
            ]
        );
    }

    /// [D] pure: the own mounts are the `.mnt` mount points under the runner folder in podman's mountinfo; podman's own
    /// and the system's mounts are not.
    #[test]
    fn the_own_mounts_are_the_runners_mnt_points_in_podmans_mountinfo() {
        let info = "\
22 1 0:21 / / rw - btrfs /dev/x rw
90 22 0:50 / /r/jobs/a.1/tree.work.mnt rw - overlay overlay rw,lowerdir=/r/slots/k
91 22 0:51 / /r/pool/p/o1/layers/l1/work.mnt rw - overlay overlay rw
92 22 0:52 / /var/lib/containers/storage/overlay/x/merged rw - overlay overlay rw
93 22 0:53 / /r/pool/p/o1/layers/l2/lower rw - overlay overlay ro
94 22 0:54 / /r/jobs/a.1/ro/0.mnt ro - overlay overlay ro,lowerdir=/r/artifacts/k
";
        assert_eq!(
            own_mount_points(info, Path::new("/r")),
            [
                PathBuf::from("/r/jobs/a.1/tree.work.mnt"),
                PathBuf::from("/r/pool/p/o1/layers/l1/work.mnt"),
                PathBuf::from("/r/jobs/a.1/ro/0.mnt"),
            ]
        );
    }

    /// [D] (7a) An attempt's slice stays while it runs (an earlier attempt's end stops only that attempt's own slice),
    /// when its attempt is another hub's, and when no folder names its attempt.
    #[test]
    fn a_running_or_foreign_job_slice_stays() {
        let seen = Seen {
            folders: vec![
                nth(folder("hubA", "a1", AttemptState::Running, false, 10), 2),
                folder("hubA", "a1", AttemptState::Finished, true, 10),
                folder("hubB", "b1", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::from([
                "a1_1".to_string(),
                "a1_2".to_string(),
                "b1_1".to_string(),
                "zz_1".to_string(),
            ])),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![work_slice("a1_1")]);
    }

    /// [D] A container without our label is never touched, whatever its name and whether any slice is up: the user's
    /// own `nidhogg-build-x`, and one of our prefix with no label.
    #[test]
    fn an_unlabelled_container_is_never_touched() {
        let seen = Seen {
            containers: serde_json::json!([ctr("nidhogg-build-x", None), ctr("run-x_1", None)]),
            slices: Some(HashSet::new()),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
        let nidhogg = Owner {
            prefix: "nidhogg",
            ..A
        };
        assert_eq!(plan(&nidhogg, &seen), vec![]);
    }

    /// [D] The slice names systemd lists become the run ids whose slice is up: only `<root>-work-<id>.slice` units that
    /// are active.
    #[test]
    fn the_live_slices_come_from_the_unit_list() {
        let list = "drgnx-runner-work-a1_1.slice loaded active active a1\n\
                    drgnx-runner-work-b2_1.slice loaded inactive dead b2\n\
                    drgnx-runner-work.slice loaded active active work\n\
                    other-work-c3_1.slice loaded active active c3\n";
        assert_eq!(
            live_slices("drgnx-runner", "work", list),
            HashSet::from(["a1_1".to_string()])
        );
    }

    /// [D] (install proof of 2026-12-15: two jobs lost their units 40 ms after their start, `Stopping` and `Removed slice`
    /// in the journal, while another job's end ran the cleanup) An attempt that is starting (its folder and slice exist, its
    /// record names no unit yet) is not an ended one: its slice is not stopped and its containers are not removed.
    #[test]
    fn a_starting_attempt_keeps_its_slice_and_its_containers() {
        let starting = unnamed(folder("hubA", "s1", AttemptState::Lost, false, 1));
        let seen = Seen {
            containers: serde_json::json!([
                ctr("run-s1_1", Some("hubA")),
                ctr("run-px-s1_1", Some("hubA")),
            ]),
            folders: vec![
                starting,
                folder("hubA", "a2", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::from(["s1_1".to_string(), "a2_1".to_string()])),
            ..Seen::default()
        };
        // the other job's slice goes; the starting one's slice and containers stay
        assert_eq!(plan(&A, &seen), vec![work_slice("a2_1")]);
    }

    /// [D] (the fleet's fixture row: a pass that a build's end ran removed the container that the next stage had just made
    /// for the listing of its units, before it started) A container that is made and not started has no slice yet: a
    /// starting attempt keeps it. Once the record names its unit, a slice that is gone frees it.
    #[test]
    fn a_starting_attempt_keeps_a_container_that_has_no_slice_yet() {
        let mut seen = Seen {
            containers: serde_json::json!([ctr("run-s1_1", Some("hubA"))]),
            folders: vec![unnamed(folder("hubA", "s1", AttemptState::Lost, false, 1))],
            slices: Some(HashSet::new()),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
        seen.folders = vec![folder("hubA", "s1", AttemptState::Running, false, 1)];
        assert_eq!(plan(&A, &seen), vec![Remove::Container("run-s1_1".into())]);
    }

    /// [D] An attempt's slice that holds its active unit is never stopped, whatever its folders say; another attempt's
    /// unit holds only its own slice.
    #[test]
    fn a_slice_with_an_active_unit_is_never_stopped() {
        let mut seen = Seen {
            folders: vec![folder("hubA", "a2", AttemptState::Finished, true, 10)],
            units: vec![Unit {
                name: "run-a2-1.service".into(),
                active: true,
            }],
            slices: Some(HashSet::from(["a2_1".to_string()])),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
        seen.units[0].name = "run-a2-2.service".into();
        assert_eq!(plan(&A, &seen), vec![work_slice("a2_1")]);
    }

    /// [D] Over every state an attempt's record can show, with its unit named or not: only an ended attempt (its result
    /// written, or its unit named and gone) frees its job's slice.
    #[test]
    fn only_an_ended_attempt_frees_its_slice() {
        for state in [
            AttemptState::Running,
            AttemptState::Finished,
            AttemptState::Lost,
            AttemptState::Unknown,
        ] {
            for named in [true, false] {
                let mut f = folder("hubA", "a1", state, false, 10);
                if !named {
                    f = unnamed(f);
                }
                let seen = Seen {
                    folders: vec![f],
                    slices: Some(HashSet::from(["a1_1".to_string()])),
                    ..Seen::default()
                };
                let ended =
                    state == AttemptState::Finished || (state == AttemptState::Lost && named);
                assert_eq!(
                    plan(&A, &seen).contains(&work_slice("a1_1")),
                    ended,
                    "{state:?}, unit named: {named}"
                );
            }
        }
    }

    fn tree(job: &str, kind: &str) -> SliceTree {
        let base = format!("/m/drgnx-runner-{kind}.slice/drgnx-runner-{kind}-{job}.slice");
        SliceTree {
            job: job.into(),
            dirs: vec![
                PathBuf::from(format!("{base}/libpod-c{job}.scope/container")),
                PathBuf::from(format!("{base}/libpod-c{job}.scope")),
                PathBuf::from(&base),
            ],
        }
    }

    fn scope(id: &str, slice: &str, gone: bool) -> Scope {
        Scope {
            name: format!("libpod-conmon-{id}.scope"),
            slice: slice.into(),
            container_gone: gone,
        }
    }

    /// [D] (repair batch 6: 12 empty cgroups stayed on the desktop) The cgroup folders under the slice of an ended job
    /// go, deepest first, once its slice is down.
    #[test]
    fn the_cgroups_of_an_ended_job_go_deepest_first() {
        let seen = Seen {
            folders: vec![folder("hubA", "a2", AttemptState::Finished, true, 10)],
            slices: Some(HashSet::new()),
            cgroups: vec![tree("a2_1", "work")],
            ..Seen::default()
        };
        let t = tree("a2_1", "work");
        assert_eq!(
            plan(&A, &seen),
            t.dirs.into_iter().map(Remove::Cgroup).collect::<Vec<_>>()
        );
    }

    /// [D] No cgroup of a live job goes: an attempt that runs, one that starts (no unit named yet), one of another hub, a
    /// job whose slice is still up (it is stopped first), a slice list that failed.
    #[test]
    fn the_cgroups_of_a_live_job_stay() {
        let starting = unnamed(folder("hubA", "s1", AttemptState::Lost, false, 1));
        let mut seen = Seen {
            folders: vec![
                folder("hubA", "a1", AttemptState::Running, false, 10),
                starting,
                folder("hubB", "b1", AttemptState::Running, false, 10),
                folder("hubA", "a2", AttemptState::Finished, true, 10),
                folder("hubA", "a3", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::from(["a2_1".to_string()])),
            cgroups: ["a1_1", "s1_1", "b1_1", "a2_1", "a3_1"]
                .iter()
                .map(|j| tree(j, "work"))
                .collect(),
            ..Seen::default()
        };
        // a3's slice is down: its cgroups go; a2's slice is up: it is stopped first
        let mut want = vec![work_slice("a2_1")];
        want.extend(tree("a3_1", "work").dirs.into_iter().map(Remove::Cgroup));
        assert_eq!(plan(&A, &seen), want);
        seen.slices = None;
        assert_eq!(plan(&A, &seen), vec![]);
    }

    /// [D] A job with no folder (its folder went with the disk pass) whose slice is down leaves empty cgroups that no
    /// attempt can hold: they go; an active unit of its name keeps them.
    #[test]
    fn the_cgroups_of_a_job_with_no_folder_and_no_slice_go() {
        let mut seen = Seen {
            slices: Some(HashSet::new()),
            cgroups: vec![tree("z9_1", "work")],
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen).len(), 3);
        seen.units = vec![Unit {
            name: "run-z9-1".into(),
            active: true,
        }];
        assert_eq!(plan(&A, &seen), vec![]);
    }

    /// [D] (3 failed `libpod-conmon` scopes held 3 dead slices) A failed scope of a gone container under a job slice of
    /// ours, whose job no attempt holds, is reset. It stays when the container may exist, when its job runs (any hub's),
    /// and when its slice is not one of ours.
    #[test]
    fn a_failed_conmon_scope_of_a_gone_container_is_reset() {
        let seen = Seen {
            folders: vec![
                folder("hubA", "a2", AttemptState::Finished, true, 10),
                folder("hubA", "a1", AttemptState::Running, false, 10),
                folder("hubB", "b1", AttemptState::Running, false, 10),
            ],
            slices: Some(HashSet::new()),
            scopes: vec![
                scope("c1", "drgnx-runner-work-a2_1.slice", true),
                scope("c2", "drgnx-runner-work-a2_1.slice", false),
                scope("c3", "drgnx-runner-work-a1_1.slice", true),
                scope("c4", "drgnx-runner-work-b1_1.slice", true),
                scope("c5", "app.slice", true),
                scope("c6", "other-work-a2_1.slice", true),
                scope("c7", "drgnx-runner-timing-t1_1.slice", true),
            ],
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Scope("libpod-conmon-c1.scope".into()),
                Remove::Scope("libpod-conmon-c7.scope".into()),
            ]
        );
    }

    /// [D] A timing slice (`<root>-timing-<id>`) is ours and leaks like a work slice: stopped when no live attempt names
    /// its id, kept while one does; its containers are not orphans while it is up.
    #[test]
    fn a_timing_slice_of_an_ended_job_is_stopped() {
        let seen = Seen {
            containers: serde_json::json!([
                ctr("run-t1_1", Some("hubA")),
                ctr("run-t2_1", Some("hubA"))
            ]),
            folders: vec![
                folder("hubA", "t1", AttemptState::Running, false, 10),
                folder("hubA", "t2", AttemptState::Finished, true, 10),
                folder("hubA", "t3", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::new()),
            timing: HashSet::from(["t1_1".to_string(), "t3_1".to_string()]),
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Container("run-t2_1".into()),
                Remove::Slice("drgnx-runner-timing-t3_1.slice".into()),
            ]
        );
    }

    /// The machine as a test sees it: systemd's units and slices, podman's containers and the cgroup tree.
    #[derive(Clone, Debug, Default)]
    struct World {
        folders: Vec<Found>,
        containers: Vec<serde_json::Value>,
        units: Vec<Unit>,
        work: HashSet<String>,
        timing: HashSet<String>,
        scopes: Vec<Scope>,
        cgroups: Vec<SliceTree>,
        /// Folders that hold a process: `rmdir` refuses them.
        busy: HashSet<PathBuf>,
    }

    struct Fake(std::sync::Mutex<World>);

    impl Fake {
        fn world(&self) -> World {
            saman::lock(&self.0).clone()
        }
    }

    impl Host for Fake {
        fn seen(&self, _b: &saman::Blocking, _owner: &Owner) -> Seen {
            let w = saman::lock(&self.0);
            Seen {
                containers: serde_json::Value::Array(w.containers.clone()),
                units: w.units.clone(),
                folders: w.folders.clone(),
                slices: Some(w.work.clone()),
                timing: w.timing.clone(),
                scopes: w.scopes.clone(),
                cgroups: w.cgroups.clone(),
                mounts: vec![],
            }
        }

        fn remove(&self, _b: &saman::Blocking, r: &Remove) -> villa::Result<()> {
            let mut w = saman::lock(&self.0);
            match r {
                Remove::Container(n) => w.containers.retain(|c| c["Names"][0] != n.as_str()),
                Remove::Unit(n) => w.units.retain(|u| u.name != *n),
                Remove::Slice(n) => {
                    let job = |k: &str| {
                        n.strip_prefix(&format!("drgnx-runner-{k}-"))
                            .and_then(|j| j.strip_suffix(".slice"))
                            .map(str::to_string)
                    };
                    if let Some(j) = job("work") {
                        w.work.remove(&j);
                    }
                    if let Some(j) = job("timing") {
                        w.timing.remove(&j);
                    }
                }
                Remove::Scope(n) => w.scopes.retain(|s| s.name != *n),
                Remove::Cgroup(p) => {
                    if w.busy.contains(p) {
                        return Err(villa::Error::io(format!("{}: busy", p.display())));
                    }
                    for t in &mut w.cgroups {
                        t.dirs.retain(|d| d != p);
                    }
                    w.cgroups.retain(|t| !t.dirs.is_empty());
                }
                Remove::Mount(_) => {}
            }
            Ok(())
        }
    }

    /// A world of ended, failed, dropped, live and foreign things.
    fn world() -> World {
        let mut lost = folder("hubA", "f2", AttemptState::Lost, false, 10);
        lost.meta.unit = Some("run-f2-1".into());
        // every name of an attempt is its run id
        let jobs = ["a1_1", "f1_1", "f2_1", "d1_1", "t1_1", "r1_1"];
        World {
            folders: vec![
                folder("hubA", "a1", AttemptState::Finished, true, 10),
                folder("hubA", "f1", AttemptState::Finished, true, 10),
                lost,
                folder("hubA", "d1", AttemptState::Finished, true, 10),
                folder("hubA", "t1", AttemptState::Finished, true, 10),
                folder("hubA", "r1", AttemptState::Running, false, 10),
                folder("hubB", "x1", AttemptState::Running, false, 10),
            ],
            containers: vec![
                ctr("run-f1_1", Some("hubA")),
                ctr("drgnx-registry", None),
                ctr("run-x1_1", Some("hubB")),
                ctr("run-r1_1", Some("hubA")),
            ],
            units: vec![
                Unit {
                    name: "run-f2-1".into(),
                    active: false,
                },
                Unit {
                    name: "run-r1-1".into(),
                    active: true,
                },
            ],
            work: ["a1_1", "f1_1", "f2_1", "d1_1", "r1_1", "x1_1"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            timing: HashSet::from(["t1_1".to_string()]),
            scopes: vec![
                scope("c1", "drgnx-runner-work-f1_1.slice", true),
                scope("c2", "drgnx-runner-work-r1_1.slice", true),
                scope("c3", "app.slice", true),
                scope("c4", "drgnx-runner-timing-t1_1.slice", true),
            ],
            cgroups: jobs
                .iter()
                .map(|j| tree(j, if *j == "t1_1" { "timing" } else { "work" }))
                .chain([tree("x1_1", "work")])
                .collect(),
            busy: HashSet::new(),
        }
    }

    /// What is left of the jobs in JOBS, in every kind: slices, cgroups, scopes, containers.
    fn left_of(w: &World, jobs: &[&str]) -> Vec<String> {
        let mut out = vec![];
        for j in jobs {
            if w.work.contains(*j) || w.timing.contains(*j) {
                out.push(format!("slice {j}"));
            }
            if w.cgroups.iter().any(|t| t.job == *j) {
                out.push(format!("cgroup {j}"));
            }
            if w.scopes.iter().any(|s| s.slice.contains(&format!("-{j}."))) {
                out.push(format!("scope {j}"));
            }
            if w.containers.iter().any(|c| {
                c["Names"][0]
                    .as_str()
                    .is_some_and(|n| n.ends_with(&format!("-{j}")))
            }) {
                out.push(format!("container {j}"));
            }
        }
        out
    }

    /// [D] After an attempt ended (finished, failed with its unit gone, dropped by the hub: a collected finished one, and a
    /// timing one), a pass leaves no slice, cgroup, failed scope or container of it. A live attempt's, another hub's, and
    /// what is not ours at all (a container with no label, a scope of `app.slice`) stay.
    #[test]
    fn after_an_attempt_ends_nothing_of_it_is_left() {
        saman::entry(|b| {
            let host = Fake(std::sync::Mutex::new(world()));
            pass(b, &host, &A);
            let w = host.world();
            assert_eq!(
                left_of(&w, &["a1_1", "f1_1", "f2_1", "d1_1", "t1_1"]),
                Vec::<String>::new()
            );
            assert!(!w.units.iter().any(|u| u.name == "run-f2-1"));
            // the live and the foreign
            assert_eq!(
                left_of(&w, &["r1_1"]),
                ["slice r1_1", "cgroup r1_1", "scope r1_1", "container r1_1"]
            );
            assert_eq!(
                left_of(&w, &["x1_1"]),
                ["slice x1_1", "cgroup x1_1", "container x1_1"]
            );
            assert!(
                w.containers
                    .iter()
                    .any(|c| c["Names"][0] == "drgnx-registry")
            );
            assert!(w.scopes.iter().any(|s| s.slice == "app.slice"));
        })
        .unwrap();
    }

    /// [D] A sweep twice is a sweep once: the second pass removes nothing.
    #[test]
    fn a_second_pass_changes_nothing() {
        saman::entry(|b| {
            let host = Fake(std::sync::Mutex::new(world()));
            pass(b, &host, &A);
            let once = host.world();
            assert_eq!(
                left_of(&once, &["a1_1", "f1_1", "f2_1", "d1_1", "t1_1"]),
                Vec::<String>::new()
            );
            pass(b, &host, &A);
            assert_eq!(format!("{:?}", host.world()), format!("{once:?}"));
        })
        .unwrap();
    }

    /// [D] A cgroup that holds a process (`rmdir` refused) is left and said; the pass goes on to the rest, and a later
    /// pass takes it when it is empty.
    #[test]
    fn a_cgroup_with_a_process_is_left_and_the_rest_goes() {
        saman::entry(|b| {
            let mut w = world();
            let t = tree("f1_1", "work");
            w.busy.insert(t.dirs[1].clone());
            let host = Fake(std::sync::Mutex::new(w));
            pass(b, &host, &A);
            let w = host.world();
            assert!(
                w.cgroups.iter().any(|c| c.job == "f1_1"),
                "the busy one stays"
            );
            assert_eq!(left_of(&w, &["a1_1", "d1_1"]), Vec::<String>::new());
            saman::lock(&host.0).busy.clear();
            pass(b, &host, &A);
            assert_eq!(left_of(&host.world(), &["f1_1"]), Vec::<String>::new());
        })
        .unwrap();
    }
}
