//! Properties of the scheduler core over generated inputs ([D] pure, proptest). No machine's real values appear.

use std::collections::HashMap;
use std::path::PathBuf;

use forseti::*;
use proptest::prelude::*;

fn spec(name: &str) -> JobSpec {
    JobSpec {
        os: Default::default(),
        name: name.into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: PathBuf::from("/src/project"),
        cwd: PathBuf::from("."),
        command: vec!["make".into(), "check".into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 4 },
        mem_mib: Range {
            min: 1024,
            max: 4096,
        },
        disk_gib: 1,
        timeout_s: 1200,
        restartable: true,
        writes_tree: false,
        for_user: None,
        gate: None,
        expect: Expect::default(),
        outputs: vec![],
        state: vec![],
        on: None,
        lane: Lane::Work,
        fresh: false,
        stop_on_red: false,
        project: "alpha".into(),
        role: Default::default(),
        trust: JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
    }
}

fn job(name: &str, own: Priority, submitted: u64) -> Job {
    Job {
        id: JobId(name.into()),
        spec: spec(name),
        own,
        submitted,
        state: JobState::Queued,
        attempt: 1,
        evicted_once: false,
        disturbed: false,
        blocked_caller: false,
    }
}

fn machine(profile: MachineRole, avail: u64, now: u64) -> MachineState {
    MachineState {
        name: "m".into(),
        role: profile,
        now,
        boot_id: "boot-a".into(),
        mem_total_mib: avail + 8192,
        mem_available_mib: avail,
        psi: Psi::default(),
        disk_free_gb: 500,
        disk_total_gb: 1000,
        disk_unused_gib: 0,
        disk_health: Default::default(),
        on_ac: true,
        running: vec![],
        features: vec![],
        reachable: true,
        island: None,
    }
}

fn running(
    name: &str,
    priority: Priority,
    started: u64,
    grant: &Grant,
    minutes: f64,
) -> RunningJob {
    RunningJob {
        id: JobId(name.into()),
        priority,
        started,
        reserve_mib: grant.reserve_mib,
        current_mib: 0,
        cores: grant.cores,
        expected: Expected {
            minutes,
            cpu: 0.0,
            mem_p95_mib: Some(0),
            io_p95_mbps: None,
        },
        restartable: true,
        evicted_once: false,
        long_build: false,
    }
}

fn id(i: usize) -> JobId {
    JobId(format!("j{i}"))
}

/// A generated graph: per job its own priority, user and blocked flags and the earlier jobs it needs; plus locks
/// (`lock k` held by a job) and waits on them.
#[derive(Clone, Debug)]
struct Graph {
    own: Vec<(u8, bool, bool, Vec<usize>)>,
    locks: Vec<(usize, usize)>,
    waits: Vec<(usize, usize)>,
}

fn graph() -> impl Strategy<Value = Graph> {
    (1usize..12).prop_flat_map(|n| {
        let jobs = prop::collection::vec(
            (
                1u8..=5,
                prop::bool::weighted(0.1),
                prop::bool::weighted(0.15),
                prop::collection::vec(0usize..n, 0..3),
            ),
            n,
        );
        let locks = prop::collection::vec((0usize..4, 0usize..n), 0..3);
        let waits = prop::collection::vec((0usize..n, 0usize..4), 0..4);
        (jobs, locks, waits).prop_map(|(own, locks, waits)| Graph { own, locks, waits })
    })
}

type Built = (Vec<Job>, Vec<(PathBuf, JobId)>, Vec<(JobId, PathBuf)>);

fn build(g: &Graph) -> Built {
    let jobs = g
        .own
        .iter()
        .enumerate()
        .map(|(i, (p, user, blocked, needs))| {
            let mut j = job(&id(i).0, Priority::from_number(*p), 0);
            j.spec.for_user = user.then(|| "the user asked".to_string());
            j.blocked_caller = *blocked;
            // Needs point at earlier jobs only, so the graph has no cycle.
            j.spec.needs = needs.iter().filter(|&&t| t < i).map(|&t| id(t)).collect();
            j
        })
        .collect();
    let path = |k: usize| PathBuf::from(format!("/lock/{k}"));
    let mut seen = std::collections::BTreeSet::new();
    let locks = g
        .locks
        .iter()
        .filter(|(k, _)| seen.insert(*k))
        .map(|&(k, h)| (path(k), id(h)))
        .collect();
    let waits = g.waits.iter().map(|&(w, k)| (id(w), path(k))).collect();
    (jobs, locks, waits)
}

