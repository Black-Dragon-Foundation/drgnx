//! The queue's side of artifacts across machines (artifact placement spec §5.3, §6, §12). The copies' states are the
//! artifact store's ([`crate::runners::artifact`]): the queue feeds it events and carries out its effects.
//!
//! - **Placement costs the inputs.** Each candidate machine's cost of making every input present there
//!   ([`forseti::place::inputs::make_all`]) is time it waits before its start; a machine where an input can't be made is
//!   refused with the typed reason ([`WaitReason::InputUnreachable`]).
//! - **The consumer is held, never ended, for an input.** On the machine the pick chose, every input not there gets its
//!   way (a build there, or a copy from another machine through the hub), and the job is held there
//!   ([`Held::Inputs`]) until each is present. Each tick looks at the held jobs again: a way that went is replaced by
//!   the next best one; a build that failed ends the consumer, naming it.
//! - **The runner's word.** Its hello's inventory, its `committed`, `evicting` and `evicted` frames become the copies'
//!   events, read only from its current link: a frame of a link a newer one replaced is old news.
//! - **Copies.** A copy is relayed by the hub in chunks ([`Relay`]); the relay lives only while the links do, and a
//!   restart ends it (the next plan makes the input again).

use super::*;
use crate::runners::artifact::copy::{Item, Out, Relay};
use crate::runners::artifact::{
    self as art_mod, CopyFailure, CopyId, CopyState, Effect as CEffect, Event as CEvent, GoneWhy,
    RestartStep, Variant,
};
use forseti::place::inputs::{self as cost, CopyView, Cost, InputCtx, InputView};
use forseti::{ArtifactUse, Unreach, Way};
use runstav::methods::runners::NeedsUser;

/// One input of a consumer on one machine: what it uses, the variant that serves it there, whether the consumer may
/// build that variant, and how the cost reads it.
pub(super) struct Input {
    pub(super) u: ArtifactUse,
    pub(super) variant: Variant,
    pub(super) own: bool,
    pub(super) view: InputView,
}

/// The first 12 digits of KEY.
fn short(key: &str) -> &str {
    &key[..key.len().min(12)]
}

/// The letters and digits of S: a runner takes job ids of those only.
fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// The id of the build of PROJECT's KEY in VARIANT on MACHINE: one per artifact and machine, so a restart finds it again.
pub fn build_id(project: &str, key: &str, variant: Variant, machine: &str) -> String {
    format!(
        "art{}{}{}{}",
        short(key),
        variant.name(),
        alnum(machine),
        alnum(project)
    )
}

/// The copy of consumer Q's input I on machine M.
fn copy_id(q: &QJob, i: &Input, m: &str) -> CopyId {
    CopyId {
        project: q.spec.project.0.clone(),
        key: i.u.key.0.clone(),
        variant: i.variant,
        machine: m.into(),
    }
}

impl Queue {
    /// Whether runner M said hello on its current link and is heard ([`Remote::up`]).
    pub(super) fn is_up(st: &Core, m: &str) -> bool {
        st.runners.get(m).is_some_and(Remote::up)
    }

    /// Each artifact job J uses, and the one a build makes, has its row from now on (a row it has keeps its digest and
    /// pins; its trust goes up to J's).
    pub(super) fn ensure_rows(st: &mut Core, j: &QJob, now: u64) {
        let p = j.spec.project.0.clone();
        let row = |key: &str, kind: &str, use_: &str| astore::ArtifactRow {
            project: p.clone(),
            key: key.into(),
            variant: forseti::artifact::variant_of(kind, j.spec.role),
            kind: kind.into(),
            use_: use_.into(),
            digest: None,
            bytes: 0,
            cost_s: 0.0,
            trust: j.spec.trust,
            pins: BTreeSet::new(),
            last_used: now,
        };
        let mut rows: Vec<astore::ArtifactRow> = j
            .spec
            .artifacts
            .iter()
            .map(|u| row(&u.key.0, &u.kind, &u.use_))
            .collect();
        if let (Some(key), Some(b)) = (&j.builds, &j.spec.derived.build) {
            rows.push(row(key, &b.kind, ""));
        }
        for r in rows {
            if let Err(e) = astore::ensure(&mut st.store, &r) {
                tracing::warn!("runners: artifact {}: {}", r.key, e.message());
            }
        }
    }

    /// The inputs of a job of SPEC as machine M reads them: for each artifact, the variant that serves it (the first
    /// that is present on a machine that is up, else the one the job builds), and the copies of it on machines that are
    /// up, but a source whose copy gave a wrong digest (its row's `suspect` mark).
    pub(super) fn inputs_on(st: &Core, spec: &JobSpec, m: &str) -> Vec<Input> {
        let p = &spec.project.0;
        spec.artifacts
            .iter()
            .map(|u| {
                let own = forseti::artifact::variant_of(&u.kind, spec.role);
                let copies_of = |v: Variant| -> Vec<(String, CopyState)> {
                    astore::copies(&st.store, p, &u.key.0, v)
                        .into_iter()
                        .filter(|(at, c)| Self::is_up(st, at) && (at == m || !c.suspect()))
                        .collect()
                };
                let variant = forseti::artifact::serving(&u.kind, spec.role)
                    .iter()
                    .copied()
                    .find(|v| {
                        copies_of(*v)
                            .iter()
                            .any(|(_, c)| matches!(c, CopyState::Present { .. }))
                    })
                    .unwrap_or(own);
                let row = astore::row(&st.store, p, &u.key.0, variant);
                let bytes = row.as_ref().map_or(0, |r| r.bytes);
                let build_s = Self::build_s(st, u, m);
                let copies = copies_of(variant)
                    .into_iter()
                    .filter_map(|(at, c)| {
                        let v = match c {
                            CopyState::Present { .. } => CopyView::Present,
                            CopyState::Building { .. } => CopyView::Building { eta_s: build_s },
                            CopyState::Copying {
                                from,
                                offset,
                                total,
                                ..
                            } => CopyView::Copying {
                                eta_s: total.saturating_sub(offset) as f64
                                    / cost::relay_bps(&st.learned, &from, &at),
                                from,
                            },
                            _ => return None,
                        };
                        Some((at, v))
                    })
                    .collect();
                Input {
                    u: u.clone(),
                    variant,
                    own: variant == own,
                    view: InputView {
                        name: u.name.clone(),
                        bytes,
                        digest_known: row.is_some_and(|r| r.digest.is_some()),
                        copies,
                    },
                }
            })
            .collect()
    }

    /// How long a build of U takes on M, seconds: its history there, else the default.
    fn build_s(st: &Core, u: &ArtifactUse, m: &str) -> f64 {
        u.build
            .as_ref()
            .map_or(st.settings_of(m, None).history.default_minutes, |b| {
                st.expected_on(b, m).minutes
            })
            * 60.0
    }

