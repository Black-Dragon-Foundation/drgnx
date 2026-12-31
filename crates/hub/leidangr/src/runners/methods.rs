//! The `runners/*` methods: the handlers over the hub's [`Registry`] (docs/develop/hub.md, "Runners: the registry"),
//! and the job keys' handover and audit (`runners/keys`, `runners/keys-held`, `runners/audit`; "Runners: keys").
//! All are the user's alone (the method registry's classes) but `runners/disk`, which an agent may read; the disk's
//! (`runners/disk`, `runners/reclaim`, `runners/pin`) go to the queue's disk register ("Runners: the disk"). A change
//! publishes one change of `runners` on the bus (naming the runners) and tells the machine registry which runners there are.

use crate::host::{HandlerSetting, Host, unanswered};
use crate::runners::telemetry::Onward;
use runstav::line::REPLY_BUDGET;
use runstav::methods::Empty;
use runstav::methods::jobs_q::{
    AllowParams, Allowed, ForceParams, JobForced, JobMoved, JobPaused, MoveJobParams, PauseParams,
    PriorityParams, Project, ProjectAddParams, ProjectRemoveParams, ProjectSend, ProjectSendParams,
    Projects, Reprioritized,
};
use runstav::methods::runners::{
    AUDIT_DEFAULT_LIMIT, AUDIT_MAX_LIMIT, AddParams, Audit, AuditParams, ByName, DiskBtrfs,
    DiskClass, DiskEntry, DiskFs, DiskNote, DiskParams, DiskWhy, DiskWhyParams, Disks,
    FeatureParams, HeldBy, KeyNames, KeysParams, MachineDisk, NetParams, Nets, PinParams,
    ProbeParams, Probed, QuotaShort, ReclaimParams, Reclaimed, RemoveParams, Removed, Runner,
    Runners, SetParams, TELEMETRY_LIMIT_DEFAULT, TELEMETRY_LIMIT_MAX, TelemetryHistory,
    TelemetryRange, TelemetrySubscribe, TelemetryWatching,
};
use runstav::page::{Page, after_key, cursor_after, cursor_gone, page_vec};
use runstav::wire::{Error, ErrorCode};
use stofn::caller::Caller;
#[cfg(all(unix, not(target_os = "android")))]
fn error(code: ErrorCode, message: impl ToString) -> Error {
    Error::new(code, message.to_string())
}

/// The wire's view of a registered project.
async fn project_view<H: Host>(
    f: &H,
    p: crate::runners::projects::Project,
) -> Result<Project, Error> {
    Ok(Project {
        send: send_of(f, &p.id.0).await?,
        id: p.id.0,
        name: p.name,
        origin: p.origin,
        roots: p.roots,
    })
}

/// `jobs/project-add`: the repository at the path registered (the user's alone; refusals are `invalid-params` at
/// `path` with the reason and its fix).
pub async fn project_add<H: Host>(
    f: &H,
    _: &Caller,
    p: ProjectAddParams,
) -> Result<Project, Error> {
    let projects = crate::exec::projects(f).await?;
    let name = p.name.map(|n| n.into_inner());
    let r = projects
        .add(std::path::Path::new(p.path.as_str()), name.as_deref())
        .await;
    let added = r.map_err(|e| invalid_at(e, "path"))?;
    project_view(f, added).await
}

/// A refused input as the wire says it: `invalid-params` at PATH, with the reason and its fix.
fn invalid_at(e: villa::Error, path: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, e.message().to_string()).with_path(path)
}

/// `jobs/project-list`: every registered project.
pub async fn project_list<H: Host>(f: &H, _: &Caller, _: Empty) -> Result<Projects, Error> {
    let projects = crate::exec::projects(f).await?;
    let mut shown = Vec::new();
    for p in projects.list().await {
        shown.push(project_view(f, p).await?);
    }
    Ok(Projects { projects: shown })
}