proptest! {
    #[test]
    fn inheritance_is_monotone(g in graph(), lift in any::<prop::sample::Index>(), to in 1u8..=5) {
        let (jobs, locks, waits) = build(&g);
        let eff = effective_priorities(&jobs, &locks, &waits, &[]);
        for j in &jobs {
            prop_assert!(eff[&j.id] >= j.own, "{} fell below its own priority", j.id);
            for t in &j.spec.needs {
                prop_assert!(eff[t] >= eff[&j.id], "{t} is below its waiter {}", j.id);
            }
        }
        for (w, path) in &waits {
            if let Some((_, h)) = locks.iter().find(|(p, _)| p == path) {
                prop_assert!(eff[h] >= eff[w], "lock holder {h} is below its waiter {w}");
            }
        }
        // Raising one job's own priority never lowers anyone's.
        let mut lifted = jobs.clone();
        let i = lift.index(lifted.len());
        lifted[i].own = lifted[i].own.max(Priority::from_number(to));
        let eff2 = effective_priorities(&lifted, &locks, &waits, &[]);
        for j in &jobs {
            prop_assert!(eff2[&j.id] >= eff[&j.id], "lifting {} lowered {}", lifted[i].id, j.id);
        }
    }
}

/// One job a minute arrives (P2–P5) and one starts: the queue stays as long as its backlog, and higher work never
/// stops coming. Promotion and aging still start every job within three promotions, its expected time and the
/// backlog.
#[derive(Clone, Debug)]
struct Load {
    backlog: Vec<(u8, u32)>,
    arrivals: Vec<(u8, u32)>,
}

const TICK: u64 = 60;
const E_MAX: u32 = 60;

fn load() -> impl Strategy<Value = Load> {
    let one = (2u8..=5, 1u32..=E_MAX);
    (
        prop::collection::vec(one.clone(), 1..16),
        prop::collection::vec(one, 600),
    )
        .prop_map(|(backlog, arrivals)| Load { backlog, arrivals })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn no_starvation(l in load()) {
        let b = l.backlog.len() as u64;
        let bound = 3 * 3600 + u64::from(E_MAX) * 60 + (b + u64::from(E_MAX) + 2) * TICK;
        let mut minutes: HashMap<JobId, f64> = HashMap::new();
        let mut queue: Vec<Job> = Vec::new();
        let mut arrived: HashMap<JobId, u64> = HashMap::new();
        let mut started: HashMap<JobId, u64> = HashMap::new();
        let mut n = 0usize;
        let mut add = |queue: &mut Vec<Job>, minutes: &mut HashMap<JobId, f64>, (p, e): (u8, u32), at: u64| {
            let j = job(&id(n).0, Priority::from_number(p), at);
            n += 1;
            minutes.insert(j.id.clone(), f64::from(e));
            arrived.insert(j.id.clone(), at);
            queue.push(j);
        };
        for &x in &l.backlog {
            add(&mut queue, &mut minutes, x, 0);
        }
        let ticks = l.arrivals.len() as u64;
        for (t, &x) in l.arrivals.iter().enumerate() {
            let now = t as u64 * TICK;
            add(&mut queue, &mut minutes, x, now);
            let exp = |j: &JobId| Expected { minutes: minutes[j], cpu: 1.0, mem_p95_mib: Some(512), io_p95_mbps: None };
            let order = queue_order(&queue, &HashMap::new(), &exp, now);
            let head = order[0].clone();
            queue.retain(|j| j.id != head);
            started.insert(head, now);
        }
        let end = ticks * TICK;
        for (j, a) in &arrived {
            match started.get(j) {
                Some(s) => prop_assert!(s - a <= bound, "{j} waited {} s, over {bound}", s - a),
                None => prop_assert!(end - a <= bound, "{j} still waits after {} s, over {bound}", end - a),
            }
        }
    }
}

const KEYS: [&str; 3] = ["K1", "K2", "K3"];

fn pick_keys(mask: u8) -> Vec<String> {
    KEYS.iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, k)| k.to_string())
        .collect()
}

fn runner_trust(n: u8) -> RunnerTrust {
    [RunnerTrust::Mine, RunnerTrust::MyCloud, RunnerTrust::Shared][usize::from(n % 3)]
}