    /// Why M may not build PROJECT's image from the tree, which reaches the network (placement spec, decision 2; none: it
    /// may), with the command that ends it. It may with M's own grant for the project (this machine's `runner feature
    /// local`, a runner's `runner feature M`), or with the project's one consent (`jobs allow P build-net mine`) when M
    /// is the user's own (`mine`; this machine is). The runner's own `runner.conf` saying `build-net = "off"` (its probe's
    /// `build-net-off`) wins over both.
    pub(super) fn build_net_refusal(st: &Core, m: &str, project: &ProjectId) -> Option<Unreach> {
        let r = st.runners.get(m);
        let refuse = |command: String, lost: Option<String>| {
            Some(Unreach::NoGrant {
                feature: "build-net".into(),
                machines: vec![m.into()],
                command,
                lost,
            })
        };
        if r.is_some_and(|r| r.features.iter().any(|f| f == "build-net-off")) {
            return refuse(
                format!("remove `build-net = \"off\"` from the [features] of {m}'s runner.conf"),
                None,
            );
        }
        let entry = (Feature::BuildNet, project.clone());
        let own = if m == LOCAL {
            st.local_enabled.contains(&entry)
        } else {
            r.is_some_and(|r| r.r.enabled.contains(&entry))
        };
        let mine = m == LOCAL || r.is_some_and(|r| r.r.trust == RunnerTrust::Mine);
        if own || (mine && st.allow.allowed(project, "build-net", "mine")) {
            return None;
        }
        if mine {
            refuse(
                format!("drgnx jobs allow {project} build-net mine"),
                st.allow.lost(project, "build-net"),
            )
        } else {
            refuse(
                format!("drgnx runner feature {m} build-net on --project {project}"),
                None,
            )
        }
    }

    /// Why a build of input I may not run on M at AT (none: it may): it serves another variant, nothing says how to build
    /// it, it pulls a digest the project's `image` list lacks, M has no runner, M lacks a feature the build needs for its
    /// project (an image needs podman; one built from the tree needs build-net there, [`Self::build_net_refusal`]), or
    /// M can't start it now ([`Self::start_refusal`]). Q: the consumer.
    fn may_build(
        &self,
        st: &Core,
        i: &Input,
        q: &QJob,
        m: &str,
        at: Option<u64>,
    ) -> Option<Unreach> {
        let Some(b) = i.u.build.as_ref().filter(|_| i.own) else {
            return Some(Unreach::NoSource);
        };
        let project = &q.spec.project;
        // a build that ended `Red` (not infra) there on this tree fails the same again, so it is not entered again for it
        // (c53: a Red build ran 5 times in 2 minutes, once for each new consumer)
        let job = build_id(&project.0, &i.u.key.0, i.variant, m);
        if let Some(error) = Self::red_for(st, q, &i.u, &job) {
            return Some(Unreach::BuildFails { job, error });
        }
        // a pull (a base image, or a registry's image for the key): only a digest the project allows. A tree in no
        // registered project (its id empty) has no allow-lists to key on: as `not_allowed` does for its jobs, the hub
        // leaves its pull to the runner's check against the list the build carries
        if *project != ProjectId::default()
            && let Some(ib) = b.derived.build.as_ref().and_then(|ab| ab.image.as_ref())
            && let Some(d) = ib.digest.as_deref()
            && !st.allow.image_allowed(project, d, ib.index.as_deref())
        {
            return Some(Unreach::NoAllow {
                class: "image".into(),
                value: d.into(),
                command: format!("drgnx jobs allow {project} image {d}"),
                lost: st.allow.lost(project, "image"),
            });
        }
        // a build runs on a runner (this machine's own included): no runner, no build there
        let Some(r) = st.runners.get(m) else {
            return Some(Unreach::NoSource);
        };
        let have = place::advertised(&r.features, &r.r.enabled, project, r.r.trust);
        let image = b.derived.build.as_ref().filter(|ab| ab.kind == "image");
        let mut need = b.features.clone();
        // an image build needs podman there, as its probe says (a probe not in yet says nothing)
        if image.is_some() && r.probed {
            need.push("podman".into());
        }
        if let Some(f) = need.iter().find(|f| !have.iter().any(|h| h == *f)) {
            let command = if f == "podman" {
                "drgnx doctor".to_string()
            } else {
                format!("drgnx runner feature {m} {f} on --project {project}")
            };
            return Some(Unreach::NoGrant {
                feature: f.clone(),
                machines: vec![m.into()],
                command,
                lost: None,
            });
        }
        let from_tree =
            image.is_some_and(|ab| ab.image.as_ref().is_none_or(|i| i.digest.is_none()));
        if from_tree && let Some(u) = Self::build_net_refusal(st, m, project) {
            return Some(u);
        }
        self.start_refusal(st, b, m, at)
    }

    /// Why build B can't start on M at AT, by the admission facts the hub holds (none: it can), read from their owners
    /// at the look: this machine's light-only rule (a heavy build waits for its heavy mode, [`LocalRunner::heavy_mode_at`];
    /// with no time, it waits), its battery rule (on battery, as its last `ready` says, without `battery_ok`), and
    /// memory (B's minimum beyond M's last room, as [`Queue::candidates`] judges any job).
    fn start_refusal(&self, st: &Core, b: &JobSpec, m: &str, at: Option<u64>) -> Option<Unreach> {
        let cant = |why: WaitReason| {
            Some(Unreach::CantStart {
                machine: m.into(),
                why,
            })
        };
        if m == LOCAL && b.heavy() && at.is_none_or(|now| !self.local.heavy_mode_at(now)) {
            return cant(WaitReason::LightOnly);
        }
        let rd = st.runners.get(m).and_then(|r| r.ready.as_ref())?;
        let (battery_ok, _) = self.local.switches();
        if m == LOCAL && rd.on_battery && !battery_ok {
            return cant(WaitReason::OnBattery);
        }
        // its memory and disk are the runner's word (its last state), as a hint
        if let Some(why) = Self::hint_refusal(Some(rd), None, u64::from(b.disk_gib) * 1024) {
            return cant(why);
        }
        let free = rd.state.free_for_jobs_mib;
        if free < b.mem_mib.min as i64 {
            return cant(WaitReason::NoRoom {
                need_mib: b.mem_mib.min,
                free_mib: free,
            });
        }
        None
    }

    /// What M may keep more (its last disk report's free bytes) and what is reserved there (the copies and builds in
    /// flight to it), for the cost.
    fn room_of(st: &Core, m: &str) -> (BTreeMap<String, u64>, BTreeMap<String, u64>) {
        let mut room = BTreeMap::new();
        if let Some(free) = st
            .disk
            .machine(m)
            .and_then(|d| d.report.as_ref())
            .map(|r| r.free)
        {
            room.insert(m.to_string(), free);
        }
        let reserved: u64 = astore::on(&st.store, m)
            .into_iter()
            .filter(|(_, c)| matches!(c, CopyState::Building { .. } | CopyState::Copying { .. }))
            .filter_map(|(k, _)| astore::row(&st.store, &k.project, &k.key, k.variant))
            .map(|r| r.bytes)
            .sum();
        let reserved = BTreeMap::from([(m.to_string(), reserved)]);
        (room, reserved)
    }