/// `jobs/allow`: a value added to or removed from PROJECT's allow-list of a class, or the list read. The method is the
/// user's alone (an agent connection is refused by its class before this runs), so no class needs a check of its own:
/// `host` included.
pub async fn allow<H: Host>(f: &H, _: &Caller, p: AllowParams) -> Result<Allowed, Error> {
    let queue = crate::exec::queue(f)?;
    // the queue keys a list by the project's id: a name is turned into it, and a text no project has is refused
    let projects = crate::exec::projects(f).await?;
    let project = projects
        .find(p.project.as_str())
        .await
        .map_err(|e| invalid_at(e, "project"))?;
    let class = p.class.into_inner();
    // asked before a change: the answer of the change that sets a lost list again says that the old one was lost
    let lost = queue
        .allow_lost(&project, &class)
        .await
        .map_err(super::jobs::owner_error)?;
    let mut replaced = Vec::new();
    let values = match p.value {
        Some(v) => {
            // an added `NAME@HASH` takes the older hashes of its NAME out of the list in the same write: what left it
            // is what it replaced
            let before = if p.on && class == "net" {
                queue
                    .allow_list(&project, &class)
                    .await
                    .map_err(super::jobs::owner_error)?
            } else {
                Vec::new()
            };
            let after = queue
                .set_allow(&project, &class, v.as_str(), p.on)
                .await
                .map_err(|e| invalid_at(e, "class"))?;
            replaced = before.into_iter().filter(|e| !after.contains(e)).collect();
            after
        }
        None => {
            if !crate::runners::allow::CLASSES.contains(&class.as_str()) {
                return Err(invalid_at(
                    villa::Error::invalid(format!(
                        "{class:?} is not an allow class: image, tool, host, net or build-net"
                    )),
                    "class",
                ));
            }
            queue
                .allow_list(&project, &class)
                .await
                .map_err(super::jobs::owner_error)?
        }
    };
    Ok(Allowed {
        project: project.0,
        class,
        values,
        replaced,
        lost,
    })
}

/// `jobs/project-remove`: a project and its clones' mappings removed.
pub async fn project_remove<H: Host>(
    f: &H,
    _: &Caller,
    p: ProjectRemoveParams,
) -> Result<bool, Error> {
    let projects = crate::exec::projects(f).await?;
    let id = forseti::ProjectId(p.id.into_inner());
    let r = projects.remove(&id).await;
    r.map(|()| true).map_err(|e| invalid_at(e, "id"))
}

#[cfg(all(unix, not(target_os = "android")))]
mod map {
    use super::*;
    use crate::runners::registry::RegError;

    pub fn map(e: RegError) -> Error {
        match e {
            RegError::Refused(m) => error(ErrorCode::InvalidParams, m),
            RegError::Failed(m) => error(ErrorCode::Internal, m),
        }
    }
}

/// The runners now, given to the hub as one change.
#[cfg(all(unix, not(target_os = "android")))]
pub async fn changed<H: Host>(f: &H) {
    if let Some(reg) = f.registry()
        && let Ok(list) = reg.list().await
        && let Err(e) = f.runners_changed(list).await
    {
        tracing::warn!("runners: the hub did not hear the change: {e}");
    }
}

