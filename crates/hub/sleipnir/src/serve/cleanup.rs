//! The cleanup `serve` runs when it starts, at every job end and every ten minutes. It removes only what is this hub's:
//! containers with both its prefix and its `drgnx.runner=<hub id>` label whose attempt has ended or whose job slice is
//! gone, its own units that no longer run, and the job slices of its jobs whose attempts all ended (systemd keeps an
//! empty slice up until it is stopped). Anything of another hub, another prefix or another scheduler stays,
//! whatever it looks like. Job folders and runner bundles are the disk engine's (runner disk spec §12): they are register
//! items ([`register_bundles`]; a job folder's hold is [`super::disk::job_folder_holds`]) and go by the disk plan.

use super::attempts::Found;
use crate::linux::run;
use crate::proto::AttemptState;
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
    /// `podman ps -a --format json` of the containers labelled with this hub (`linux::sweep::leftovers` reads it).
    pub containers: serde_json::Value,
    pub units: Vec<Unit>,
    /// Every attempt folder under the root, of any hub.
    pub folders: Vec<Found>,
    /// The job ids whose job slice is up (`<root>-work-<id>.slice` active); none: the slices couldn't be listed.
    pub slices: Option<HashSet<String>>,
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
}

/// Who is cleaning: the hub and its container prefix.
pub struct Owner<'a> {
    pub hub_id: &'a str,
    pub prefix: &'a str,
}

/// An [`Owner`] that owns its words, for a pass on a thread of its own.
#[derive(Clone, Debug)]
pub struct OwnerBuf {
    pub hub_id: String,
    pub prefix: String,
}

impl OwnerBuf {
    pub fn of(o: &Owner) -> OwnerBuf {
        OwnerBuf {
            hub_id: o.hub_id.into(),
            prefix: o.prefix.into(),
        }
    }