    /// The last error line of build JOB of U when it ended red on the inputs that consumer Q gives it (none: it did not). An
    /// artifact's key does not hold every file its build may read, so a red end on another tree says nothing of Q's.
    fn red_for(st: &Core, q: &QJob, u: &ArtifactUse, job: &str) -> Option<String> {
        let reds = st.store.red_ends(job);
        if reds.is_empty() {
            return None;
        }
        // the inputs that `build_submit` gives it: a fetch's are the files it names
        let fetch = (u.build.as_ref())
            .and_then(|b| b.derived.build.as_ref())
            .filter(|ab| ab.kind == "fetch");
        let input = match (st.frozen(q), fetch) {
            (Some(f), Some(ab)) => Some(f.fetch_input_key(&ab.key.0).to_owned()),
            (Some(f), None) => Some(f.input_key.clone()),
            (None, _) => None,
        };
        let red = reds.into_iter().find(|r| r.input == input)?;
        Some(red.error)
    }

    /// Whether build JOB is at a red end now, on any tree.
    fn ended_red(st: &Core, job: &str) -> bool {
        st.store.verdict(job) == Some(forseti::Verdict::Red)
    }

    /// INPUTS of job Q costed on M at AT: each input's cost, or the first reason one can't be made; then all of
    /// them together (a group of copies shares M's link; they must fit together). A build elsewhere, then a copy, may
    /// run on any of the user's own runners that is up and ready (a benched or draining one takes no build).
    fn cost_on(
        &self,
        st: &Core,
        q: &QJob,
        inputs: &[Input],
        m: &str,
        at: Option<u64>,
    ) -> (Vec<Cost>, Result<f64, (String, Unreach)>) {
        let (room, reserved) = Self::room_of(st, m);
        let by_name: BTreeMap<&str, &Input> =
            inputs.iter().map(|i| (i.view.name.as_str(), i)).collect();
        let may_build = |v: &InputView, m: &str| {
            by_name
                .get(v.name.as_str())
                .and_then(|i| self.may_build(st, i, q, m, at))
        };
        let machines: Vec<String> = st
            .runners
            .iter()
            .filter(|(n, r)| {
                r.r.trust == RunnerTrust::Mine
                    && Self::is_up(st, n)
                    && st.state_of(n) == Some(RunnerState::Ready)
                    // no build or copy is made on a machine the user paused
                    && !self.paused_in(st, n)
            })
            .map(|(n, _)| n.clone())
            .collect();
        let build_s = |v: &InputView, m: &str| {
            by_name.get(v.name.as_str()).map_or(
                st.settings_of(m, None).history.default_minutes * 60.0,
                |i| Self::build_s(st, &i.u, m),
            )
        };
        let ctx = InputCtx {
            learned: &st.learned,
            machines: &machines,
            room: &room,
            reserved: &reserved,
            may_build: &may_build,
            build_s: &build_s,
        };
        let each: Vec<Cost> = inputs
            .iter()
            .map(|i| cost::make(&i.view, m, &ctx))
            .collect();
        if let Some((i, Cost::Never(u))) = inputs
            .iter()
            .zip(&each)
            .find(|(_, c)| matches!(c, Cost::Never(_)))
        {
            return (each.clone(), Err((i.view.name.clone(), u.clone())));
        }
        let views: Vec<InputView> = inputs.iter().map(|i| i.view.clone()).collect();
        let all = cost::make_all(&views, m, &ctx).map_err(|u| {
            let name = inputs
                .first()
                .map(|i| i.view.name.clone())
                .unwrap_or_default();
            (name, u)
        });
        (each, all)
    }

    /// The inputs of job Q costed on each candidate at AT (placement spec §5.3 step 2): a machine where one can't be made
    /// is refused with the reason (OFF), the rest wait their cost before the start.
    pub(super) fn cost_inputs(
        &self,
        st: &Core,
        q: &QJob,
        at: Option<u64>,
        cands: &mut Vec<Candidate>,
        off: &mut Vec<Refusal>,
    ) {
        if q.spec.artifacts.is_empty() {
            return;
        }
        cands.retain_mut(|c| {
            // a runner not up is refused by its state (it may come back): what it holds is not known yet
            if !c.local && !Self::is_up(st, &c.name) {
                return true;
            }
            let inputs = Self::inputs_on(st, &q.spec, &c.name);
            match self.cost_on(st, q, &inputs, &c.name, at).1 {
                Ok(s) => {
                    c.wait_s += s;
                    true
                }
                Err((name, u)) => {
                    let class = unreach_class(&u);
                    off.push(refusal(
                        &c.name,
                        WaitReason::InputUnreachable {
                            name,
                            why: Box::new(u),
                        },
                        class,
                        None,
                    ));
                    false
                }
            }
        });
    }

    /// Whether every input of a job of SPEC is present on M (a serving variant's copy there).
    fn inputs_ready(st: &Core, spec: &JobSpec, m: &str) -> bool {
        Self::inputs_on(st, spec, m).iter().all(|i| {
            i.view
                .copies
                .iter()
                .any(|(at, c)| at == m && *c == CopyView::Present)
        })
    }

    /// The one look-ahead (F13, and the speed step 1): every queued job that waits (a stage ready but not placed, or held
    /// for the jobs it needs) asks for the artifacts it uses on the machine it is going to, now, and so does each artifact's
    /// build for its own inputs: all the builds of a check are queued at once, each held only for what it uses itself,
    /// instead of one level after the other as each build is placed. The machine is the job's own pin, else that of the
    /// job it waits for ([`Self::machine_ahead`]). A build that the machine can't start now ([`Unreach::CantStart`]: its
    /// memory or CPU is in use, as it is while a heavy `build` runs) is queued there too and waits for its room; any other
    /// refusal is the pick's to name. Each job wants its copies (so a copy is let go when the last job that wants it ends:
    /// a stopped check leaves a build another check wants).
    pub(super) fn look_ahead(&self, b: &saman::Blocking, st: &mut Core, now: u64) {
        let waiting: Vec<QJob> = st
            .store
            .live_arcs()
            .into_iter()
            .filter(|j| {
                matches!(&j.phase, Phase::Ready { .. } | Phase::Held(Held::Needs(_)))
                    && !j.spec.artifacts.is_empty()
            })
            .filter_map(|j| st.job(&j.id))
            .collect();
        for q in waiting {
            // no build or copy is made on a machine while the user paused it
            if let Some(m) = Self::machine_ahead(st, &q, 0)
                && Self::is_up(st, &m)
                && !self.paused_in(st, &m)
            {
                self.ask_inputs(b, st, &q, &m, now, 0);
            }
        }
    }