proptest! {
    #[test]
    fn a_job_never_goes_to_a_runner_its_trust_forbids(
        trust in 0u8..3,
        key_mask in 0u8..8,
        local_only in prop::bool::weighted(0.2),
        heavy in any::<bool>(),
        send in 0u8..3,
        cell in any::<bool>(),
        has_local in any::<bool>(),
        runners in prop::collection::vec((0u8..3, 0u8..8, 0u32..3600, any::<bool>()), 0..6),
    ) {
        let mut j = job("j", Priority::P3, 0);
        j.spec.trust = [JobTrust::Public, JobTrust::Private, JobTrust::PrivateKeys][usize::from(trust)];
        j.spec.keys = pick_keys(key_mask);
        j.spec.local_only = local_only;
        j.spec.weight = if heavy { Weight::Heavy } else { Weight::Light };
        let base = |name: String, local: bool, trust: RunnerTrust| Candidate {
            name,
            local,
            trust,
            keys_allowed: vec![],
            os: Default::default(),
            features: vec![],
            state: RunnerState::Ready,
            accept: Accept::All,
            link_bps: None,
            missing_bytes: 0,
            start_s: 0.0,
            wait_s: 0.0,
            speed: 1.0,
            history: vec![],
            cloud: None,
        };
        let mut cands = Vec::new();
        if has_local {
            cands.push(base("local".into(), true, RunnerTrust::Mine));
        }
        for (i, &(t, allowed, wait, accept_heavy)) in runners.iter().enumerate() {
            let mut c = base(format!("r{i}"), false, runner_trust(t));
            c.keys_allowed = pick_keys(allowed);
            c.wait_s = f64::from(wait);
            c.accept = if accept_heavy { Accept::Heavy } else { Accept::All };
            cands.push(c);
        }
        let ctx = PlaceCtx {
            eff: Priority::P3,
            send: [forseti::place::Send::All, forseti::place::Send::Heavy, forseti::place::Send::None][usize::from(send)],
            machines_cell_allows: cell,
            gates_allowed: false,
            cloud_after_s: 120.0,
            now: 0,
            commits_not_on_origin: 0,
        };
        match pick(&j, &cands, &ctx) {
            Pick::Runner(name) => {
                let c = cands.iter().find(|c| c.name == name).unwrap();
                prop_assert!(!c.local);
                prop_assert!(trust_ok(j.spec.trust, &j.spec.keys, c.trust, &c.keys_allowed),
                    "{:?} with keys {:?} went to {:?} allowed {:?}", j.spec.trust, j.spec.keys, c.trust, c.keys_allowed);
                prop_assert!(!j.spec.local_only);
            }
            Pick::Local => prop_assert!(has_local),
            Pick::Wait(_) => {}
        }
    }
}

fn cand(name: String, local: bool, trust: RunnerTrust) -> Candidate {
    Candidate {
        name,
        local,
        trust,
        keys_allowed: vec![],
        os: Default::default(),
        features: vec![],
        state: RunnerState::Ready,
        accept: Accept::All,
        link_bps: None,
        missing_bytes: 0,
        start_s: 0.0,
        wait_s: 0.0,
        speed: 1.0,
        history: vec![],
        cloud: None,
    }
}

fn hist(machine: &str, wall_s: f64, warm: bool, at: u64, disturbed: bool) -> HistRow {
    HistRow {
        key: "k".into(),
        machine: machine.into(),
        grant: Grant {
            cores: 1,
            mem_cap_mib: 1024,
            reserve_mib: 1024,
        },
        wall_s,
        cpu_s: wall_s,
        mem_peak_mib: 512,
        verdict: Verdict::Pass,
        disturbed,
        at,
        warm,
        disk_gib: None,
        io_mib: 0,
        sz: Default::default(),
    }
}

/// A generated runner: trust, allowed keys, wait, accepts heavy only, cloud terms (none, or whether the projection
/// fits), benched, missing bytes, a measured link rate.
type GenRunner = (u8, u8, u32, bool, Option<bool>, bool, u32, Option<u32>);

fn gen_runner() -> impl Strategy<Value = GenRunner> {
    (
        0u8..3,
        0u8..8,
        0u32..3600,
        prop::bool::weighted(0.2),
        prop::option::weighted(0.3, any::<bool>()),
        prop::bool::weighted(0.15),
        0u32..2_000_000_000,
        prop::option::of(1u32..2_000_000_000),
    )
}