/// The runners' registry, or why there is none.
#[cfg(all(unix, not(target_os = "android")))]
fn registry<H: Host>(f: &H) -> Result<std::sync::Arc<crate::runners::registry::Registry>, Error> {
    f.registry()
        .ok_or_else(|| Error::new(ErrorCode::Internal, "runners: the registry is not open yet"))
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn list<H: Host>(f: &H, _: &Caller, _: Empty) -> Result<Runners, Error> {
    // the store's place first: a change after the rows are read comes to a client that follows from it
    let at = f.runners_cursor().await.map_err(unanswered)?;
    let mut runners = registry(f)?.list().await.map_err(map::map)?;
    let mut local_off = None;
    // the link is the queue's fact, not the registry's
    if let Ok(q) = crate::exec::queue(f) {
        local_off = q.local_off();
        if let Ok(links) = q.link_health().await {
            for r in &mut runners {
                r.link = links.get(&r.name).cloned();
            }
        }
    }
    Ok(Runners {
        runners,
        at: Some(at),
        local_off,
    })
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn probe_host<H: Host>(f: &H, _: &Caller, p: ProbeParams) -> Result<Probed, Error> {
    let pin: Vec<String> = p.pin.iter().map(|s| s.as_str().to_string()).collect();
    registry(f)?
        .probe_host(p.host.as_str(), &pin)
        .await
        .map_err(map::map)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn add<H: Host>(f: &H, _: &Caller, p: AddParams) -> Result<Runner, Error> {
    let r = registry(f)?.add(p).await.map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn check<H: Host>(f: &H, _: &Caller, p: ByName) -> Result<Runner, Error> {
    let r = registry(f)?
        .check(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn bench<H: Host>(f: &H, call: &H::Call, _: &Caller, p: ByName) -> Result<Runner, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::RunnerBench).await?;
    tracing::warn!("runners: {} benched again by {by}", p.name.as_str());
    let r = registry(f)?
        .bench(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn upgrade<H: Host>(f: &H, _: &Caller, p: ByName) -> Result<Runner, Error> {
    let r = registry(f)?
        .upgrade(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn set<H: Host>(f: &H, _: &Caller, p: SetParams) -> Result<Runner, Error> {
    let r = registry(f)?.set(p).await.map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn unbench<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: ByName,
) -> Result<Runner, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::RunnerBench).await?;
    tracing::warn!("runners: {} unbenched by {by}", p.name.as_str());
    let r = registry(f)?
        .unbench(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

/// `runners/pause`: the user's connection, or an agent's session the matrix's `runner.switch` lets through (never, by
/// default). The runner's record keeps who paused it; one WARN line names them.
#[cfg(all(unix, not(target_os = "android")))]
pub async fn pause<H: Host>(f: &H, call: &H::Call, _: &Caller, p: ByName) -> Result<Runner, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::RunnerSwitch).await?;
    tracing::warn!("runners: {} paused by {by}", p.name.as_str());
    let r = registry(f)?
        .pause(p.name.as_str(), &by)
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

/// This machine's switches (`runners/switch`, its caller already checked): the ones P gives kept by the registry in this
/// machine's record (BY at NOW), then all of them as they stand.
#[cfg(all(unix, not(target_os = "android")))]
pub async fn switch_local<H: Host>(
    f: &H,
    p: runstav::methods::runners::SwitchParams,
    by: &str,
    now: u64,
) -> Result<runstav::methods::runners::Switches, Error> {
    let s = registry(f)?.switch(p, by, now).await.map_err(map::map)?;
    changed(f).await;
    Ok(s)
}

/// `runners/resume`: as [`pause`].
#[cfg(all(unix, not(target_os = "android")))]
pub async fn resume<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: ByName,
) -> Result<Runner, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::RunnerSwitch).await?;
    tracing::warn!("runners: {} resumed by {by}", p.name.as_str());
    let r = registry(f)?
        .resume(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn feature<H: Host>(f: &H, _: &Caller, mut p: FeatureParams) -> Result<Runner, Error> {
    // a job carries its project's id, and the placer and the runner match the opt-in against it: the name the user knows
    // is turned into the id here, as `jobs/allow` does, and a text no project has is refused
    let projects = crate::exec::projects(f).await?;
    let id = projects
        .find(p.project.as_str())
        .await
        .map_err(|e| invalid_at(e, "project"))?;
    p.project = runstav::types::Bounded(id.0);
    let r = registry(f)?.feature(p).await.map_err(map::map)?;
    changed(f).await;
    Ok(r)
}

#[cfg(all(unix, not(target_os = "android")))]
pub async fn remove<H: Host>(f: &H, _: &Caller, p: RemoveParams) -> Result<Removed, Error> {
    registry(f)?
        .remove(p.name.as_str())
        .await
        .map_err(map::map)?;
    changed(f).await;
    Ok(Removed {
        name: p.name.as_str().to_string(),
    })
}

/// A disk error as the wire says it.
fn disk_error(e: villa::Error) -> Error {
    let code = match e.kind() {
        villa::Kind::NotFound | villa::Kind::Refused | villa::Kind::Invalid => {
            ErrorCode::InvalidParams
        }
        _ => ErrorCode::Internal,
    };
    error(code, e.message())
}

/// One filesystem reading as the wire shows it, judged by the machine's POLICY floors. STILL_S: how long btrfs's
/// reclaim counters have stood still.
fn disk_fs(
    r: &forseti::disk::FsReading,
    still_s: Option<u64>,
    policy: Option<&forseti::disk::policy::DiskPolicy>,
) -> DiskFs {
    use forseti::disk::{BtrfsLevel, btrfs_level, btrfs_slack};
    // a hub with no source of policies judges by the built-in floors of a disk this big
    let built_in;
    let policy = match policy {
        Some(p) => p,
        None => {
            built_in = forseti::disk::policy::builtin(r.total, forseti::MachineRole::Dedicated);
            &built_in
        }
    };
    let word = |l: forseti::disk::FsLevel| match l {
        forseti::disk::FsLevel::Ok => "ok",
        forseti::disk::FsLevel::Warn => "warn",
        forseti::disk::FsLevel::Alarm => "alarm",
    };
    DiskFs {
        mount: r.mount.clone(),
        fstype: r.fstype.clone(),
        free: r.free,
        total: r.total,
        effective_free: r.effective_free(),
        level: word(r.level(policy)).into(),
        adapter: r.adapter,
        read_only: r.read_only,
        network: r.network,
        memory: r.memory,
        inodes_free: r.inodes_free,
        inodes_total: r.inodes_total,
        quota_free: r.quota_free,
        latency_ms: r.latency_ms,
        temp_c: r.temp_c,
        btrfs: r.btrfs.as_ref().map(|b| DiskBtrfs {
            unallocated: b.unallocated,
            data_total: b.data_total,
            data_used: b.data_used,
            meta_total: b.meta_total,
            meta_used: b.meta_used,
            slack: btrfs_slack(b),
            level: match btrfs_level(b) {
                BtrfsLevel::Ok => "ok",
                BtrfsLevel::Warn => "warn",
                BtrfsLevel::Low => "low",
            }
            .into(),
            reclaim_count: b.reclaim_count,
            reclaim_bytes: b.reclaim_bytes,
            dynamic_reclaim: b.dynamic_reclaim,
            still_s,
        }),
        notes: r
            .notes
            .iter()
            .map(|n| DiskNote {
                level: word(n.level).into(),
                text: n.text.clone(),
                command: n.command.clone(),
            })
            .collect(),
    }
}

/// What holds a quota's biggest item, as the wire says it.
fn held_by(h: forseti::disk::plan::HeldBy) -> HeldBy {
    use forseti::disk::plan::HeldBy as H;
    match h {
        H::Running => HeldBy::Running,
        H::QueuedJob => HeldBy::QueuedJob,
        H::UserPin => HeldBy::UserPin,
        H::Young => HeldBy::Young,
        H::BlobStore => HeldBy::BlobStore,
    }
}

/// `runners/disk`: each runner's disk as it last reported it (the disk register, editing-model design §4.8).
pub async fn disk<H: Host>(f: &H, _: &Caller, p: DiskParams) -> Result<Disks, Error> {
    let q = crate::exec::queue(f)?;
    let now = crate::clock::wall_secs() as u64;
    let machines = q
        .disk_view(p.name.as_ref().map(|n| n.as_str()), now)
        .await
        .map_err(super::jobs::owner_error)?
        .into_iter()
        .map(|v| {
            let (page, items_next) = match p.name {
                Some(_) => biggest_first(&v.items, |(i, _)| (i.bytes, &i.id), p.offset),
                None => (Vec::new(), None),
            };
            MachineDisk {
                items_total: u32::try_from(v.items.len()).unwrap_or(u32::MAX),
                items_next,
                name: v.machine,
                free: v.free,
                total: v.total,
                ours: v.ours,
                measuring: v.measuring,
                counted: v.counted,
                quota: v.quota,
                btrfs_unallocated: v.btrfs_unallocated,
                quota_short: v.quota_short.as_ref().map(|q| QuotaShort {
                    budget: match q.budget {
                        forseti::disk::plan::Budget::Quota => "quota".into(),
                        forseti::disk::plan::Budget::Total => "total".into(),
                        forseti::disk::plan::Budget::Max(k) => format!("max/{}", k.name()),
                    },
                    over: q.over,
                    holder: q.holder.clone(),
                    holder_bytes: q.holder_bytes,
                    held_by: held_by(q.held_by),
                    pool: q.pool.as_ref().map(|f| f.id.clone()),
                    pool_bytes: q.pool.as_ref().map(|f| f.bytes),
                }),
                fs: v
                    .fs
                    .iter()
                    .map(|r| disk_fs(r, v.reclaim_still_s, v.policy.as_ref()))
                    .collect(),
                ephemeral: v.ephemeral,
                unknown: v.unknown.clone(),
                stuck: v.stuck.clone(),
                stop_floor: v.policy.as_ref().map(|p| p.stop_floor),
                clean_below: v.policy.as_ref().map(|p| p.clean_below),
                clean_to: v.policy.as_ref().map(|p| p.clean_to),
                budget: v.policy.as_ref().map(|p| p.total),
                classes: v
                    .classes
                    .iter()
                    .map(|c| DiskClass {
                        kind: c.kind.name().into(),
                        items: c.items,
                        bytes: c.bytes,
                        evictable_bytes: c.evictable_bytes,
                        measuring: c.measuring,
                        budget: v.policy.as_ref().map(|p| p.budget(c.kind)),
                    })
                    .collect(),
                items: page
                    .into_iter()
                    .map(|(i, s)| {
                        let value = v.values.get(&i.id);
                        DiskEntry {
                            id: i.id.clone(),
                            kind: i.kind.name().into(),
                            owner: i.owner.clone(),
                            bytes: i.bytes,
                            measuring: !i.sizing.settled(),
                            last_used: i.last_used,
                            // an item the runner refused to remove says why, until the runner reports it changed
                            state: match v.refused.get(&i.id) {
                                Some(why) => format!("refused: {why}"),
                                None => forseti::disk::state_word(*s).into(),
                            },
                            reason: v.reasons.get(&i.id).cloned(),
                            value: value.map(|x| x.per_gb),
                            prior: value.is_some_and(|x| x.prior),
                            cost_s: value.and_then(|x| x.cost_s),
                            uses: value.map(|x| x.uses),
                            style: v
                                .policy
                                .as_ref()
                                .map(|p| format!("{:?}", p.kind(i.kind).style).to_lowercase()),
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    Ok(Disks { machines })
}

/// The most items of one `runners/disk` answer (the schema's cap).
const DISK_PAGE: usize = 256;

/// One page of ITEMS from OFFSET, the biggest first (KEY says each item's bytes and id), and where the next begins.
fn biggest_first<'a, T>(
    items: &'a [T],
    key: impl Fn(&'a T) -> (u64, &'a String),
    offset: u32,
) -> (Vec<&'a T>, Option<u32>) {
    let mut order: Vec<&T> = items.iter().collect();
    order.sort_by(|a, b| {
        let (a, b) = (key(a), key(b));
        b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1))
    });
    let from = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(order.len());
    let to = from.saturating_add(DISK_PAGE).min(order.len());
    let next = (to < order.len()).then(|| u32::try_from(to).unwrap_or(u32::MAX));
    (order.drain(from..to).collect(), next)
}

/// `runners/net`: each runner's network facts as its last probe read them (runner networking design §4.3); an unknown
/// runner is `invalid-params` at `name`.
pub async fn net<H: Host>(f: &H, _: &Caller, p: NetParams) -> Result<Nets, Error> {
    let q = crate::exec::queue(f)?;
    let runners = q
        .net_view(p.name.as_ref().map(|n| n.as_str()))
        .await
        .map_err(disk_error)?;
    Ok(Nets { runners })
}

/// `runners/disk/why`: why one item is in its state.
pub async fn disk_why<H: Host>(f: &H, _: &Caller, p: DiskWhyParams) -> Result<DiskWhy, Error> {
    let q = crate::exec::queue(f)?;
    let lines = q
        .disk_why(
            p.name.as_str(),
            p.id.as_str(),
            crate::clock::wall_secs() as u64,
        )
        .await
        .map_err(disk_error)?;
    Ok(DiskWhy { lines })
}

/// `runners/reclaim`: a runner's items past their age, not pinned or in use, ordered removed (or listed, dry). The answer
/// has the plan's `total`; a dry run's `offset` answers the items from that place on, so a client pages past the list's
/// cap. A real order with an offset is refused: it is sent once and removes the whole plan.
pub async fn reclaim<H: Host>(f: &H, _: &Caller, p: ReclaimParams) -> Result<Reclaimed, Error> {
    if p.offset > 0 && !p.dry_run {
        return Err(invalid_at(
            villa::Error::invalid("an offset pages a dry run only"),
            "offset",
        ));
    }
    let q = crate::exec::queue(f)?;
    let plan = q
        .disk_reclaim(p.name.as_str(), p.dry_run)
        .await
        .map_err(disk_error)?;
    let total = plan.len() as u64;
    Ok(Reclaimed {
        ids: plan
            .into_iter()
            .skip(usize::try_from(p.offset).unwrap_or(usize::MAX))
            .map(|e| e.id)
            .collect(),
        dry_run: p.dry_run,
        total,
    })
}

/// `runners/pin`: an item on a runner's disk kept or let go; the runner hears its pins again.
pub async fn pin<H: Host>(f: &H, _: &Caller, p: PinParams) -> Result<bool, Error> {
    let q = crate::exec::queue(f)?;
    q.disk_pin(p.name.as_str(), p.id.as_str(), p.on)
        .await
        .map_err(disk_error)?;
    Ok(true)
}

/// The level a wire word names (the registry's check has refused any other).
fn telemetry_level(word: &str) -> Result<hofr::telemetry::Level, Error> {
    hofr::telemetry::Level::parse(word)
        .ok_or_else(|| error(ErrorCode::InvalidParams, format!("no level {word}")))
}

/// `runners/telemetry/subscribe`: the caller's connection hears RUNNER's LEVEL samples as `runners-telemetry` events
/// until it goes; the runner keeps one sampler for all its viewers, at the fastest rate any of them asked.
pub async fn telemetry_subscribe<H: Host>(
    f: &H,
    c: &Caller,
    p: TelemetrySubscribe,
) -> Result<TelemetryWatching, Error> {
    let q = crate::exec::queue(f)?;
    let level = telemetry_level(&p.level)?;
    let teller = f.teller();
    let conn = c.conn_id;
    let sink: crate::runners::telemetry::Sink = Box::new(move |data| {
        teller.tell(conn, "runners-telemetry", data, false) == crate::exec::feed::Delivery::Sent
    });
    let watch = q
        .telemetry_watch(
            conn,
            p.runner.as_str(),
            (level, p.ids.clone(), p.every_ms),
            sink,
        )
        .await
        .map_err(disk_error)?;
    Ok(TelemetryWatching {
        watch,
        runner: p.runner,
        level: p.level,
        every_ms: p.every_ms,
    })
}

/// How long a runner has to answer a range.
const RANGE_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// `runners/telemetry/range`: RUNNER's stored history, asked of the runner (it keeps it).
pub async fn telemetry_range<H: Host>(
    f: &H,
    _: &Caller,
    p: TelemetryRange,
) -> Result<TelemetryHistory, Error> {
    // the params are read before the runner is looked up: a cursor of other params is refused first
    let scope = format!(
        "runners/telemetry/range|{}|{}|{}|{}|{}|{}",
        p.runner.as_str(),
        p.level,
        p.ids.join(","),
        p.from,
        p.to,
        p.step_ms
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        TELEMETRY_LIMIT_DEFAULT,
        TELEMETRY_LIMIT_MAX,
        &scope,
    )?;
    let (from, place) = match after_key::<Onward>(&page)? {
        Some((at, place)) if at > p.from && at < p.to => (at, place),
        Some(_) => return Err(cursor_gone()),
        None => (p.from, None),
    };
    // a stepped window holds a known count of points: it is cut before the runner is asked
    let to = match p.step_ms {
        0 => p.to,
        step => {
            p.to.min(from.saturating_add(step.saturating_mul(page.limit as u64)))
        }
    };
    let q = crate::exec::queue(f)?;
    let level = telemetry_level(&p.level)?;
    let rx = q
        .telemetry_range(
            p.runner.as_str(),
            hofr::telemetry::Range {
                level,
                ids: p.ids,
                from,
                to,
                step_ms: p.step_ms,
                // no more over the link than the page can hold, so the runner's own stop is the page's end
                room_bytes: REPLY_BUDGET as u64 / 2,
                points: page.limit as u64,
                place,
            },
        )
        .await
        .map_err(disk_error)?;
    match stund::timeout(RANGE_WITHIN, rx).await {
        Ok(Ok(h)) => {
            // where the next window starts: the first instant that this one left out, else the end of the stepped window
            let end = (to < p.to).then_some(to);
            let (mut h, next) = h.page(page.limit, REPLY_BUDGET / 2, end);
            h.next = next.map(|on| cursor_after(&serde_json::json!(on), &scope));
            Ok(h)
        }
        Ok(Err(_)) => Err(error(
            ErrorCode::Internal,
            format!("the link to {} ended before it answered", p.runner.as_str()),
        )),
        Err(_) => Err(error(
            ErrorCode::Internal,
            format!("{} did not answer within 30 s", p.runner.as_str()),
        )),
    }
}

/// `runners/keys`: job keys to the hub's memory, nowhere else (refused, taking nothing, while the hub can't keep other
/// processes out of its memory); the started attempts waiting for one get it now. The jobs service hears of them by their
/// names, so the queue is told only where it is this process's own.
pub async fn keys<H: Host>(f: &H, _: &Caller, p: KeysParams) -> Result<bool, Error> {
    f.keys_protected().await.map_err(unanswered)??;
    if f.job_keys().is_leased() {
        return Err(error(
            ErrorCode::Internal,
            "the jobs service holds no key: the hub takes them",
        ));
    }
    f.job_keys().take(p.keys.into_pairs());
    if let Ok(q) = crate::exec::queue(f) {
        q.keys_came(crate::clock::wall_secs() as u64)
            .await
            .map_err(super::jobs::owner_error)?;
    }
    Ok(true)
}

/// `runners/keys-held`: the names of the job keys the hub holds, never a value.
pub async fn keys_held<H: Host>(f: &H, _: &Caller, _: Empty) -> Result<KeyNames, Error> {
    Ok(f.job_keys().held())
}

/// `runners/audit`: the graph's `key_sent`, `key_use` and `key_lease` rows (the hub's memory of them when the graph can't be read),
/// of one job or one key when asked.
pub async fn audit<H: Host>(f: &H, _: &Caller, p: AuditParams) -> Result<Audit, Error> {
    let job = p.job.as_ref().map(|j| j.as_str());
    let key = p.key.as_ref().map(|k| k.as_str());
    let rows = match f.key_audit().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("runners: the key audit in the graph: {e}");
            f.job_keys().audit(None, None)
        }
    };
    let scope = format!("runners/audit|{}|{}", job.unwrap_or(""), key.unwrap_or(""));
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        AUDIT_DEFAULT_LIMIT,
        AUDIT_MAX_LIMIT,
        &scope,
    )?;
    // oldest first and only appended to: a row's place in the filtered list is its key
    let rows: Vec<(u64, _)> = rows
        .into_iter()
        .filter(|r| job.is_none_or(|j| r.job == j) && key.is_none_or(|k| r.key.as_str() == k))
        .enumerate()
        .map(|(i, r)| (i as u64, r))
        .collect();
    let (rows, info) = page_vec(rows, &page, &scope, |r| r.0)?;
    Ok(Audit {
        rows: rows.into_iter().map(|(_, r)| r).collect(),
        next: info.next,
        remaining: info.remaining,
    })
}

#[cfg(not(all(unix, not(target_os = "android"))))]
mod off {
    use super::*;

    fn no() -> Error {
        error(
            ErrorCode::Internal,
            "runners are reached over OpenSSH, which this platform doesn't have",
        )
    }

    pub async fn list<H: Host>(f: &H, _: &Caller, _: Empty) -> Result<Runners, Error> {
        Err(no())
    }
    pub async fn probe_host<H: Host>(f: &H, _: &Caller, _: ProbeParams) -> Result<Probed, Error> {
        Err(no())
    }
    pub async fn add<H: Host>(f: &H, _: &Caller, _: AddParams) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn check<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn bench<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn upgrade<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn set<H: Host>(f: &H, _: &Caller, _: SetParams) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn unbench<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn pause<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn switch_local<H: Host>(
        f: &H,
        _: runstav::methods::runners::SwitchParams,
        _: &str,
        _: u64,
    ) -> Result<runstav::methods::runners::Switches, Error> {
        Err(no())
    }
    pub async fn resume<H: Host>(f: &H, _: &Caller, _: ByName) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn feature<H: Host>(f: &H, _: &Caller, _: FeatureParams) -> Result<Runner, Error> {
        Err(no())
    }
    pub async fn remove<H: Host>(f: &H, _: &Caller, _: RemoveParams) -> Result<Removed, Error> {
        Err(no())
    }
}

#[cfg(not(all(unix, not(target_os = "android"))))]
pub use off::*;

/// Project ID's send mode as the settings say it now (`runners.send`, its project-local value first), as a word.
async fn send_of<H: Host>(f: &H, id: &str) -> Result<String, Error> {
    Ok(f.setting(&[id.to_string()], HandlerSetting::Send)
        .await
        .map_err(unanswered)?
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "heavy".into()))
}

/// `jobs/move`: a waiting job pinned to a machine, a running one left running. The user's connection always may; an
/// agent's session needs the matrix's `job.move`. The job's record and one WARN line name who did it.
pub async fn job_move<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: MoveJobParams,
) -> Result<JobMoved, Error> {
    use super::queue::Moved;
    let by = super::controls::gate_control(f, call, norn::matrix::Action::JobMove).await?;
    let machine = p.machine.as_str();
    if machine == "auto"
        || machine
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(invalid_at(
            villa::Error::invalid("local or a runner's name, with no spaces"),
            "machine",
        ));
    }
    let to = super::queue::Machine::parse(Some(machine));
    let id = p
        .job
        .as_str()
        .strip_prefix("job:")
        .unwrap_or(p.job.as_str());
    let moved = f.exec().move_job(id, to, &by).await.map_err(|e| {
        let at = if e.message().starts_with("no job") {
            "job"
        } else {
            "machine"
        };
        invalid_at(e, at)
    })?;
    Ok(match moved {
        Moved::Requeued => JobMoved {
            moved: true,
            said: format!("job {id} waits for {machine}"),
        },
        Moved::Same => JobMoved {
            moved: false,
            said: format!("job {id} is on {machine} already"),
        },
        Moved::Running(on) => {
            if !p.restart {
                return Err(super::controls::running_move_refusal(id, &on, machine));
            }
            f.exec()
                .restart_on(id, super::queue::Machine::parse(Some(machine)), &by)
                .await
                .map_err(|e| invalid_at(e, "machine"))?;
            JobMoved {
                moved: true,
                said: format!("job {id} is stopped on {on} and queued again on {machine}"),
            }
        }
    })
}

/// `jobs/force`: a waiting job started past the soft holds of the machines. The user's connection always may; an
/// agent's session needs the matrix's `job.force`. The job's record and one WARN line name who did it.
pub async fn job_force<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: ForceParams,
) -> Result<JobForced, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::JobForce).await?;
    let id = p
        .job
        .as_str()
        .strip_prefix("job:")
        .unwrap_or(p.job.as_str());
    f.exec()
        .force_job(id, &by)
        .await
        .map_err(|e| invalid_at(e, "job"))?;
    Ok(JobForced {
        job: id.to_string(),
        by,
    })
}