    /// The machine a waiting job Q is going to: its pin, else the machine of the first job it needs that has one (a placed
    /// job's, or, for a job that waits itself, the one it is going to). DEPTH bounds the walk of a chain of needs.
    fn machine_ahead(st: &Core, q: &QJob, depth: u8) -> Option<String> {
        match &q.place.machine {
            Machine::Runner(n) => return Some(n.clone()),
            Machine::Local => return Some(LOCAL.to_string()),
            Machine::Auto => {}
        }
        if depth >= 8 {
            return None;
        }
        q.spec.needs.iter().find_map(|n| {
            let p = st.job(&n.0)?;
            match &p.phase {
                Phase::Held(Held::Inputs { machine, .. }) => Some(machine.clone()),
                Phase::Starting { site, .. } | Phase::Running { site, .. } => {
                    Some(site.name().to_string())
                }
                Phase::Offered { runner, .. } => Some(runner.clone()),
                Phase::Ready { .. } | Phase::Held(Held::Needs(_)) => {
                    Self::machine_ahead(st, &p, depth + 1)
                }
                _ => None,
            }
        })
    }

    /// Job Q (or the build of one of its inputs) asks for each input not on M: its way starts, and the inputs of each
    /// build that starts are asked the same way (DEPTH bounds the chain).
    fn ask_inputs(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        q: &QJob,
        m: &str,
        now: u64,
        depth: u8,
    ) {
        let inputs = Self::inputs_on(st, &q.spec, m);
        let (each, _) = self.cost_on(st, q, &inputs, m, Some(now));
        for (i, c) in inputs.iter().zip(each) {
            let w = match c {
                Cost::Way(w, _) => w,
                Cost::Never(Unreach::CantStart { .. }) => Way::Building {
                    job: String::new(),
                    eta_s: Self::build_s(st, &i.u, m),
                },
                _ => continue,
            };
            let at = match &w {
                Way::Waiting { on, .. } => on.clone(),
                _ => m.to_string(),
            };
            let k = CopyId {
                project: q.spec.project.0.clone(),
                key: i.u.key.0.clone(),
                variant: i.variant,
                machine: m.into(),
            };
            self.start_way(b, st, q, i, Making { k: &k, w }, now);
            if depth < 8
                && let Some(made) = st.job(&build_id(&k.project, &k.key, k.variant, &at))
                && !made.spec.artifacts.is_empty()
            {
                self.ask_inputs(b, st, &made, &at, now, depth + 1);
            }
        }
    }

    /// Job ID, which the pick chose M for, is held there while its inputs not there are made (each gets its way), and
    /// true; false when every one is there (it is placed, and each is used now).
    pub(super) fn hold_inputs(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        m: &str,
        now: u64,
        out: &mut Vec<Outcome>,
    ) -> bool {
        let Some(q) = st.job(id) else { return false };
        if q.spec.artifacts.is_empty() {
            return false;
        }
        if Self::inputs_ready(st, &q.spec, m) {
            for i in Self::inputs_on(st, &q.spec, m) {
                let p = &q.spec.project.0;
                if let Err(e) = astore::used(&mut st.store, p, &i.u.key.0, i.variant, now) {
                    tracing::warn!("runners: artifact {}: {}", i.u.key.0, e.message());
                }
            }
            return false;
        }
        let waits = self.make_inputs(b, st, &q, m, now, out);
        if waits.is_empty() {
            return false;
        }
        let fx = st.apply(
            id,
            jb::Event::HoldInputs {
                machine: m.into(),
                waits,
            },
            now,
        );
        self.carry(b, st, fx, None, now, out);
        true
    }

    /// The live jobs that make the inputs held consumer Q waits for, as the artifact store has them now (a build or a copy
    /// under way for each); none for a job that is not held for inputs. Read, never kept: the consumer's own text and its
    /// need of the user come from these jobs' phases.
    pub(super) fn makers_of(st: &Core, q: &QJob) -> Vec<QJob> {
        let Phase::Held(Held::Inputs { machine, waits }) = &q.phase else {
            return vec![];
        };
        Self::inputs_on(st, &q.spec, machine)
            .iter()
            .filter(|i| waits.contains(&i.view.name))
            .filter_map(|i| {
                astore::copy(&st.store, &copy_id(q, i, machine))
                    .and_then(|c| c.job().and_then(|j| st.job(j)))
            })
            .collect()
    }

    /// The inputs that consumer Q, held on MACHINE, WAITS for, each with its way there as the artifact store has it now
    /// (none: no way is under way at this moment).
    fn ways_of(st: &Core, q: &QJob, machine: &str, waits: &[String]) -> Vec<(String, Option<Way>)> {
        let inputs = Self::inputs_on(st, &q.spec, machine);
        let way = |i: &Input| match astore::copy(&st.store, &copy_id(q, i, machine))? {
            CopyState::Present { .. } => Some(Way::Present),
            CopyState::Building { job, .. } => Some(Way::Building {
                job,
                eta_s: Self::build_s(st, &i.u, machine),
            }),
            CopyState::Copying {
                from,
                offset,
                total,
                ..
            } => Some(Way::Copying {
                eta_s: total.saturating_sub(offset) as f64
                    / cost::relay_bps(&st.learned, &from, machine),
                from,
                done: offset,
                total,
            }),
            // it is copied when its build on another machine has ended
            CopyState::Wanted { .. } => {
                astore::copies(&st.store, &q.spec.project.0, &i.u.key.0, i.variant)
                    .into_iter()
                    .find_map(|(on, c)| match c {
                        CopyState::Building { job, .. } => Some(Way::Waiting { job, on }),
                        _ => None,
                    })
            }
            _ => None,
        };
        waits
            .iter()
            .map(|name| {
                let input = inputs.iter().find(|i| i.view.name == *name);
                (name.clone(), input.and_then(way))
            })
            .collect()
    }

    /// The `(consumer, maker)` pairs of the jobs held for inputs now: a maker takes the priority of the consumers that
    /// wait for it ([`forseti::effective_priorities`]). Read from the store and the artifact store each time, never kept.
    pub(super) fn input_makes(st: &Core) -> Vec<(JobId, JobId)> {
        st.store
            .live_arcs()
            .iter()
            .flat_map(|q| {
                Self::makers_of(st, q)
                    .into_iter()
                    .map(|m| (JobId(q.id.clone()), JobId(m.id)))
            })
            .collect()
    }

    /// The effective priority of each of JOBS: a job lifts what it needs, what makes the inputs it is held for, and the job
    /// that holds a state path it waits for ([`forseti::effective_priorities`]). Read from the store each time.
    pub(super) fn effective_in(st: &Core, jobs: &[Job]) -> HashMap<JobId, Priority> {
        // a job held for a state path waits for the job that holds it: the holder takes its priority
        let mut locks: Vec<(PathBuf, JobId)> = vec![];
        let mut waits: Vec<(JobId, PathBuf)> = vec![];
        for j in st.store.live_arcs() {
            if let Phase::Held(Held::StatePath { path, holder }) = &j.phase {
                locks.push((path.clone(), JobId(holder.clone())));
                waits.push((JobId(j.id.clone()), path.clone()));
            }
        }
        forseti::effective_priorities(jobs, &locks, &waits, &Self::input_makes(st))
    }