proptest! {
    /// Learning changes estimates only: the trust filter, the pin, the modes, the runner's state and the cloud's
    /// terms hold whatever was learned. With nothing learned and no warmth known it is the static rule, with no
    /// history every estimate is the default, and the same inputs give the same pick whatever order they were
    /// learned in.
    #[test]
    fn rules_still_hold_under_learning(
        trust in 0u8..3,
        key_mask in 0u8..8,
        local_only in prop::bool::weighted(0.2),
        heavy in any::<bool>(),
        eff in 1u8..=5,
        send in 0u8..3,
        cell in any::<bool>(),
        has_local in any::<bool>(),
        runners in prop::collection::vec(gen_runner(), 0..5),
        rows in prop::collection::vec((0usize..6, 1u32..3600, any::<bool>(), 0u64..100, prop::bool::weighted(0.2)), 0..12),
        links in prop::collection::vec((0usize..6, 1u32..2_000_000_000), 0..6),
        speeds in prop::collection::vec((0usize..6, 0usize..6, 1u32..60), 0..8),
        warm_bits in 0u8..64,
    ) {
        let mut j = job("j", Priority::from_number(eff), 0);
        j.spec.trust = [JobTrust::Public, JobTrust::Private, JobTrust::PrivateKeys][usize::from(trust)];
        j.spec.keys = pick_keys(key_mask);
        j.spec.local_only = local_only;
        j.spec.weight = if heavy { Weight::Heavy } else { Weight::Light };
        let send = [forseti::place::Send::All, forseti::place::Send::Heavy, forseti::place::Send::None][usize::from(send)];
        let mut cands = Vec::new();
        if has_local {
            cands.push(cand("local".into(), true, RunnerTrust::Mine));
        }
        for (i, &(t, allowed, wait, accept_heavy, cloud, benched, missing, link)) in runners.iter().enumerate() {
            let mut c = cand(format!("r{i}"), false, runner_trust(t));
            c.keys_allowed = pick_keys(allowed);
            c.wait_s = f64::from(wait);
            c.accept = if accept_heavy { Accept::Heavy } else { Accept::All };
            c.cloud = cloud.map(|projection_ok| CloudTerms { projection_ok, cap: "cap".into() });
            if benched {
                c.state = RunnerState::Benched("disk".into());
            }
            c.missing_bytes = u64::from(missing);
            c.link_bps = link.map(f64::from);
            c.speed = 1.0 + (i as f64) / 4.0;
            cands.push(c);
        }
        let names: Vec<String> = cands.iter().map(|c| c.name.clone()).chain(["gone".to_string()]).collect();
        let name = |i: usize| names[i % names.len()].clone();
        let history: Vec<HistRow> = rows
            .iter()
            .map(|&(m, wall, warm, at, disturbed)| hist(&name(m), f64::from(wall), warm, at, disturbed))
            .collect();
        for c in &mut cands {
            c.history = history.clone();
        }
        // Each key learned once (the last value wins), then inserted forwards and backwards.
        let link_vals: std::collections::BTreeMap<String, f64> =
            links.iter().map(|&(i, bps)| (name(i), f64::from(bps))).collect();
        let speed_vals: std::collections::BTreeMap<(String, String), f64> =
            speeds.iter().map(|&(a, b, r)| ((name(a), name(b)), f64::from(r) / 10.0)).collect();
        let learn = |rev: bool| {
            let mut l = Learned::default();
            let mut ls: Vec<_> = link_vals.iter().collect();
            let mut ss: Vec<_> = speed_vals.iter().collect();
            if rev {
                ls.reverse();
                ss.reverse();
            }
            for (k, v) in ls {
                l.link_bps.insert(
                    (k.clone(), forseti::learn::Dir::ToRunner),
                    Ewma { value: Some(*v) },
                );
            }
            for (k, v) in ss {
                l.speed.insert(k.clone(), Ewma { value: Some(*v) });
            }
            l
        };
        let learned = learn(false);
        let warm_of = |c: &Candidate| {
            let i = names.iter().position(|n| *n == c.name).unwrap();
            Some(Warmth { slot_near: warm_bits & (1 << i) != 0, images_present: warm_bits & (1 << ((i + 3) % 6)) != 0 })
        };
        let ctx = PlaceCtx {
            eff: Priority::from_number(eff),
            send,
            machines_cell_allows: cell,
            gates_allowed: false,
            cloud_after_s: 120.0,
            now: 0,
            commits_not_on_origin: 0,
        };
        let got = pick_with(&j, &cands, &ctx, &learned, &warm_of);
        prop_assert_eq!(&pick_with(&j, &cands, &ctx, &learn(true), &warm_of), &got);
        prop_assert_eq!(&pick_with(&j, &cands, &ctx, &learned, &warm_of), &got);
        let total = |c: &Candidate| finish_with(&j, c, 0, &learned, warm_of(c)).total_s;
        let passes = |c: &Candidate| filter(&j, c, send, cell, ctx.commits_not_on_origin).is_ok();
        let best_own = cands
            .iter()
            .filter(|c| c.cloud.is_none() && passes(c))
            .map(total)
            .fold(f64::INFINITY, f64::min);
        match &got {
            Pick::Runner(n) => {
                let c = cands.iter().find(|c| c.name == *n).unwrap();
                prop_assert!(!c.local && passes(c));
                prop_assert!(trust_ok(j.spec.trust, &j.spec.keys, c.trust, &c.keys_allowed));
                prop_assert!(!j.spec.local_only);
                if let Some(terms) = &c.cloud {
                    prop_assert!(terms.projection_ok && eff <= 3);
                    prop_assert!(best_own - total(c) >= 120.0);
                }
            }
            Pick::Local => prop_assert!(has_local && passes(&cands[0])),
            Pick::Wait(_) => prop_assert!(best_own.is_infinite(), "an own machine passed but the job waits"),
        }
        // Nothing learned and no warmth known: exactly the static rule.
        prop_assert_eq!(pick_with(&j, &cands, &ctx, &Learned::default(), &|_| None), pick(&j, &cands, &ctx));
        // No history: every estimate is the default, whatever was learned.
        for c in &cands {
            let mut bare = c.clone();
            bare.history.clear();
            prop_assert_eq!(finish_with(&j, &bare, 0, &learned, warm_of(c)).expected_s, history::DEFAULT_MINUTES * 60.0);
        }
    }
}