/// `jobs/pause`: a queued job held, a running one frozen. The user's connection always may; an agent's session needs
/// the matrix's `job.force`. One WARN line names who did it.
pub async fn job_pause<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: PauseParams,
) -> Result<JobPaused, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::JobForce).await?;
    let id = p
        .job
        .as_str()
        .strip_prefix("job:")
        .unwrap_or(p.job.as_str());
    tracing::warn!("runners: job {id} paused by {by}");
    let now = f
        .exec()
        .pause_job(id, &by)
        .await
        .map_err(|e| invalid_at(e, "job"))?;
    Ok(JobPaused {
        job: id.to_string(),
        by,
        now,
    })
}

/// `jobs/resume`: a paused job queued again, or its frozen attempt let go on.
pub async fn job_resume<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: PauseParams,
) -> Result<JobPaused, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::JobForce).await?;
    let id = p
        .job
        .as_str()
        .strip_prefix("job:")
        .unwrap_or(p.job.as_str());
    tracing::warn!("runners: job {id} resumed by {by}");
    let now = f
        .exec()
        .resume_job(id)
        .await
        .map_err(|e| invalid_at(e, "job"))?;
    Ok(JobPaused {
        job: id.to_string(),
        by,
        now,
    })
}

/// `jobs/priority`: the live jobs of a job id, or of a check's tag, at a new scheduler priority. The user's connection
/// always may; an agent's session needs the matrix's `job.move`.
pub async fn job_priority<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: PriorityParams,
) -> Result<Reprioritized, Error> {
    let by = super::controls::gate_control(f, call, norn::matrix::Action::JobMove).await?;
    let Some(word) = runstav::methods::runners::CheckPriority::parse(p.priority.as_str()) else {
        return Err(invalid_at(
            villa::Error::invalid("urgent, gate, author or background"),
            "priority",
        ));
    };
    let job = p.job.as_ref().map(|j| {
        j.as_str()
            .strip_prefix("job:")
            .unwrap_or(j.as_str())
            .to_string()
    });
    let tag = p.tag.as_ref().map(|t| t.as_str().to_string());
    if job.is_some() == tag.is_some() {
        return Err(invalid_at(
            villa::Error::invalid("give a job or a tag, not both and not neither"),
            "job",
        ));
    }
    let jobs = f
        .exec()
        .reprioritize(job, tag, word.number())
        .await
        .map_err(|e| invalid_at(e, "job"))?;
    if jobs.is_empty() {
        return Err(invalid_at(
            villa::Error::invalid("no live job carries that name"),
            "job",
        ));
    }
    tracing::warn!(
        "runners: jobs {} at {} by {by}",
        jobs.join(", "),
        word.name()
    );
    Ok(Reprioritized {
        jobs,
        priority: word.name().to_string(),
        by,
    })
}