    /// What job Q waits for, in words: its phase's, and for a job held for inputs, each input's way ([`Self::ways_of`])
    /// and the wait of each maker that waits too, from the maker's own phase (so a maker held for a missing `jobs allow`
    /// names the command in its consumer's text).
    pub(super) fn wait_words(st: &Core, q: &QJob) -> String {
        let mut text = match &q.phase {
            Phase::Held(Held::Inputs { machine, waits }) => {
                inputs_text(machine, &Self::ways_of(st, q, machine, waits))
            }
            phase @ Phase::Held(_) => waits(phase),
            phase => Self::room_words(st, q, waits(phase)),
        };
        for m in Self::makers_of(st, q).iter().filter(|m| m.phase.queued()) {
            text.push_str(&format!(
                "; its build {} waits: {}",
                m.id,
                Self::wait_words(st, m)
            ));
        }
        text
    }

    /// What job ID waits for that only the user ends (the check's follow stops on it): a ready job whose card is an allow
    /// list's refusal, or whose every machine refuses until the user acts, each with its command; a job held for inputs
    /// when each of its makers waits so. None for a job that waits for no one, and for an ended or unknown one.
    pub(super) fn needs_user_in(&self, st: &Core, id: &str) -> Vec<NeedsUser> {
        let Some(q) = st.job(id) else { return vec![] };
        match &q.phase {
            Phase::Ready {
                why: Why::Card(WaitReason::NotAllowed(needs)),
                ..
            } => needs
                .iter()
                .map(|n| NeedsUser::Allow {
                    entry: format!("{} {}", n.class, n.value),
                    command: n.command(),
                })
                .collect(),
            Phase::Ready {
                why: Why::Machines(each),
                ..
            } if !each.is_empty()
                && each.iter().all(|r| matches!(r.class, Class::NeedsUser(_))) =>
            {
                each.iter()
                    .filter_map(|r| match &r.class {
                        Class::NeedsUser(command) => Some(NeedsUser::Refused {
                            machine: r.machine.clone(),
                            command: command.clone(),
                            text: jb::render::refusal(r),
                        }),
                        _ => None,
                    })
                    .collect()
            }
            // held for inputs: it waits on the user when each maker does
            Phase::Held(Held::Inputs { .. }) => {
                let each: Vec<Vec<NeedsUser>> = Self::makers_of(st, &q)
                    .iter()
                    .map(|m| self.needs_user_in(st, &m.id))
                    .collect();
                if !each.is_empty() && each.iter().all(|n| !n.is_empty()) {
                    each.into_iter().flatten().collect()
                } else {
                    vec![]
                }
            }
            _ => vec![],
        }
    }

    /// Each input of consumer Q not present on M gets its way there (or keeps the one in flight): the names it waits
    /// for. A consumer whose input can't be made any more ends, naming why.
    fn make_inputs(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        q: &QJob,
        m: &str,
        now: u64,
        out: &mut Vec<Outcome>,
    ) -> Vec<String> {
        let inputs = Self::inputs_on(st, &q.spec, m);
        let (each, _) = self.cost_on(st, q, &inputs, m, Some(now));
        let mut waits = vec![];
        for (i, c) in inputs.iter().zip(each) {
            let k = copy_id(q, i, m);
            // a build of it there failed since the consumer was held: it ends, naming the build (one that ended red on
            // another consumer's tree is built again on this one's)
            if let Some(CopyState::Gone {
                why: GoneWhy::BuildFailed { job, verdict },
                ..
            }) = astore::copy(&st.store, &k)
                && matches!(q.phase, Phase::Held(Held::Inputs { .. }))
                && (!Self::ended_red(st, &job) || Self::red_for(st, q, &i.u, &job).is_some())
            {
                // the input itself failed: no machine is at fault, so the end names the input and its error, not machines
                let last = Self::last_error_line(st, &job).or(Some(verdict.to_string()));
                let mut fx = st.apply(&q.id, jb::Event::InputsReady, now);
                fx.extend(st.apply(
                    &q.id,
                    jb::Event::InputFailed {
                        input: i.view.name.clone(),
                        job,
                        last,
                    },
                    now,
                ));
                self.carry(b, st, fx, None, now, out);
                return vec![];
            }
            match c {
                Cost::Ready => continue,
                Cost::Never(u) if matches!(q.phase, Phase::Held(_)) => {
                    let (name, why) = (&i.view.name, u);
                    self.end_for_input(b, st, q, Unmade { m, name, why }, now, out);
                    return vec![];
                }
                Cost::Never(_) => {}
                Cost::Way(w, _) => self.start_way(b, st, q, i, Making { k: &k, w }, now),
            }
            waits.push(i.view.name.clone());
        }
        waits
    }

    /// The last non-empty line of the output the ended job JOB kept for its failure (a fetch's or a step's tail).
    fn last_error_line(st: &Core, job: &str) -> Option<String> {
        st.store.phase(job)?.ended()?.last_line().map(str::to_owned)
    }

    /// Held consumer Q's input U can't be made: it is placed again and refused there, which ends it when no other machine
    /// may take it.
    fn end_for_input(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        q: &QJob,
        u: Unmade<'_>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let Unmade { m, name, why } = u;
        let class = unreach_class(&why);
        let each = vec![refusal(
            m,
            WaitReason::InputUnreachable {
                name: name.into(),
                why: Box::new(why),
            },
            class,
            None,
        )];
        let mut fx = vec![];
        if matches!(q.phase, Phase::Held(Held::Inputs { .. })) {
            fx = st.apply(&q.id, jb::Event::InputsReady, now);
        }
        fx.extend(st.apply(&q.id, jb::Event::Waits(Why::Machines(each)), now));
        self.carry(b, st, fx, None, now, out);
    }

    /// Consumer Q wants input I's copy K; a copy not under way gets way W: a build on K's machine, or a copy from another
    /// machine through the hub. A wait on a source's build starts that build when the source has no copy under way (the
    /// consumer wants the source's copy too); the next look after its commit copies it.
    fn start_way(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        q: &QJob,
        i: &Input,
        m: Making<'_>,
        now: u64,
    ) {
        let Making { k, w } = m;
        if !self.want(b, st, q, k, now) {
            return;
        }
        match w {
            Way::Building { .. } => self.start_build(b, st, q, i, k, now),
            Way::Copying { from, .. } => self.start_copy(b, st, k, &from, now),
            Way::Waiting { on, .. } => {
                let source = CopyId {
                    machine: on,
                    ..k.clone()
                };
                let under_way = astore::copy(&st.store, &source).is_some_and(|c| !c.terminal());
                if !under_way && self.want(b, st, q, &source, now) {
                    self.start_build(b, st, q, i, &source, now);
                }
            }
            Way::Present => {}
        }
    }

