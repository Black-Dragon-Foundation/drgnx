//! What each runner must keep on its disk, as the hub tells it: its pins (the `pins` frame), the disk policy it is owed and
//! the results that jobs start from ([`Queue::send_results`]).

use super::*;

impl Queue {
    /// What RUNNER's disk must keep: active, what its open attempts use (their folders, slots and build dirs); pinned,
    /// the slots the queued jobs will check out (§4.8), and the user's pins ([`super::disk::DiskRegister::pins_for`]).
    pub(super) fn disk_pins(st: &mut Core, runner: &str) -> forseti::disk::Pins {
        let mut running = BTreeSet::new();
        let mut needed = BTreeSet::new();
        for j in st.store.live_arcs() {
            let id = &j.id;
            let sid = j
                .input
                .is_some()
                .then(|| sleipnir::sync::slot::SlotFamily::of(&j.spec).id());
            // the artifacts a job names are kept while it is queued (pinned) or running (active), in the role's partition
            let arts: Vec<String> = j
                .spec
                .artifacts
                .iter()
                .flat_map(|u| {
                    forseti::artifact::item_ids(
                        j.spec.project.as_str(),
                        &u.kind,
                        j.spec.role,
                        &u.key,
                    )
                })
                .collect();
            // the toolchain its pool folders are keyed by (an image artifact's key or a pulled image's platform digest):
            // the runner keeps the warm folders of a toolchain a live job names, and takes those of any other first
            let toolchain = j
                .spec
                .derived
                .toolchain
                .as_ref()
                .map(|t| format!("{}{t}", sleipnir::sync::outputs::TOOLCHAIN_PIN));
            match st.attempts.current(id) {
                Some((n, a)) if a.runner == runner && a.state.open() => {
                    running.extend(arts);
                    running.extend(toolchain);
                    // the caches it mounts are kept while it runs, whatever their budget says
                    running.extend(sleipnir::sync::cache::mounted_item_ids(
                        &j.spec,
                        &format!("{id}.{n}"),
                    ));
                    running.insert(format!("jobs/{id}.{n}"));
                    if let Some(sid) = sid {
                        running.insert(format!("slot:{sid}"));
                        running.insert(format!("build:{sid}"));
                    }
                }
                _ if j.phase.queued() => {
                    needed.extend(arts);
                    needed.extend(toolchain);
                    needed.extend(sid.map(|s| format!("slot:{s}")))
                }
                _ => {}
            }
        }
        // the measured cost of each artifact copy there, from the artifact table (its one holder): the runner's plan values
        // the copy by it in place of a prior
        let costs = astore::on(&st.store, runner)
            .into_iter()
            .filter_map(|(k, _)| {
                let row = astore::row(&st.store, &k.project, &k.key, k.variant)?;
                (row.cost_s > 0.0).then(|| {
                    let id = forseti::artifact::item_id(
                        k.variant,
                        &k.project,
                        &forseti::ArtifactKey(k.key.clone()),
                    );
                    (id, row.cost_s.round() as u64)
                })
            })
            .collect();
        st.disk.pins_for(runner, &needed, &running, costs)
    }

    /// RUNNER hears its pins, once it said hello on its current link (before, it can't read them).
    pub(super) fn send_pins(st: &mut Core, runner: &str) {
        if st
            .runners
            .get(runner)
            .is_none_or(|r| r.hello_link != r.session.id())
        {
            return;
        }
        let pins = Self::disk_pins(st, runner);
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::Pins { pins });
        }
        Self::send_results(st, runner);
    }

    /// RUNNER hears the policy it is owed after its report REP: the hub's for its disk, when the runner keeps another.
    pub(super) fn send_policy(st: &mut Core, runner: &str, rep: &forseti::disk::DiskReport) {
        let Some(policy) = st.disk.policy_owed(runner, rep) else {
            return;
        };
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::DiskPolicy {
                hash: policy.hash.clone(),
                policy: Box::new(policy),
            });
        }
    }

    /// Every runner hears its pins: a job entered the queue or ended, so what each must keep changed (placement spec
    /// §7.2).
    pub(super) fn send_pins_all(st: &mut Core) {
        let runners: Vec<String> = st.runners.keys().cloned().collect();
        for runner in runners {
            Self::send_pins(st, &runner);
        }
    }
}