/// `jobs/project-send`: a project's send mode, in its project-local settings (kept across a restart). The user's
/// connection always may; an agent's session needs the matrix's `job.send-mode`.
pub async fn project_send<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: ProjectSendParams,
) -> Result<ProjectSend, Error> {
    // the hub judges first, so a refused caller learns nothing, not even which projects exist; the write below judges
    // again in its own call
    super::controls::gate_control(f, call, norn::matrix::Action::JobSendMode).await?;
    let mode = p.mode.into_inner();
    if super::queue::SendMode::parse(&mode).is_none() {
        return Err(invalid_at(
            villa::Error::invalid(format!("{mode:?} is not a send mode: all, heavy or none")),
            "mode",
        ));
    }
    let projects = crate::exec::projects(f).await?;
    let id = projects
        .find(p.project.as_str())
        .await
        .map_err(|e| invalid_at(e, "project"))?;
    let folders = projects.checkouts(&id).await;
    // the hub judges, writes and tells the queue in one call
    let by = f
        .set_send_mode(call, folders, mode.clone())
        .await
        .map_err(unanswered)??;
    tracing::warn!("runners: project {} send mode set to {mode} by {by}", id.0);
    Ok(ProjectSend {
        project: id.0,
        send: mode,
        by,
    })
}

#[cfg(test)]
mod page_tests {
    use super::*;

    /// [D] pure: of 100,000 items an answer has a page, the biggest first, and the pages give each item once.
    #[test]
    fn many_disk_items_answer_pages_biggest_first() {
        let items: Vec<(u64, String)> = (0..100_000u64)
            .map(|i| (i % 977, format!("cache:{i:06}")))
            .collect();
        fn key(i: &(u64, String)) -> (u64, &String) {
            (i.0, &i.1)
        }
        let (first, next) = biggest_first(&items, key, 0);
        assert_eq!((first.len(), next), (256, Some(256)));
        assert!(first.windows(2).all(|w| w[0].0 >= w[1].0));
        assert_eq!(first[0].0, 976);
        let mut seen = std::collections::BTreeSet::new();
        let mut offset = 0;
        loop {
            let (page, next) = biggest_first(&items, key, offset);
            assert!(page.len() <= 256);
            seen.extend(page.iter().map(|i| i.1.clone()));
            match next {
                Some(n) => offset = n,
                None => break,
            }
        }
        assert_eq!(seen.len(), 100_000);
        assert_eq!(biggest_first(&items, key, u32::MAX).0.len(), 0);
    }
}