    pub fn owner(&self) -> Owner<'_> {
        Owner {
            hub_id: &self.hub_id,
            prefix: &self.prefix,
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
    let alive = |f: &&Found| match f.state {
        AttemptState::Finished => false,
        AttemptState::Lost => f.meta.unit.is_none(),
        AttemptState::Running | AttemptState::Unknown => true,
    };
    let pfx = format!("{}-", owner.prefix);
    let mut out = vec![];
    // a container (the job's, or its sidecar) is the attempt's while its unit runs: the shared sweep picks those of our
    // label whose job isn't running, the job's containers before the sidecars (S11), and only names of our prefix go
    let live: std::collections::HashSet<String> = seen
        .folders
        .iter()
        .filter(ours)
        .filter(alive)
        .map(|f| f.meta.r.job.clone())
        // a job whose slice is gone has no unit left to own its containers: they are orphans (design §5.7)
        .filter(|job| seen.slices.as_ref().is_none_or(|s| s.contains(job)))
        .collect();
    let left = crate::linux::sweep::leftovers(
        &seen.containers,
        None,
        ("drgnx.runner", owner.hub_id),
        &live,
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
    // a job slice that is up for a job of ours whose attempts all ended (serve frame loop design, 7a): systemd keeps an
    // empty slice up until it is stopped; a job any hub's attempt still runs keeps its slice
    let mut ended: Vec<&str> = seen
        .slices
        .iter()
        .flatten()
        .map(String::as_str)
        .filter(|job| {
            let of_job = |f: &&Found| f.meta.r.job == *job;
            // a slice that holds an active unit of its job is never stopped, whatever the folders say
            let unit_prefix = format!("{pfx}{job}-");
            let unit_up = seen
                .units
                .iter()
                .any(|u| u.active && u.name.starts_with(&unit_prefix));
            seen.folders.iter().filter(of_job).any(|f| ours(&f))
                && !seen.folders.iter().filter(of_job).any(|f| alive(&f))
                && !unit_up
        })
        .collect();
    ended.sort_unstable();
    for job in ended {
        out.push(Remove::Slice(format!(
            "{}-work-{job}.slice",
            crate::serve::SLICE_ROOT
        )));
    }
    // job folders and bundles are the disk engine's (runner disk spec §12): items in the register, removed by value
    out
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

/// The job ids of ROOT's active job slices in LIST (`systemctl list-units --plain --no-legend` lines).
pub fn live_slices(root: &str, list: &str) -> HashSet<String> {
    let pfx = format!("{root}-work-");
    crate::linux::unit::parse_list(list)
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

/// ROOT's job ids whose job slice is up, from systemd; none when it can't be asked (then no container goes for
/// lack of its slice).
pub fn slices(b: &saman::Blocking, root: &str) -> Option<HashSet<String>> {
    let out = run::systemctl(
        b,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--full",
            "--type=slice",
            &format!("{root}-work-*"),
        ],
    )
    .ok()
    .filter(|o| o.status.success())?;
    Some(live_slices(root, &String::from_utf8_lossy(&out.stdout)))
}

/// Our prefix's units, loaded or not.
pub fn units(b: &saman::Blocking, prefix: &str) -> Vec<Unit> {
    crate::linux::unit::list(b, &format!("{prefix}-"))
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

/// Carries out PLAN; what can't be removed is reported on stderr and left.
pub fn apply(b: &saman::Blocking, plan: &[Remove]) {
    for r in plan {
        let done = match r {
            Remove::Container(name) => run::limited(
                b,
                Path::new("podman"),
                &["rm", "-f", "-t", "0", name],
                &[],
                run::SYSTEMCTL_LIMIT,
            )
            .map(|_| ()),
            Remove::Unit(name) => run::systemctl_ok(b, &["reset-failed", name]).map(|_| ()),
            Remove::Slice(name) => run::systemctl_ok(b, &["stop", name]).map(|_| ()),
        };
        if let Err(e) = done {
            annall::eline!("sleipnir serve: cleanup {r:?}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{JobRef, Nonce};
    use crate::serve::attempts::Meta;
    use forseti::{Grant, Priority};

    fn folder(hub: &str, job: &str, state: AttemptState, collected: bool, age_s: u64) -> Found {
        Found {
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
                probe: false,
                follow: Default::default(),
                expected: None,
                bundle: "v1".into(),
                unit: Some(format!("run-{job}-1")),
                resv: forseti::resv::Resv::restored("j", 1, 0, 0, Some(0)),
                input_key: String::new(),
                slot: None,
            },
            state,
            log_len: 0,
            age_s,
            collected,
            held_until: None,
        }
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
                ctr("run-a1", Some("hubA")),    // A's, running
                ctr("run-a2", Some("hubA")),    // A's, ended
                ctr("run-b1", Some("hubB")),    // B's, ended
                ctr("run-x9", None),            // our prefix, no label
                ctr("run-a3", Some("hubB")),    // our prefix and an A job's name, B's label
                ctr("other-a2", Some("hubA")),  // another prefix
                ctr("run-px-a2", Some("hubA")), // A's ended job's sidecar
                ctr("run-px-a1", Some("hubA")), // A's running job's sidecar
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
        };
        let owner = Owner {
            hub_id: "hubA",
            prefix: "run",
        };
        assert_eq!(
            plan(&owner, &seen),
            vec![
                Remove::Container("run-a2".into()),
                Remove::Container("run-px-a2".into()),
                Remove::Unit("run-a2-1".into()),
            ]
        );
        // hub B, same prefix and root: only B's
        let b = Owner {
            hub_id: "hubB",
            prefix: "run",
        };
        assert_eq!(
            plan(&b, &seen),
            vec![
                Remove::Container("run-a3".into()),
                Remove::Container("run-b1".into()),
                Remove::Unit("run-b1-1".into()),
            ]
        );
        // another prefix of the same hub sees none of these containers or units
        let other = Owner {
            hub_id: "hubA",
            prefix: "flt",
        };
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
        let owner = Owner {
            hub_id: "hubA",
            prefix: "run",
        };
        assert_eq!(plan(&owner, &seen), vec![]);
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
                ctr("run-a1", Some("hubA")),
                ctr("run-px-a1", Some("hubA")),
            ]),
            folders: vec![folder("hubA", "a1", AttemptState::Running, false, 10)],
            ..Seen::default()
        }
    }

    const A: Owner = Owner {
        hub_id: "hubA",
        prefix: "run",
    };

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
                Remove::Container("run-a1".into()),
                Remove::Container("run-px-a1".into()),
            ]
        );
        seen.slices = Some(HashSet::from(["a1".to_string()]));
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
            slices: Some(HashSet::from(["a5".to_string(), "a2".to_string()])),
            ..Seen::default()
        };
        assert_eq!(
            plan(&A, &seen),
            vec![
                Remove::Slice("drgnx-runner-work-a2.slice".into()),
                Remove::Slice("drgnx-runner-work-a5.slice".into()),
            ]
        );
    }

    /// [D] (7a) A job slice stays while an attempt of its job runs (an earlier attempt's end leaves it up), when its job
    /// is another hub's, and when no folder names its job.
    #[test]
    fn a_running_or_foreign_job_slice_stays() {
        let seen = Seen {
            folders: vec![
                folder("hubA", "a1", AttemptState::Running, false, 10),
                folder("hubA", "a1", AttemptState::Finished, true, 10),
                folder("hubB", "b1", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::from([
                "a1".to_string(),
                "b1".to_string(),
                "zz".to_string(),
            ])),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
    }

    /// [D] A container without our label is never touched, whatever its name and whether any slice is up: the user's
    /// own `nidhogg-build-x`, and one of our prefix with no label.
    #[test]
    fn an_unlabelled_container_is_never_touched() {
        let seen = Seen {
            containers: serde_json::json!([ctr("nidhogg-build-x", None), ctr("run-x", None)]),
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

    /// [D] The slice names systemd lists become the job ids whose slice is up: only `<root>-work-<id>.slice` units that
    /// are active.
    #[test]
    fn the_live_slices_come_from_the_unit_list() {
        let list = "drgnx-runner-work-a1.slice loaded active active a1\n\
                    drgnx-runner-work-b2.slice loaded inactive dead b2\n\
                    drgnx-runner-work.slice loaded active active work\n\
                    other-work-c3.slice loaded active active c3\n";
        assert_eq!(
            live_slices("drgnx-runner", list),
            HashSet::from(["a1".to_string()])
        );
    }

    /// [D] (install proof of 2026-12-15: two jobs lost their units 40 ms after their start, `Stopping` and `Removed slice`
    /// in the journal, while another job's end ran the cleanup) An attempt that is starting (its folder and slice exist, its
    /// record names no unit yet) is not an ended one: its slice is not stopped and its containers are not removed.
    #[test]
    fn a_starting_attempt_keeps_its_slice_and_its_containers() {
        let mut starting = folder("hubA", "s1", AttemptState::Lost, false, 1);
        starting.meta.unit = None;
        let seen = Seen {
            containers: serde_json::json!([
                ctr("run-s1", Some("hubA")),
                ctr("run-px-s1", Some("hubA")),
            ]),
            folders: vec![
                starting,
                folder("hubA", "a2", AttemptState::Finished, true, 10),
            ],
            slices: Some(HashSet::from(["s1".to_string(), "a2".to_string()])),
            ..Seen::default()
        };
        // the other job's slice goes; the starting one's slice and containers stay
        assert_eq!(
            plan(&A, &seen),
            vec![Remove::Slice("drgnx-runner-work-a2.slice".into())]
        );
    }

    /// [D] A job slice that holds an active unit of its job is never stopped, whatever its folders say.
    #[test]
    fn a_slice_with_an_active_unit_is_never_stopped() {
        let seen = Seen {
            folders: vec![folder("hubA", "a2", AttemptState::Finished, true, 10)],
            units: vec![Unit {
                name: "run-a2-2".into(),
                active: true,
            }],
            slices: Some(HashSet::from(["a2".to_string()])),
            ..Seen::default()
        };
        assert_eq!(plan(&A, &seen), vec![]);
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
                    f.meta.unit = None;
                }
                let seen = Seen {
                    folders: vec![f],
                    slices: Some(HashSet::from(["a1".to_string()])),
                    ..Seen::default()
                };
                let ended =
                    state == AttemptState::Finished || (state == AttemptState::Lost && named);
                assert_eq!(
                    plan(&A, &seen).contains(&Remove::Slice("drgnx-runner-work-a1.slice".into())),
                    ended,
                    "{state:?}, unit named: {named}"
                );
            }
        }
    }
}
