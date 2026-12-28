//! The words of a wait: why a job waits ([`WaitReason`]), how an input is made present, and why it can't be, as text.
//! Pure functions of the state types; split from `mod.rs` so that file stays under the size standard.

use super::super::job::Class;
use forseti::{Os, WaitReason};

/// Why a runner turned a health check's canary down, in the words the check's result carries ("on battery").
pub(in crate::runners) fn turned_down_words(r: &WaitReason) -> String {
    match r {
        WaitReason::OnBattery => "on battery".into(),
        other => wait_text(other),
    }
}

/// A machine's role, mode and controller state in words, from its `state` frame F: `shared`, `away`, `filling` or
/// `holding: memory pressure 1.4 % is over the away target 1 %` (the allocator design, 5.6).
pub(super) fn frame_control(
    f: &forseti::control::StateFrame,
) -> runstav::methods::runners::MachineControl {
    use forseti::control::State;
    let why = |r: &forseti::control::Reason| wait_text(&r.wait_reason(f.mode));
    let state = match &f.state {
        State::Fill => "filling".to_string(),
        State::Hold(r) => format!("holding: {}", why(r)),
        State::Slow { reason, .. } => format!("slowing: {}", why(reason)),
        State::Shed { reason, job, .. } => format!("shedding job {job}: {}", why(reason)),
        State::Freeze { reason, job, .. } => format!("freezing job {job}: {}", why(reason)),
    };
    runstav::methods::runners::MachineControl {
        role: match f.role {
            forseti::MachineRole::Dedicated => "dedicated",
            forseti::MachineRole::Shared => "shared",
        }
        .to_string(),
        mode: mode_word(f.mode).to_string(),
        state,
    }
}

/// The terms of a `state` frame F's free for jobs.
pub(super) fn frame_terms(
    f: &forseti::control::StateFrame,
) -> runstav::methods::runners::FreeTermsLine {
    runstav::methods::runners::FreeTermsLine {
        avail_mib: f.terms.avail_mib,
        floor_mib: f.terms.floor_mib,
        reserve_mib: f.terms.reserve_mib,
        owed_mib: f.terms.owed_mib,
    }
}

/// A machine's mode in words.
fn mode_word(m: forseti::ceiling::Mode) -> &'static str {
    match m {
        forseti::ceiling::Mode::Present => "present",
        forseti::ceiling::Mode::Away => "away",
    }
}