proptest! {
    /// Within one priority every project's first job comes within a bound set by the use gaps and weights alone,
    /// however many jobs the other projects queue; each project keeps its own order and nothing is lost.
    #[test]
    fn nothing_starves_under_fairness(
        projects in prop::collection::vec((0u32..7200, 1u32..8), 1..5),
        jobs in prop::collection::vec(0usize..5, 1..60),
    ) {
        let np = projects.len();
        let order: Vec<JobId> = jobs.iter().enumerate().map(|(i, p)| JobId(format!("{}-{i}", p % np))).collect();
        let eff: HashMap<JobId, Priority> = order.iter().map(|j| (j.clone(), Priority::P4)).collect();
        let project = |j: &JobId| j.0.split('-').next().unwrap().to_string();
        let usage: HashMap<String, f64> = projects.iter().enumerate().map(|(i, (u, _))| (i.to_string(), f64::from(*u))).collect();
        let weights: HashMap<String, f64> = projects.iter().enumerate().map(|(i, (_, w))| (i.to_string(), f64::from(*w) / 2.0)).collect();
        let mut drr = Drr::default();
        let q = drr.quantum_s;
        let owner = |j: &JobId| FairOwner::of(ProjectId(project(j)));
        let usage_by: HashMap<ProjectId, f64> = usage.iter().map(|(k, v)| (ProjectId(k.clone()), *v)).collect();
        let weights_by: HashMap<ProjectId, f64> = weights.iter().map(|(k, v)| (ProjectId(k.clone()), *v)).collect();
        let out = drr.order(&order, &eff, &owner, &usage_by, &weights_by);
        let mut sorted_in = order.clone();
        sorted_in.sort();
        let mut sorted_out = out.clone();
        sorted_out.sort();
        prop_assert_eq!(sorted_in, sorted_out);
        let of = |v: &[JobId], p: &str| v.iter().filter(|j| project(j) == p).cloned().collect::<Vec<_>>();
        let present: std::collections::BTreeSet<String> = order.iter().map(&project).collect();
        let credit = |p: &str| usage[p] / weights[p];
        for p in &present {
            prop_assert_eq!(of(&order, p), of(&out, p), "project {} reordered", p);
            let bound: f64 = present
                .iter()
                .filter(|o| *o != p && credit(o) <= credit(p))
                // + 1e-6: the charges add up in floating point, so a gap of exactly k charges may allow k + 1 picks
                .map(|o| ((credit(p) - credit(o)) * weights[o.as_str()] / q + 1e-6).floor() + 1.0)
                .sum();
            let first = out.iter().position(|j| &project(j) == p).unwrap();
            prop_assert!(first as f64 <= bound + 1e-9, "project {}'s first job at {} over {}", p, first, bound);
        }
    }
}