    /// Consumer Q wants copy K: whether K waits for a way now (none under way yet).
    fn want(&self, b: &saman::Blocking, st: &mut Core, q: &QJob, k: &CopyId, now: u64) -> bool {
        self.copy_apply(
            b,
            st,
            k,
            CEvent::Want {
                consumer: q.id.clone(),
            },
            now,
        );
        matches!(astore::copy(&st.store, k), Some(CopyState::Wanted { .. }))
    }

    /// Input I's copy K is built on K's machine for consumer Q.
    fn start_build(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        q: &QJob,
        i: &Input,
        k: &CopyId,
        now: u64,
    ) {
        let Some(s) = Self::build_submit(st, q, &i.u, k) else {
            return;
        };
        let job = s.id.clone();
        // the build goes on and the copy does not say so (its row was lost): the copy waits on that build. One that stops
        // is not taken: its end is no failure of the input
        let goes_on =
            (st.store.live_job(&job)).is_some_and(|j| !matches!(j.phase, Phase::Stopping { .. }));
        // a build that did not enter the store is no build: the copy stays wanted and the next pass tries again (C18)
        if goes_on || self.enter_in(b, st, s, now) {
            self.copy_apply(b, st, k, CEvent::BuildStarted { job }, now);
        }
    }

    /// The build of U for consumer Q, pinned to K's machine: its consumer's tree, project, role and inputs (a fetch's are
    /// the files it names), its own hosts; none when nothing says how to build it.
    fn build_submit(st: &Core, q: &QJob, u: &ArtifactUse, k: &CopyId) -> Option<Submit> {
        let b = u.build.as_ref()?;
        let id = build_id(&k.project, &k.key, k.variant, &k.machine);
        let mut spec = (**b).clone();
        spec.role = q.spec.role;
        spec.name = id.clone();
        if spec.tree.as_os_str().is_empty() {
            spec.tree.clone_from(&q.spec.tree);
        }
        spec.project.clone_from(&q.spec.project);
        let net_hosts = spec.derived.hosts.clone();
        let frozen = st.frozen(q);
        let inputs = match &spec.derived.build {
            Some(ab) if ab.kind == "fetch" => frozen.map(|f| f.for_fetch(&ab.key.0)),
            _ => frozen.map(|f| (*f).clone()),
        };
        Some(Submit {
            id,
            session: q.session.clone(),
            own: q.own,
            spec,
            // a build is no stage of a check, and runs where its consumer is held
            place: Placement {
                pack: None,
                net_hosts,
                machine: Machine::Runner(k.machine.clone()),
                by_user: false,
                ..q.place.clone()
            },
            pending: None,
            inputs,
        })
    }

    /// Copy K starts from runner FROM: a copy job relayed by the hub, verified against FROM's digest.
    fn start_copy(&self, b: &saman::Blocking, st: &mut Core, k: &CopyId, from: &str, now: u64) {
        let src = CopyId {
            machine: from.into(),
            ..k.clone()
        };
        let Some(CopyState::Present { digest, .. }) = astore::copy(&st.store, &src) else {
            return;
        };
        let Some(row) = astore::row(&st.store, &k.project, &k.key, k.variant) else {
            return;
        };
        let job = format!(
            "cp{}{}{}{}",
            short(&k.key),
            k.variant.name(),
            alnum(&k.machine),
            now
        );
        self.copy_apply(
            b,
            st,
            k,
            CEvent::CopyStarted {
                job: job.clone(),
                from: from.into(),
                total: row.bytes,
                digest: digest.clone(),
            },
            now,
        );
        if !matches!(astore::copy(&st.store, k), Some(CopyState::Copying { job: j, .. }) if j == job)
        {
            return;
        }
        let item = Item {
            project: k.project.clone(),
            key: k.key.clone(),
            variant: k.variant,
            kind: row.kind,
        };
        let (relay, outs) =
            Relay::start(&job, from, &k.machine, item, row.bytes, &digest, now * 1000);
        st.relays.insert(job.clone(), relay);
        self.relay_outs(b, st, &job, outs, now);
    }

    /// What copy JOB's relay asks: frames sent, the store's progress and end, the links' rates.
    fn relay_outs(&self, b: &saman::Blocking, st: &mut Core, job: &str, outs: Vec<Out>, now: u64) {
        for o in outs {
            match o {
                Out::Send { to, frame } => {
                    if let Some(r) = st.runners.get(&to) {
                        r.session.send(*frame);
                    }
                }
                Out::Progress { offset } => {
                    for (k, _) in astore::by_job(&st.store, job) {
                        let ev = CEvent::CopyProgress {
                            job: job.into(),
                            offset,
                        };
                        self.copy_apply(b, st, &k, ev, now);
                    }
                }
                Out::Sample {
                    machine,
                    dir,
                    bytes,
                    secs,
                } => st.learned.observe_transfer(&machine, dir, bytes, secs),
                Out::End(result) => {
                    let from = st.relays.remove(job).map(|r| r.from);
                    for (k, c) in astore::by_job(&st.store, job) {
                        let ev = CEvent::CopyEnded {
                            job: job.into(),
                            result: result.clone(),
                        };
                        self.copy_apply(b, st, &k, ev, now);
                        // a source whose bytes gave another digest is no source of this artifact again
                        let mismatch = matches!(
                            astore::copy(&st.store, &k),
                            Some(CopyState::Gone {
                                why: GoneWhy::DigestMismatch { .. },
                                ..
                            })
                        );
                        if mismatch
                            && matches!(c, CopyState::Copying { .. })
                            && let Some(f) = &from
                            && let Ok(got) = &result
                        {
                            let src = CopyId {
                                machine: f.clone(),
                                ..k.clone()
                            };
                            let ev = CEvent::SourceMismatch { got: got.clone() };
                            self.copy_apply(b, st, &src, ev, now);
                        }
                    }
                }
            }
        }
    }

    /// EV happens to copy K at NOW: the store's transition (a refused event changes nothing), then its effects.
    pub(super) fn copy_apply(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        k: &CopyId,
        ev: CEvent,
        now: u64,
    ) {
        match astore::apply(&mut st.store, k, ev, now) {
            Ok(fx) => self.copy_effects(b, st, fx, now),
            Err(e) => tracing::debug!(
                "runners: copy of {} on {}: {}",
                short(&k.key),
                k.machine,
                e.message()
            ),
        }
    }