/// The words a waiting job shows.
pub fn wait_text(r: &WaitReason) -> String {
    match r {
        WaitReason::Needs(j) => format!("waits for job {j}"),
        WaitReason::Behind(p) => format!("behind priority {} work", p.number()),
        WaitReason::NoRoom { need_mib, free_mib } => {
            format!("needs {need_mib} MiB of memory; {free_mib} MiB is free for jobs")
        }
        WaitReason::OverCeiling {
            need_mib,
            used_mib,
            ceiling_mib,
        } => format!(
            "needs {need_mib} MiB; the jobs there take {used_mib} MiB, and the machine's ceiling for jobs is {ceiling_mib} MiB"
        ),
        WaitReason::HeadProtection(j) => format!("room is kept for job {j}"),
        WaitReason::State { dir, holder } => {
            format!("{} is held by job {holder}", dir.display())
        }
        WaitReason::IslandBusy => "the timing island is busy".into(),
        WaitReason::NoIsland => {
            "its machine has no timing island (a whole-machine run asks for whole_machine)".into()
        }
        WaitReason::DrainWaits => "the machine is draining".into(),
        WaitReason::DesktopUnreachable { .. } => "its runner can't be reached".into(),
        WaitReason::SpillIn { minutes } => format!("may go to a runner in {minutes} min"),
        WaitReason::DiskFloorStop { free_mib, stop_mib } => format!(
            "the disk has {:.1} GB free, at its floor of {:.1} GB: nothing starts until space is free",
            *free_mib as f64 / 1024.0,
            *stop_mib as f64 / 1024.0
        ),
        WaitReason::DiskNeed {
            free_mib,
            need_mib,
            reserved_mib,
            stop_mib,
        } => format!(
            "waits for space: {:.1} GB free, {:.1} GB of it reserved by jobs admitted before it; needs {:.1} GB over the floor of {:.1} GB",
            *free_mib as f64 / 1024.0,
            *reserved_mib as f64 / 1024.0,
            *need_mib as f64 / 1024.0,
            *stop_mib as f64 / 1024.0
        ),
        WaitReason::OnBattery => "this machine is on battery".into(),
        WaitReason::Pressure { what, value, limit } => {
            format!("{what} pressure is {value:.0} % (the limit is {limit:.0} %)")
        }
        WaitReason::Over { what, .. } if *what == forseti::control::CRITICAL_MEMORY => {
            "the machine's memory pressure is critical".into()
        }
        WaitReason::Over {
            what,
            value,
            target,
            mode,
        } => format!(
            "{what} pressure {value:.1} % is over the {} target {target} %",
            mode_word(*mode)
        ),
        WaitReason::Gap { secs } => format!("the next start is in {secs} s"),
        WaitReason::Threads => "every job slot of the machine is in use".into(),
        WaitReason::Busy => "its runner is answering other offers".into(),
        WaitReason::PriorityRoom { prio } => format!(
            "its runner keeps room for a waiting job of priority {prio} (it slowed or froze lower jobs for it)"
        ),
        WaitReason::PausedFirst(j) => {
            format!("waits for the paused job {j} to go on first (memory is short on its machine)")
        }
        WaitReason::BelowFloor {
            need_mib,
            ceiling_mib,
        } => format!(
            "it needs at least {need_mib} MiB; the machine's ceiling for one job is {ceiling_mib} MiB"
        ),
        WaitReason::NoPull => {
            "it fits, but its runner has not asked for a job yet (it settles after a start or answers an offer)".into()
        }
        WaitReason::Trust(why) => why.clone(),
        WaitReason::Pinned(to) => {
            format!("fixed to {to}, which can't take it now (a pin, not a limit of the others)")
        }
        WaitReason::NeedsLogin => "its runner needs a login".into(),
        WaitReason::NeedsKeys => "its runner needs keys".into(),
        WaitReason::CloudCap(why) => why.clone(),
        WaitReason::Benched => "its runner is benched".into(),
        WaitReason::OldProtocol => "its runner speaks an old protocol".into(),
        WaitReason::Unproven => "its runner's health check has not passed yet".into(),
        WaitReason::Unanswered(why) => format!(
            "its runner's health checks got no answer, so its health is not known: {why}"
        ),
        WaitReason::Mode => "the project's send mode keeps it on this machine".into(),
        WaitReason::LightOnly => {
            "the machine takes light jobs only now (its light-only mode); a heavy job waits for its window".into()
        }
        WaitReason::PausedByUser => "paused by user".into(),
        WaitReason::Os(Os::Macos) => "needs a Mac runner".into(),
        WaitReason::Os(Os::Linux) => "needs a Linux machine".into(),
        WaitReason::Features(f) => {
            // a Mac's Homebrew packages are the user's to install (the runner user never writes into Homebrew); its
            // toolchains go into the runner's folder at its next check
            let brew: Vec<&str> = f
                .iter()
                .filter_map(|x| x.strip_prefix("brew:"))
                .map(|x| x.split('@').next().unwrap_or(x))
                .collect();
            let mut hints = vec![];
            if !brew.is_empty() {
                hints.push(format!("on the Mac, brew install {}", brew.join(" ")));
            }
            if f.iter().any(|x| x.starts_with("tool:")) {
                hints.push("`drgnx runner check` on the Mac installs the toolchains".to_string());
            }
            if hints.is_empty() {
                // one machine's refusal: what it lacks ("no /dev/kvm"), the machine named beside it
                let words: Vec<String> = f.iter().map(|x| forseti::place::feature_words(x)).collect();
                format!("no {}", words.join(", "))
            } else {
                format!("no machine has {}: {}", f.join(", "), hints.join("; "))
            }
        }
        WaitReason::Matrix => "the matrix keeps it on this machine".into(),
        WaitReason::AwaitingConfirm => "its runner waits for your confirm".into(),
        WaitReason::NoRunner => "no machine may take it".into(),
        WaitReason::NotRegistered(why) => why.clone(),
        WaitReason::NotAllowed(needs) => needs
            .iter()
            .map(|n| n.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        WaitReason::MergeWaiting { output } => {
            format!("the folder of its `{output}` output waits for a merge")
        }
        WaitReason::OutputBusy { output } => {
            format!("every build folder of its `{output}` output is held by a running job")
        }
        WaitReason::ResultGone { name, why } => {
            format!("the result {name} that it starts from is gone ({}): its build runs again", why.text())
        }
        WaitReason::ResultOfOtherTree { name } => {
            format!("the result {name} that it starts from was built from other files")
        }
        WaitReason::ResultOn(machine) => format!("its build's result is on {machine}"),
        WaitReason::OutputsUnreadable { output } => {
            format!("its runner could not read the record of its `{output}` output's folders (a disk fault)")
        }
        WaitReason::DiskReadOnly => {
            "the runner's work disk went read-only (a remount after errors): it waits".into()
        }
        WaitReason::InputsMaking { machine, inputs } => {
            let each: Vec<_> = inputs
                .iter()
                .map(|(name, w)| (name.clone(), Some(w.clone())))
                .collect();
            inputs_text(machine, &each)
        }
        WaitReason::InputUnreachable { name, why } => {
            format!("its input {name} can't be made: {}", unreach_text(why))
        }
        WaitReason::InputEvicted { name, machine } => {
            format!("its input {name} was evicted on {machine}; it is made again")
        }
        WaitReason::StoreBehind { depth, age_ms } => format!(
            "the hub's job store is behind ({depth} writes wait, the oldest for {} s): no new start until it catches up",
            age_ms / 1000
        ),
        // the machine is named beside it; the limit is a time of the clock, so the words say the longest wait
        WaitReason::LastAttempt { .. } => format!(
            "waits until its last attempt has ended there ({} minutes at most)",
            super::super::attempts::LAST_ATTEMPT_WAIT_S / 60
        ),
        WaitReason::LogAside => {
            "waits until the hub has put the log of its last attempt aside".into()
        }
        WaitReason::DiskLimit {
            running,
            limit,
            kept_mib: 0,
        } => format!(
            "the disk limit: {running} disk jobs of its priority or higher run or wait for a place, and the disk takes \
             {limit} well at one time (never under {}: with fewer, jobs take longer in all); it starts when a place is \
             free that no more urgent disk job waits for",
            forseti::disk_learn::LOWEST_LIMIT
        ),
        WaitReason::DiskLimit { kept_mib, .. } => format!(
            "{kept_mib} MiB are kept for a more urgent disk job that waits for the disk limit; it starts when it fits \
             beside them, or when that job starts"
        ),
    }
}
/// A job is held on MACHINE until EACH input is there: its name, and its way when it is known.
pub(in crate::runners) fn inputs_text(
    machine: &str,
    each: &[(String, Option<forseti::Way>)],
) -> String {
    let each: Vec<String> = each
        .iter()
        .map(|(name, way)| match way {
            Some(w) => format!("{name} {}", way_text(w)),
            None => name.clone(),
        })
        .collect();
    format!(
        "held on {machine} until its inputs are there: {}",
        each.join("; ")
    )
}

/// How one input is made present, in words.
fn way_text(w: &forseti::Way) -> String {
    let mins = |s: f64| (s / 60.0).ceil().max(1.0);
    match w {
        forseti::Way::Present => "is there".into(),
        forseti::Way::Copying {
            from,
            done,
            total,
            eta_s,
        } => format!(
            "is copied from {from} ({} of {} MiB, about {:.0} min)",
            done >> 20,
            total >> 20,
            mins(*eta_s)
        ),
        forseti::Way::Building { job, eta_s } => {
            format!("is built by job {job} (about {:.0} min)", mins(*eta_s))
        }
        forseti::Way::Waiting { job, on } => {
            format!("is copied once job {job} on {on} has built it")
        }
    }
}

/// TEXT, a wait for something that the user allows, with what is LOST: the allow-list that cannot be read, so a person sees
/// why an entry that was there does not count.
pub(super) fn with_lost(text: String, lost: Option<&str>) -> String {
    match lost {
        Some(says) => format!("{text}; {says}"),
        None => text,
    }
}

/// Why an input can't be made present, in words. The command that ends a refusal is its class's ([`unreach_class`]),
/// which the refusal's words add once (`job::render::refusal`).
fn unreach_text(u: &forseti::Unreach) -> String {
    match u {
        forseti::Unreach::NoGrant { feature, lost, .. } => with_lost(
            format!("its build needs {feature}, not granted"),
            lost.as_deref(),
        ),
        forseti::Unreach::NoAllow {
            class, value, lost, ..
        } => with_lost(
            format!("{value} is not on the project's {class} list"),
            lost.as_deref(),
        ),
        forseti::Unreach::TrustForbids { machine, trust } => {
            format!("{machine} ({trust}) may not hold it")
        }
        forseti::Unreach::BuildFails { job, error } => {
            format!("its build (job {job}) failed for this tree: {error}")
        }
        forseti::Unreach::NoRoom {
            machine,
            need,
            free,
        } => format!(
            "{machine} has room for {} MiB more, it needs {} MiB",
            free >> 20,
            need >> 20
        ),
        forseti::Unreach::NoSource => "no machine holds it and none may build it".into(),
        forseti::Unreach::CantStart { machine, why } => {
            format!("{machine} can't start its build now: {}", wait_text(why))
        }
    }
}

/// How a machine's refusal for input reason U ends.
pub(super) fn unreach_class(u: &forseti::Unreach) -> Class {
    match u {
        forseti::Unreach::NoGrant { command, .. } | forseti::Unreach::NoAllow { command, .. } => {
            Class::NeedsUser(command.clone())
        }
        // the light-only rule ends with the laptop's heavy mode, the battery with mains power, memory when it frees
        forseti::Unreach::NoRoom { .. } | forseti::Unreach::CantStart { .. } => Class::Transient,
        forseti::Unreach::TrustForbids { .. }
        | forseti::Unreach::BuildFails { .. }
        | forseti::Unreach::NoSource => Class::Never,
    }
}