proptest! {
    /// §4.8: whatever its kind, age, pins and the rules, an item in use is never evictable (active beats pinned beats
    /// age).
    #[test]
    fn state_of_never_calls_an_active_item_evictable(
        kind in 0usize..forseti::disk::ItemKind::ALL.len(),
        last_used in 0u64..20_000_000,
        now in 0u64..20_000_000,
        pinned in any::<bool>(),
        build_idle_s in 0u64..200_000,
        other_idle_s in 0u64..400_000,
    ) {
        use forseti::disk::{DiskItem, DiskRules, ItemKind, ItemState, state_of};
        use std::collections::BTreeSet;
        let item = DiskItem {
            id: "x".into(),
            kind: ItemKind::ALL[kind],
            owner: "alpha".into(),
            machine: "m".into(),
            bytes: 1,
            last_used,
            created: last_used,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        };
        let r = DiskRules { build_idle_s, other_idle_s, recording_idle_s: 0, ..DiskRules::standard() };
        let active: BTreeSet<String> = ["x".to_string()].into();
        let pins: BTreeSet<String> = if pinned { active.clone() } else { BTreeSet::new() };
        prop_assert_eq!(state_of(&item, now, &active, &pins, &r), ItemState::Active);
        let s = state_of(&item, now, &BTreeSet::new(), &pins, &r);
        prop_assert!(!(pinned && s == ItemState::Evictable));
    }
}

// A build or copy that a held consumer waits for takes the consumer's priority (runners repair batch 1: an input build,
// `deps-cargo`, goes with the highest priority of the jobs that wait for it), and a raise anywhere never lowers
// anyone.
proptest! {
    #[test]
    fn a_maker_goes_with_the_highest_consumer_that_waits_for_it(
        g in graph(),
        pairs in prop::collection::vec((any::<prop::sample::Index>(), any::<prop::sample::Index>()), 0..6),
    ) {
        let (jobs, locks, waits) = build(&g);
        let makes: Vec<(JobId, JobId)> = pairs
            .iter()
            .map(|(c, m)| (jobs[c.index(jobs.len())].id.clone(), jobs[m.index(jobs.len())].id.clone()))
            .collect();
        let eff = effective_priorities(&jobs, &locks, &waits, &makes);
        let without = effective_priorities(&jobs, &locks, &waits, &[]);
        for (consumer, maker) in &makes {
            prop_assert!(eff[maker] >= eff[consumer], "{maker} is below its consumer {consumer}");
        }
        for j in &jobs {
            prop_assert!(eff[&j.id] >= without[&j.id], "a maker edge lowered {}", j.id);
        }
    }
}

// The queue order never puts a job behind one of a lower priority (the priority the order reads: the effective one, or
// the own one promoted by its wait).
proptest! {
    #[test]
    fn the_order_never_puts_a_lower_priority_ahead(
        g in graph(),
        waited in prop::collection::vec(0u64..(6 * 3600), 12),
    ) {
        let (mut jobs, locks, waits) = build(&g);
        let now = 100_000u64;
        for (j, w) in jobs.iter_mut().zip(&waited) {
            j.submitted = now - w;
        }
        let eff = effective_priorities(&jobs, &locks, &waits, &[]);
        let exp = |_: &JobId| Expected { minutes: 5.0, cpu: 1.0, mem_p95_mib: None, io_p95_mbps: None };
        let order = queue_order(&jobs, &eff, &exp, now);
        prop_assert_eq!(order.len(), jobs.len());
        let prio = |id: &JobId| {
            let j = jobs.iter().find(|j| &j.id == id).unwrap();
            ordered_priority(j, &eff, now)
        };
        for pair in order.windows(2) {
            prop_assert!(prio(&pair[0]) >= prio(&pair[1]), "{} is ahead of {}", pair[0], pair[1]);
        }
    }
}