    /// What a copy's change causes: a job stopped, held consumers looked at again, a runner's pins sent.
    fn copy_effects(&self, b: &saman::Blocking, st: &mut Core, fx: Vec<CEffect>, now: u64) {
        for e in fx {
            match e {
                CEffect::StopJob(job) => {
                    if let Some(r) = st.relays.get_mut(&job) {
                        let outs = r.stop();
                        self.relay_outs(b, st, &job, outs, now);
                    } else if st.store.live_job(&job).is_some()
                        && let Err(e) = self.stop_in(b, st, &job, "the hub: no job wants it", now)
                    {
                        tracing::warn!("runners: job {job}: {}", e.message());
                    }
                }
                CEffect::Wake(_) => st.ask_place(),
                CEffect::SendPins(m) => Self::send_pins(st, &m),
                // the store keeps the anchor with the copy, in its transaction
                CEffect::Anchor(_) => {}
            }
        }
    }

    /// Job ID ended: a build's copies hear its end, and every copy it wanted lets it go.
    pub(super) fn job_ended_copies(&self, b: &saman::Blocking, st: &mut Core, id: &str, now: u64) {
        let Some(kind) = st.store.kind(id) else {
            return;
        };
        if kind == jb::Kind::Build {
            let passed = st.store.verdict(id).is_some_and(|v| jb::passed(&v));
            for (k, _) in astore::by_job(&st.store, id) {
                let ev = CEvent::BuildEnded {
                    job: id.into(),
                    passed,
                };
                self.copy_apply(b, st, &k, ev, now);
            }
        }
        for (k, c) in astore::live(&st.store) {
            if c.consumers().contains(id) {
                let ev = CEvent::Unwant {
                    consumer: id.into(),
                };
                self.copy_apply(b, st, &k, ev, now);
            }
        }
    }

    /// Each job held for its inputs looked at again (each tick): an input now there is done; a way that went gets the
    /// next one; a consumer whose machine is no longer up, or whose inputs are all there, is placed again.
    pub(super) fn review_held(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        self.review_held_on(b, st, None, now, out);
    }

    /// [`Queue::review_held`] for the jobs held on MACHINE only (none: all): a runner's `committed` frame is an event
    /// that can end the wait of the jobs held there, and they leave `Held` at once, never at the next tick.
    pub(super) fn review_held_on(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        only: Option<&str>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let held: Vec<(QJob, String, Vec<String>)> = st
            .store
            .live_arcs()
            .into_iter()
            .filter_map(|j| match &j.phase {
                Phase::Held(Held::Inputs { machine, waits })
                    if only.is_none_or(|m| m == machine) =>
                {
                    let (m, w) = (machine.clone(), waits.clone());
                    Some(((*j).clone(), m, w))
                }
                _ => None,
            })
            .collect();
        for (q, m, was) in held {
            // the user moved a job held here to another machine: what it wanted here it wants no more (the move is the
            // event), and it is placed again, to be held for its inputs there (the audit, C16)
            if q.place.by_user
                && let Machine::Runner(to) = &q.place.machine
                && *to != m
            {
                for (k, c) in astore::live(&st.store) {
                    if k.machine == m && c.consumers().contains(&q.id) {
                        let ev = CEvent::Unwant {
                            consumer: q.id.clone(),
                        };
                        self.copy_apply(b, st, &k, ev, now);
                    }
                }
                let fx = st.apply(&q.id, jb::Event::InputsReady, now);
                self.carry(b, st, fx, None, now, out);
                continue;
            }
            // a job held on a machine when the user paused it makes nothing there: its inputs are ready for the next
            // try, which places it again
            let waits = if Self::is_up(st, &m) && !self.paused_in(st, &m) {
                self.make_inputs(b, st, &q, &m, now, out)
            } else {
                vec![]
            };
            if st
                .job(&q.id)
                .is_none_or(|j| !matches!(j.phase, Phase::Held(Held::Inputs { .. })))
            {
                continue;
            }
            let ev = if waits.is_empty() {
                jb::Event::InputsReady
            } else if waits != was {
                jb::Event::HoldInputs { machine: m, waits }
            } else {
                continue;
            };
            let fx = st.apply(&q.id, ev, now);
            self.carry(b, st, fx, None, now, out);
        }
    }

    /// Runner RUNNER's artifact frame F read on link LINK at NOW: a copy's event, or a copy's relay; a frame of a link
    /// the runner's newer one replaced changes nothing, and neither does a piece of a returned file from it. Gives F back
    /// when it is the caller's to read.
    pub(super) fn artifact_frame(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        link: u64,
        f: Frame,
        now: u64,
    ) -> Option<Frame> {
        let current = st.runners.get(runner).map(|r| r.session.id());
        let is_ours = matches!(
            f,
            Frame::Inventory { .. }
                | Frame::Committed { .. }
                | Frame::Evicting { .. }
                | Frame::ExportChunk { .. }
                | Frame::ImportPart { .. }
                | Frame::Imported { .. }
                | Frame::CopyBusy { .. }
                | Frame::ItemFree { .. }
        );
        // a piece of a returned file is the caller's, but one of a replaced link is dropped too: its credit was that link's,
        // and the runner sends the file from its start on the new one
        if !is_ours && !matches!(f, Frame::Returned { .. }) {
            return Some(f);
        }
        if is_ours {
            self.watch.frame(runner, &f, now);
        }
        if current != Some(link) {
            tracing::debug!("runners: {runner}: a frame of a replaced link is dropped");
            return None;
        }
        if !is_ours {
            return Some(f);
        }
        match f {
            Frame::Inventory { artifacts } => self.inventory(b, st, runner, artifacts, now),
            Frame::Committed {
                project,
                key,
                variant,
                kind,
                digest,
                bytes,
                cost_s,
            } => {
                let k = CopyId {
                    project,
                    key,
                    variant,
                    machine: runner.into(),
                };
                Self::ensure_listed(st, &k, &kind, None, bytes, now);
                let built = art_mod::Built {
                    digest,
                    bytes,
                    cost_s,
                };
                self.copy_apply(b, st, &k, CEvent::Committed { built }, now);
                // a copy on that runner changed: it hears what to keep at once (placement spec §7.2)
                Self::send_pins(st, runner);
            }
            // the runner's maker of ITEM ended: each copy that waits busy on it there asks again, once (a second
            // `item-free` finds the copy `Wanted` or further, and is refused)
            Frame::ItemFree { item } => {
                for (k, c) in astore::live(&st.store) {
                    if matches!(&c, CopyState::Busy { item: i, runner: r, .. } if *i == item && r.as_str() == runner)
                    {
                        self.copy_apply(b, st, &k, CEvent::ItemFree { item: item.clone() }, now);
                    }
                }
            }
            Frame::Evicting { items } => {
                for (id, why) in items {
                    if let Some(k) = copy_of_item(&id, runner) {
                        self.copy_apply(b, st, &k, CEvent::EvictPlanned { why }, now);
                    }
                }
            }
            f @ (Frame::ExportChunk { .. }
            | Frame::ImportPart { .. }
            | Frame::Imported { .. }
            | Frame::CopyBusy { .. }) => {
                let copy = match &f {
                    Frame::ExportChunk { copy, .. }
                    | Frame::ImportPart { copy, .. }
                    | Frame::Imported { copy, .. }
                    | Frame::CopyBusy { copy, .. } => copy.clone(),
                    _ => String::new(),
                };
                let outs = match st.relays.get_mut(&copy) {
                    Some(r) => r.on_frame(runner, &f, now * 1000),
                    None => vec![],
                };
                self.relay_outs(b, st, &copy, outs, now);
            }
            _ => {}
        }
        None
    }