// One tick on one machine, as the hub's `place` runs it: the queue in order, the head's reservation, then each job in
// order starts when it fits what is left and the reservation lets it ([`head_protection`]). A job of higher priority
// that fits and is not held for the head always starts before a lower one takes the room; and a job that starts while
// the head waits ends by the head's reserved start, so the head's start never moves.
proptest! {
    #[test]
    fn a_higher_priority_that_fits_is_never_held_behind_a_lower_one(
        avail in 4000u64..40_000,
        running_jobs in prop::collection::vec((500u64..4000, 60u64..3600), 0..4),
        queued in prop::collection::vec((1u8..=5, 128u64..9000, 1u32..120, 0u64..7200), 1..10),
    ) {
        let now = 100_000u64;
        let limits = Limits::for_role(MachineRole::Dedicated, avail + 8192, 64);
        let mut m = machine(MachineRole::Dedicated, avail, now);
        let mut ends: HashMap<JobId, u64> = HashMap::new();
        for (i, (mem, end_in)) in running_jobs.iter().enumerate() {
            let name = format!("run{i}");
            let g = Grant { cores: 1, mem_cap_mib: *mem, reserve_mib: *mem };
            m.running.push(running(&name, Priority::P4, now - 100, &g, 10.0));
            ends.insert(JobId(name), now + end_in);
        }
        let b0 = budget(&m, &limits);
        let jobs: Vec<Job> = queued
            .iter()
            .enumerate()
            .map(|(i, (p, mem, _, w))| {
                let mut j = job(&format!("q{i}"), Priority::from_number(*p), now - w);
                j.spec.mem_mib = Range { min: *mem, max: *mem };
                j.spec.cores = Range { min: 1, max: 1 };
                j
            })
            .collect();
        let minutes = |id: &JobId| {
            let i: usize = id.0[1..].parse().unwrap();
            f64::from(queued[i].2)
        };
        let exp = |id: &JobId| Expected { minutes: minutes(id), cpu: 1.0, mem_p95_mib: None, io_p95_mbps: None };
        let eff = effective_priorities(&jobs, &[], &[], &[]);
        let order = queue_order(&jobs, &eff, &exp, now);
        let need_of = |id: &JobId| {
            let j = jobs.iter().find(|j| &j.id == id).unwrap();
            Need { mem_mib: j.spec.mem_mib.min, cpu: 1.0 }
        };
        let needs: Vec<(JobId, Need)> = order.iter().map(|id| (id.clone(), need_of(id))).collect();
        let prio = |id: &JobId| {
            let j = jobs.iter().find(|j| &j.id == id).unwrap();
            ordered_priority(j, &eff, now)
        };
        let ordered: HashMap<JobId, Priority> = order.iter().map(|id| (id.clone(), prio(id))).collect();
        let r = reservation(&needs, &ordered, &[(&m, b0)], &ends).filter(|r| r.at > now);
        let mut left = b0;
        let mut started: Vec<JobId> = vec![];
        // (job, fits what is left at its turn, held for the head)
        let mut turns: Vec<(JobId, bool, bool)> = vec![];
        for id in &order {
            let need = need_of(id);
            let fits = left.mem_mib >= need.mem_mib as i64 && left.cpu >= need.cpu;
            let held = fits
                && head_protection(id, ordered[id], "m", minutes(id) * 60.0, r.as_ref(), now).is_err();
            if fits && !held {
                left.mem_mib -= need.mem_mib as i64;
                left.cpu -= need.cpu;
                started.push(id.clone());
            }
            turns.push((id.clone(), fits, held));
        }
        // a job that fits and is not held for the head starts, whatever follows it
        for (id, fits, held) in &turns {
            prop_assert_eq!(started.contains(id), *fits && !*held);
        }
        // no job started ahead of a higher one that fit and was held for something else than the head
        for (j, fits, held) in &turns {
            if started.contains(j) || !fits {
                continue;
            }
            prop_assert!(*held, "{j} fits and is not held, and did not start");
        }
        if let Some(r) = &r {
            // the head's start never moves: whatever starts beside it is over by then (it is of lower priority, or it
            // is the head itself)
            for id in &started {
                if *id == r.job {
                    continue;
                }
                prop_assert!(
                    expected_end(now, minutes(id) * 60.0) <= r.at || ordered[id] > r.priority,
                    "{id} starts beside the head {} and ends after its start",
                    r.job
                );
            }
        }
    }
}