    /// Runner RUNNER's evictions (an answer's DONE, or its report's gone ids): each artifact copy it removed is gone,
    /// one it refused to remove stays.
    pub(super) fn evicted_copies(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        done: &[(String, Option<String>, String)],
        now: u64,
    ) {
        for (id, refused, words) in done {
            let Some(k) = copy_of_item(id, runner) else {
                continue;
            };
            let ev = match refused {
                Some(why) => CEvent::EvictRefused { why: why.clone() },
                None => {
                    let why = match astore::copy(&st.store, &k) {
                        Some(CopyState::Evicting { why, .. }) => why,
                        _ => forseti::disk::plan::Why::Ordered(words.clone()),
                    };
                    CEvent::Evicted { why }
                }
            };
            self.copy_apply(b, st, &k, ev, now);
        }
    }

    /// Copy K's artifact has its row, from a runner's word (KIND, BYTES) when the hub never knew it; a row with no digest
    /// takes DIGEST, when given, as its anchor (a commit's anchor comes with its transition).
    fn ensure_listed(
        st: &mut Core,
        k: &CopyId,
        kind: &str,
        digest: Option<&str>,
        bytes: u64,
        now: u64,
    ) {
        let had = astore::row(&st.store, &k.project, &k.key, k.variant);
        if had.is_some_and(|r| r.digest.is_some() || digest.is_none()) {
            return;
        }
        let row = astore::ArtifactRow {
            project: k.project.clone(),
            key: k.key.clone(),
            variant: k.variant,
            kind: kind.into(),
            use_: String::new(),
            digest: digest.map(str::to_string),
            bytes,
            cost_s: 0.0,
            trust: forseti::JobTrust::Private,
            pins: BTreeSet::new(),
            last_used: now,
        };
        if let Err(e) = astore::ensure(&mut st.store, &row) {
            tracing::warn!("runners: artifact {}: {}", k.key, e.message());
        }
    }

    /// Runner RUNNER's inventory at its hello (spec §12): what it lists is held, with its digest; a copy the hub knew
    /// there that it does not list is gone.
    fn inventory(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        listed: Vec<hofr::Held>,
        now: u64,
    ) {
        let mut seen = BTreeSet::new();
        for h in listed {
            let k = CopyId {
                project: h.project,
                key: h.key,
                variant: h.variant,
                machine: runner.into(),
            };
            Self::ensure_listed(st, &k, &h.kind, Some(&h.digest), h.bytes, now);
            seen.insert(k.clone());
            self.copy_apply(b, st, &k, CEvent::Held { digest: h.digest }, now);
        }
        for (k, c) in astore::on(&st.store, runner) {
            if !c.terminal() && !seen.contains(&k) {
                self.copy_apply(b, st, &k, CEvent::NotHeld, now);
            }
        }
        Self::send_pins(st, runner);
    }

    /// Runner RUNNER's link was lost: a copy from it ends; one to it waits for its next link; a copy that waited busy on it
    /// ends typed (no `item-free` will come over a lost link).
    pub(super) fn relays_lost(&self, b: &saman::Blocking, st: &mut Core, runner: &str, now: u64) {
        for (k, c) in astore::live(&st.store) {
            if matches!(&c, CopyState::Busy { runner: r, .. } if r.as_str() == runner) {
                self.copy_apply(b, st, &k, CEvent::BusyLost, now);
            }
        }
        let ids: Vec<String> = st.relays.keys().cloned().collect();
        for id in ids {
            let outs = match st.relays.get_mut(&id) {
                Some(r) => r.lost(runner),
                None => continue,
            };
            self.relay_outs(b, st, &id, outs, now);
        }
    }

    /// Runner RUNNER said hello on a new link: a copy to it asks it again what it has.
    pub(super) fn relays_relinked(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        now: u64,
    ) {
        let ids: Vec<String> = st.relays.keys().cloned().collect();
        for id in ids {
            let outs = match st.relays.get_mut(&id) {
                Some(r) => r.relinked(runner, now * 1000),
                None => continue,
            };
            self.relay_outs(b, st, &id, outs, now);
        }
    }

    /// Runner RUNNER is removed: each copy there is gone.
    pub(super) fn copies_removed(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        now: u64,
    ) {
        for (k, c) in astore::on(&st.store, runner) {
            if !c.terminal() {
                self.copy_apply(b, st, &k, CEvent::RunnerRemoved, now);
            }
        }
    }

    /// The hub started again (spec §12): a copy that waits on a build follows that job's restart story (its end
    /// event comes, or came); one that waits on a copy relay, which a restart ends, ends with the link lost.
    pub(super) fn copies_restart(&self, b: &saman::Blocking, st: &mut Core, now: u64) {
        for (k, c) in astore::live(&st.store) {
            let job = match art_mod::on_restart(&c) {
                RestartStep::CheckJob(job) => job,
                // a copy that waited busy on a runner's `item-free` that no store kept: it ends typed
                RestartStep::EndBusy => {
                    self.copy_apply(b, st, &k, CEvent::BusyLost, now);
                    continue;
                }
                RestartStep::Keep => continue,
            };
            match st.store.verdict(&job) {
                None if st.store.holds(&job) => {}
                Some(verdict) => {
                    let passed = jb::passed(&verdict);
                    self.copy_apply(b, st, &k, CEvent::BuildEnded { job, passed }, now);
                }
                None if !st.relays.contains_key(&job) => {
                    let ev = CEvent::CopyEnded {
                        job,
                        result: Err(CopyFailure::LinkLost),
                    };
                    self.copy_apply(b, st, &k, ev, now);
                }
                None => {}
            }
        }
    }
}

/// Input NAME that can't be made on machine M, and WHY: what [`Queue::end_for_input`] ends a held consumer for.
struct Unmade<'a> {
    m: &'a str,
    name: &'a str,
    why: Unreach,
}

/// Copy K and the way W that makes it (a build, a copy from another machine, a wait on a source): what
/// [`Queue::start_way`] starts.
struct Making<'a> {
    k: &'a CopyId,
    w: Way,
}

/// The copy on RUNNER that register item ID names (`artifact:<variant>:<project>:<key>`); none for any other item.
fn copy_of_item(id: &str, runner: &str) -> Option<CopyId> {
    let (variant, project, key) = forseti::artifact::parse_item_id(id)?;
    Some(CopyId {
        project,
        key: key.0,
        variant,
        machine: runner.into(),
    })
}
