//! The queue state: one [`Core`], everything the queue keeps beside the job store. [`Core::handle`] takes the messages
//! that change it; the queue's owner thread holds it and no other thread does ([`super::owner`]).

use forseti::estimate::UsualFrom;

use super::wake::{LinkWake, Wake};
use super::*;

/// A submit's reply: its own start, or why the job may not enter.
pub(super) type SubmitReply = tokio::sync::oneshot::Sender<Result<Submitted, String>>;

/// What the owner did with a job that was sent to it.
pub enum Submitted {
    /// It entered: its own start (its slot) when the batch's tick placed it here, none when it waits.
    New(Option<Slot>),
    /// Its request made a job before: that job's id.
    Before(String),
}

/// What a job whose process is gone left, for the restore to take it by.
pub type LeftBy = Box<dyn Fn(&saman::Blocking, &jb::Job) -> jb::adopt::Left + Send>;

/// Who says which jobs' processes here live at a restore.
pub enum Alive {
    /// The kernel, about each job's process in the job store ([`jb::adopt::kernel`]), and the job layer about one that is
    /// gone: the hub's one way.
    Kernel(LeftBy),
    /// These jobs' processes live, the others' are gone: a test's queue, whose jobs have no real process.
    #[cfg(any(test, feature = "test-support"))]
    Ids(std::collections::HashSet<String>),
}

impl Alive {
    /// What it says of J, read on B.
    pub(super) fn found<'a>(
        &'a self,
        b: &'a saman::Blocking,
    ) -> Box<dyn Fn(&jb::Job) -> jb::Found + 'a> {
        match self {
            Alive::Kernel(left) => {
                let kernel = jb::adopt::kernel(b);
                Box::new(move |j| jb::adopt::of_job(j, &kernel, &|j| left(b, j)))
            }
            #[cfg(any(test, feature = "test-support"))]
            Alive::Ids(ids) => Box::new(move |j| {
                if ids.contains(&j.id) {
                    jb::Found::Alive
                } else {
                    jb::Found::Lost(jb::Lost::ProcessGone)
                }
            }),
        }
    }
}

/// What the owner thread takes, one batch at a time (`super::owner`). [`Core::handle`] takes the two that change the
/// state alone; the others need the queue's own methods, so the owner runs them.
pub(super) enum Msg {
    /// A pass and a placement are asked for (a job ended, a test, the job layer): graces that ended, every queued job
    /// placed or told why it waits ([`Queue::tick_in`]).
    Tick,
    /// The test's ask to settle ([`Queue::settle_owner`]): it is answered when the owner has ended its batch (its pass made, its
    /// output sent), so a test that fed events reads what the one driver made of them. Answered before a restore, as a
    /// setup is.
    #[cfg(any(test, feature = "test-support"))]
    Settle(
        super::hand::Upto,
        tokio::sync::oneshot::Sender<Vec<Outcome>>,
    ),
    /// The clock reached the deadline the owner published ([`Queue::next_due_in`]): the pass, and the placement.
    Due,
    /// The use of the jobs that run here is read (the interval of [`super::wake::SAMPLE`], while one runs): the machine's
    /// ladder acts on it ([`Queue::sample_in`]).
    Sample,
    /// A runner's link event ([`Queue::link_in`]).
    Link(Box<LinkEvent>),
    /// A job enters the queue, unless its REQUEST made one before; the reply is [`Submitted`], or why it may not enter.
    Submit {
        s: Box<Submit>,
        request: Option<Request>,
        reply: SubmitReply,
    },
    /// A closure that sends its own reply ([`Queue::ask_owner`]); it holds the state for its turn.
    Ask(OwnerFn),
    /// A closure run at once, even before the restore has run ([`Queue::setup_ask`]): what the hub's start reads and
    /// registers (the settings' readers, the disk sources, the job store's bus, this machine as a runner) and what its
    /// restart story reads of the store. Every other message waits for the restore.
    Setup(OwnerFn),
    /// The job layer carried out these checks' ends: the store acknowledges them.
    Told(Vec<String>),
    /// The queue's restart story, read from the job store: the owner holds every other message until it has run.
    /// Its answer: the jobs here whose process the restart adopted (the job layer watches them again).
    Restore {
        kept: Box<Kept>,
        alive: Alive,
        reply: tokio::sync::oneshot::Sender<std::collections::HashSet<String>>,
    },
    /// The job store's writer acknowledged a batch, or failed: what waited for the ack runs, or the owner ends.
    Acked,
    /// File work WHAT is done on the queue's file thread ([`Queue::file_effect`]): THEN takes its result, the transition
    /// that needed it.
    FileDone {
        what: &'static str,
        then: super::files::Done,
    },
    /// The queue is gone: the owner thread ends.
    Stop,
}

/// What a message did that the job layer carries out: the starts, the evictions and the outcomes. A link event
/// starts and evicts nothing.
pub(super) type Effects = Ticked;

/// A closure the owner thread runs over the queue and its state, with the owner thread's [`saman::Blocking`] token: the
/// token never crosses from the asking thread (it is not `Send`), so the owner gives its own.
pub(super) type OwnerFn = Box<dyn FnOnce(&saman::Blocking, &Queue, &mut Core) + Send>;

pub(crate) struct Core {
    /// Every job's one truth ([`super::job::Store`]): the queue keeps no job of its own, and reads it at every look.
    pub(super) store: jb::Store,
    /// What waits for the job store's writer to acknowledge the batch that holds its transition ([`super::gate`]): the
    /// frames to runners, the answers, what the job layer gets. The runners' sessions hold the same gate.
    pub(super) gate: Arc<super::gate::Gate>,
    /// The ends the store gave outside a tick (a release, a stop), for the job layer at the next tick.
    pub(super) outbox: Vec<Outcome>,
    /// The reader of `jobs.sizing` ([`Queue::read_sizing`]), asked at every sizing; none: the defaults.
    pub(super) sizing: Option<SizingRead>,
    /// When the store's retention last began ([`jb::retention`]): at the open, the last whole one that the file knows, 0
    /// for none.
    pub(super) store_pruned: u64,
    /// The reader of the `retention.*` bounds ([`Queue::read_retention`]), asked at each run; none: the defaults.
    pub(super) retention: Option<RetentionRead>,
    /// The store's writer stalls now ([`jb::Behind::stalled`]): the stall was reported once, for this episode.
    pub(super) writer_stalled: bool,
    /// The reader of `jobs.wait-limit` ([`Queue::read_wait_limit`]), asked at every transition; none: the default.
    pub(super) wait_limit: Option<WaitLimit>,
    /// The reader of `jobs.quiet-minutes` ([`Queue::read_quiet_minutes`]), asked at every read of a quiet mark; none:
    /// the default.
    pub(super) quiet_minutes: Option<QuietRead>,
    /// The reader of `jobs.manifests-per-key` ([`Queue::read_manifests_per_key`]), asked at the end of a recorded job;
    /// none: the default.
    pub(super) manifests_per_key: Option<super::asks::ManifestsRead>,
    /// The live facts of the running jobs (their tests, when they last showed life): this state is their one writer.
    pub(super) live: super::live::Live,
    /// What each job here used at this tick's reading of its slice (MiB): an observation keyed by the store's jobs
    /// here, never what runs here (that is the store's, [`Core::local_running`]).
    pub(super) measured: BTreeMap<String, u64>,
    /// The jobs here whose slice couldn't be read, said once each; and how many times that was said.
    pub(super) unread: BTreeSet<String>,
    pub(super) unread_said: u32,
    /// The sizing warnings said already, each once ([`Core::settings_of`]).
    sizing_said: std::sync::Mutex<BTreeSet<String>>,
    pub(super) drr: Drr,
    pub(super) attempts: attempts::Core,
    pub(super) runners: BTreeMap<String, Remote>,
    pub(super) syncs: BTreeMap<(String, u32), SyncSt>,
    /// The hash of each returned file that is still coming, by (job, `patch` or `outputs`): taken of each piece as it is
    /// written, so no turn of the owner reads the file back.
    pub(super) returned_hashes: BTreeMap<(String, String), sha2::Sha256>,
    /// The started attempts of keyed jobs: the keys sent to each so far.
    pub(super) keyed: BTreeMap<(String, u32), Vec<String>>,
    /// Each job's rows so far, by attempt (`rq_rows`).
    pub(super) rows: BTreeMap<String, Rows>,
    /// The logs that are being read before their jobs go back to the queue ([`super::row_reads`]).
    pub(super) row_reads: super::row_reads::RowReads,
    /// The jobs whose last log is not aside yet: no machine gets them before ([`super::log_aside`]).
    pub(super) logs_aside: super::log_aside::LogsAside,
    /// The last runs of each history key on each machine (`rq_history`), and what placement learned from all of them.
    pub(super) history: BTreeMap<String, BTreeMap<String, Vec<HistRow>>>,
    pub(super) learned: Learned,
    /// What each job's placing on a runner expected of it, by job (read through [`Core::on_runners`]: where it is, is
    /// the store's phase).
    pub(super) on: BTreeMap<String, OnMachine>,
    /// The room that each runner keeps for a waiting job, and the jobs that do not fit there even alone. One writer:
    /// [`forseti::room::step`], called by the placement pass.
    pub(super) rooms: BTreeMap<String, forseti::room::Room>,
    /// The machine each session's next jobs go to, as the user moved the session (`machines/move`); kept in
    /// `asession.machine` and restored with the rest ([`Kept`]).
    pub(super) prefs: BTreeMap<String, Machine>,
    /// Every machine's disk as its runner reports it, the pins sent and the orders (editing-model design §4.8).
    pub(super) disk: super::disk::DiskRegister,
    /// How many writes of the disk's recording failed since the start ([`super::disk_runs`]): the writer counts, the report
    /// says it.
    pub(super) disk_fails: Arc<std::sync::atomic::AtomicU64>,
    /// The number of disk jobs that each machine's disk takes well, as `jobs.db` says it ([`super::disk_limit`]).
    pub(super) disk_limit: super::disk_limit::DiskLimit,
    /// What each project allows its jobs to pull or run ([`super::allow`]).
    pub(super) allow: crate::runners::allow::Allow,
    /// This machine's opt-in features per project (`ratatoskr runner feature local FEATURE on --project P`): a copy of its
    /// registry record's, written by the registry ([`Queue::set_local_features`]).
    pub(super) local_enabled: BTreeSet<(Feature, ProjectId)>,
    /// The runners the user paused (`runner pause`): a copy of their registry records' pause, written by the registry
    /// ([`Queue::set_paused`]). This machine's is its runner's `jobs_on`.
    pub(super) paused: BTreeSet<String>,
    /// The runners that take no job on battery (`runner profile NAME --battery-ok off`): the same kind of copy
    /// ([`Queue::set_battery_pause`]). This machine's is its runner's `battery_ok`.
    pub(super) battery_paused: BTreeSet<String>,
    /// The copies in flight, by copy job id: each one's relay of chunks ([`crate::runners::artifact::copy`]). The copy's
    /// state is the artifact store's `Copying` row; the relay is only the stream on the links, and a restart ends it.
    pub(super) relays: BTreeMap<String, crate::runners::artifact::copy::Relay>,
    /// Who watches which runner's resource stream and who waits for its history (Task 38).
    pub(super) telemetry: super::telemetry::Relay,
    /// When this machine's next disk pass is due (seconds since the epoch; every ten minutes).
    pub(super) local_disk_next: u64,
    /// This tick's drains (design §5.6): each machine a whole-machine timing run has, while it waits to start there
    /// or runs; no other job starts on it. The highest P1–P2 priority pending, while that holds every drain back.
    pub(super) drains: BTreeMap<String, String>,
    pub(super) drain_behind: Option<Priority>,
    /// When each machine's drain began (`forseti::drain_abandon`'s and `drain_may_evict_p5`'s start); until when a
    /// drain that gave up stays off; this tick's whole-machine runs whose drain gave up; and the jobs a drain evicted
    /// (once each).
    pub(super) drain_since: BTreeMap<String, u64>,
    pub(super) drain_off: BTreeMap<String, u64>,
    pub(super) drain_gave_up: BTreeSet<String>,
    pub(super) drain_evicted: BTreeSet<String>,
    /// The waits told once ([`super::checks`]); the checks under way, the jobs in flight and the passes are the job
    /// store's.
    pub(super) checks: super::checks::Checks,
    /// What the announcements said last of each waiting job ([`super::waits::Said`]); its waits are the store's.
    pub(super) said: super::waits::Said,
    /// The resource graph's part of the jobs at the last look (the disk items' part is `graph_stored`; [`super::graph`]). The events are the store's: a past time is replayed from
    /// `graph_event` when asked, never held here.
    pub(super) graph: super::graph::Graph,
    /// The disk items each machine held at the last look, compared when the register says that they changed.
    pub(super) graph_stored: super::graph::Stored,
    /// What the jobs' part was last built from; none: build it at the next look.
    pub(super) graph_facts: Option<super::graph::Facts>,
    /// How many times the jobs' part was built, how many disk items were compared, and the events made.
    pub(super) graph_built: u64,
    pub(super) graph_disk_looked: u64,
    pub(super) graph_events: u64,
    /// The progress guard's stops not yet said ([`Queue::guard_stop`]).
    pub(super) stops: Vec<super::checks::Notice>,
    /// The guard's line of each local job under it (job id to line), as of its last reading.
    pub(super) guards: BTreeMap<String, String>,
    /// The log routes of the attempts ([`Routes`]): this state is their one writer.
    pub(super) routes: Arc<Routes>,
    /// The restart story has run (a restore). Until it has, the owner runs only setups and the writer's acks, and holds
    /// every other message. Its one writer is the owner's loop ([`super::owner`]); a rebuild starts unrestored.
    pub(super) restored: bool,
    /// What the messages of this batch asked of the owner at its end ([`super::wake`]). Its one writer is the owner's
    /// thread; a pass clears it. A new or rebuilt state asks for one pass.
    pub(super) wake: Wake,
    /// The last placement stopped because the job store's writer was behind: its next ack places again.
    pub(super) behind_hold: bool,
    /// What the link events of a hand-fed queue made, until a test's settle takes it: a settle may come in a later batch
    /// than the event's, and the outcomes are not lost with the batch. Its one writer is the owner's thread.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) taken: Vec<Outcome>,
}

impl Core {
    /// How many manifests one `(stage, unit, fixed part)` keeps: `jobs.manifests-per-key` as the settings say now, at
    /// least 1 (never kept: a change applies to the next recorded end).
    pub(super) fn manifests_per_key(&self) -> usize {
        self.manifests_per_key
            .as_ref()
            .map_or(jb::recorded::MANIFESTS_PER_KEY, |r| r() as usize)
            .max(1)
    }

    /// Whether the machine's use is read on the sampler's beat: a job runs here. (A job that waits for this machine
    /// waits for its serve's next `state` or pull, which are events.)
    pub(super) fn wants_sampling(&self) -> bool {
        self.store.any_here()
    }

    /// MSG at NOW changes the state (Q is the queue that holds it, for what it does beside the state): the effects
    /// for the job layer.
    pub(super) fn handle(&mut self, b: &saman::Blocking, q: &Queue, msg: Msg, now: u64) -> Effects {
        match msg {
            // a pass and a placement were asked for: a job ended, the job layer, the clock, a test
            Msg::Tick | Msg::Due => {
                self.wake = self.wake.or(Wake::BOTH);
                self.pass(b, q, now)
            }
            // what the local jobs use, read on the interval of the sample: the ladder acts on it
            Msg::Sample => q.sample_in(b, self, now),
            Msg::Link(ev) => {
                let kind = LinkWake::of(&ev);
                let before = (kind == LinkWake::ByKey).then(|| self.wake_key());
                let outcomes = q.link_in(b, self, *ev, now);
                self.wake = self.wake.or(match kind {
                    LinkWake::Never => Wake::NONE,
                    LinkWake::Always => Wake::BOTH,
                    LinkWake::ByKey if before == Some(self.wake_key()) => Wake::NONE,
                    LinkWake::ByKey => Wake::BOTH,
                });
                Effects {
                    outcomes,
                    ..Effects::default()
                }
            }
            // the owner thread takes these itself
            Msg::Submit { .. }
            | Msg::Ask(_)
            | Msg::Setup(_)
            | Msg::Told(_)
            | Msg::Restore { .. }
            | Msg::Acked
            | Msg::FileDone { .. }
            | Msg::Stop => Effects::default(),
            #[cfg(any(test, feature = "test-support"))]
            Msg::Settle(..) => Effects::default(),
        }
    }

    /// The queue's state over STORE, nothing else known yet; LOGS: the jobs' folders (`<state>/hub/exec`).
    pub(super) fn new(store: jb::Store) -> Core {
        // the allow-lists are the store's own rows; this machine's opt-ins and the pauses come from the registry's records
        let (rows, lost) = store.boot_allow();
        let allow = crate::runners::allow::Allow::from_rows(rows).with_lost(lost);
        let store_pruned = store.boot_retained_at();
        Core {
            store,
            gate: Default::default(),
            outbox: vec![],
            sizing: None,
            store_pruned,
            retention: None,
            writer_stalled: false,
            wait_limit: None,
            quiet_minutes: None,
            manifests_per_key: None,
            live: Default::default(),
            measured: Default::default(),
            unread: Default::default(),
            unread_said: 0,
            sizing_said: Default::default(),
            drr: Default::default(),
            attempts: Default::default(),
            runners: Default::default(),
            syncs: Default::default(),
            returned_hashes: Default::default(),
            keyed: Default::default(),
            rows: Default::default(),
            row_reads: Default::default(),
            logs_aside: Default::default(),
            history: Default::default(),
            learned: Default::default(),
            on: Default::default(),
            rooms: Default::default(),
            prefs: Default::default(),
            disk: Default::default(),
            disk_fails: Default::default(),
            disk_limit: Default::default(),
            allow,
            local_enabled: Default::default(),
            paused: Default::default(),
            battery_paused: Default::default(),
            relays: Default::default(),
            telemetry: Default::default(),
            local_disk_next: 0,
            drains: Default::default(),
            drain_behind: None,
            drain_since: Default::default(),
            drain_off: Default::default(),
            drain_gave_up: Default::default(),
            drain_evicted: Default::default(),
            checks: Default::default(),
            said: Default::default(),
            graph: Default::default(),
            graph_stored: Default::default(),
            graph_facts: None,
            graph_built: 0,
            graph_disk_looked: 0,
            graph_events: 0,
            stops: vec![],
            guards: Default::default(),
            routes: Default::default(),
            restored: false,
            wake: Wake::BOTH,
            behind_hold: false,
            #[cfg(any(test, feature = "test-support"))]
            taken: vec![],
        }
    }

    /// Learns from ROW, then keeps it among the rows of its key on its machine that [`forseti::estimate::keep`] keeps
    /// (the rows the estimate, the warm mode and the CPU limit read). The `at` of every row it dropped is returned: the
    /// table drops them with the same call ([`Queue::record_run`]).
    pub(super) fn learn(&mut self, row: HistRow, settings: &forseti::SizingSettings) -> Vec<u64> {
        let all = self.history_of(&row.key);
        self.learned.observe_run(&row, &all, &settings.history);
        let runs = self
            .history
            .entry(row.key.clone())
            .or_default()
            .entry(row.machine.clone())
            .or_default();
        runs.push(row);
        let keep = forseti::estimate::keep(runs, settings);
        let mut dropped = vec![];
        let mut kept = keep.into_iter();
        runs.retain(|r| {
            let k = kept.next().unwrap_or(true);
            if !k {
                dropped.push(r.at);
            }
            k
        });
        dropped
    }

    /// The runs of KEY on every machine.
    pub(super) fn history_of(&self, key: &str) -> Vec<HistRow> {
        self.history
            .get(key)
            .map(|m| m.values().flatten().cloned().collect())
            .unwrap_or_default()
    }

    /// This machine's room in use: the store's jobs running or stopping here, each with the room its placing kept on
    /// it (a server takes none), lifted to its effective priority in EFF, and its use as this tick measured it. Read
    /// at every look: a job holds its room until the transition that sees its process exit.
    pub(super) fn local_running(&self, eff: &HashMap<JobId, Priority>) -> Vec<RunningJob> {
        self.store
            .live_arcs()
            .into_iter()
            .filter(|j| j.phase.here())
            .filter_map(|j| {
                let room = j.room.as_ref()?;
                let lifted = eff.get(&JobId(j.id.clone())).copied();
                let mut rj = place::running(
                    &j.id,
                    lifted.map_or(room.priority, |p| p.max(room.priority)),
                    room.since,
                    room.reserve_mib,
                    room.cores,
                    room.expected_s,
                );
                rj.current_mib = self.measured.get(&j.id).copied().unwrap_or(0);
                Some(rj)
            })
            .collect()
    }

    /// [`Core::local_running`] outside a tick: each job lifted as the store's jobs lift it now.
    pub(super) fn local_running_now(&self) -> Vec<RunningJob> {
        let all: Vec<Job> = self
            .store
            .live_arcs()
            .iter()
            .map(|j| Queue::forseti_job(j))
            .collect();
        self.local_running(&Queue::effective_in(self, &all))
    }

    /// The frozen inputs of the live job Q.
    pub(super) fn frozen(&self, q: &QJob) -> Option<Arc<Frozen>> {
        self.frozen_of(&q.id)
    }

    /// The frozen inputs of job ID, while it is live: its own, as the store holds them. Two jobs with one input key may come
    /// from two worktrees, or from before and after a push, so the key names no job's inputs.
    pub(super) fn frozen_of(&self, id: &str) -> Option<Arc<Frozen>> {
        self.store.input(id)
    }

    /// Job ID, while it is live (not ended).
    pub(super) fn job(&self, id: &str) -> Option<QJob> {
        self.store.live_job(id)
    }

    /// Runner NAME's state now: its link facts and its fitness in jobs.db, read at this call ([`fitness::runner_state`];
    /// audit D2/M5: no stored copy). None: no runner of that name.
    pub(super) fn state_of(&self, name: &str) -> Option<RunnerState> {
        let r = self.runners.get(name)?;
        let limit = self.settings_of(name, None).unknown_checks;
        Some(fitness::runner_state(
            &r.link,
            &self.store.fitness(name),
            limit,
        ))
    }

    /// Runner NAME's fitness after EV at NOW: the one call of [`fitness::step`]. The new record goes into this turn's
    /// store batch, so nothing that the turn sends can go out before it; then its effects: one WARN for a new bench, and
    /// a health check due for a strike.
    pub(super) fn fitness_event(&mut self, name: &str, ev: &FitEvent<'_>, now: u64) {
        let lim = fitness::Limits {
            strikes_to_bench: self.settings_of(name, None).strikes_to_bench,
        };
        let was = self.store.fitness(name);
        let (next, effects) = fitness::step(&was, ev, &lim, now);
        if next != was
            && let Err(e) = self.store.set_fitness(name, Some(&next))
        {
            tracing::warn!("runners: {name}: its fitness in jobs.db: {}", e.message());
        }
        for e in effects {
            match e {
                FitEffect::Benched(reason) => {
                    tracing::warn!("runners: {name} is benched: {reason}")
                }
                FitEffect::CheckDue => {
                    if let Some(r) = self.runners.get_mut(name)
                        && r.next_check == 0
                    {
                        r.next_check = now.max(1);
                    }
                }
            }
        }
    }

    /// The runner job ID is placed on, as the store's phase says (the one truth of where a job is); none: on no runner.
    pub(super) fn runner_of(&self, id: &str) -> Option<String> {
        self.job(id)?.phase.runner().map(String::from)
    }

    /// The jobs on runners as backfill, the drains and the machine lines count them, each with its runner and what its
    /// placing expected (audit D3: [`Core::on`] keeps only the placing's figures; where the job is, is the store's, so
    /// an entry the store no longer holds on a runner counts nowhere).
    pub(super) fn on_runners(&self) -> Vec<(String, &String, &OnMachine)> {
        self.on
            .iter()
            .filter_map(|(id, o)| Some((self.runner_of(id)?, id, o)))
            .collect()
    }

    /// The jobs [`Core::on_runners`] counts on runner MACHINE.
    pub(super) fn on_runner_figures(&self, machine: &str) -> Vec<(&String, &OnMachine)> {
        self.on_runners()
            .into_iter()
            .filter(|(m, _, _)| m == machine)
            .map(|(_, id, o)| (id, o))
            .collect()
    }

    /// Runner NAME's link as the hub last saw it: its round trip and clock skew from the last `pong`, and when any frame
    /// of it last came. None when it was never heard or never answered a `ping` (the state is not kept over a restart).
    pub(super) fn link_health(&self, name: &str) -> Option<runstav::methods::runners::LinkHealth> {
        let r = self.runners.get(name)?;
        let (skew, heard_at) = (r.skew?, r.heard_at?);
        Some(runstav::methods::runners::LinkHealth {
            // the reading's `within` is half the round trip
            ping_ms: skew.within_ms * 2,
            skew_ms: skew.ms,
            skew_within_ms: skew.within_ms,
            heard_at,
            ready_at_ms: r.ready.as_ref().and_then(|x| x.sampled_ms),
            // a call is shown once it is past the bound: a short one is the runner at work
            slow: super::health::past_bound(r.slow.as_ref()).map(|s| {
                runstav::methods::runners::SlowCall {
                    label: s.label.clone(),
                    attempt: s.attempt.clone(),
                    // the list shows the whole wait, the queue's part too; the WARN says them apart
                    age_ms: s.age_ms.saturating_add(s.queued_ms),
                }
            }),
            watch: r.watch.clone(),
        })
    }

    /// How many jobs are on runner NAME (offered, running, detached or stopping there).
    pub(super) fn on_runner(&self, name: &str) -> usize {
        self.store
            .live_arcs()
            .iter()
            .filter(|j| j.phase.runner() == Some(name))
            .count()
    }

    /// The store's rule's context at NOW: `jobs.wait-limit` as the settings say now.
    /// The store's rules' context at NOW with the retry counts of S: the one constructor, so no context holds a count
    /// that no setting gave.
    fn ctx_of(&self, now: u64, s: &forseti::SizingSettings) -> jb::Ctx {
        jb::Ctx {
            now,
            wait_limit_s: self
                .wait_limit
                .as_ref()
                .map_or(jb::WAIT_LIMIT_S, |read| read()),
            stop_wait_s: jb::STOP_WAIT_S,
            infra_setup_max: s.infra_setup_max,
            stall_max: s.stall_max,
        }
    }

    /// The context of an event of job ID at NOW: the job's retry counts as the settings say now (the user's table, its
    /// runner's own keys, then its project's table for a count that is lower). A job the store does not hold yet takes
    /// this machine's. [`Core::apply`] and [`Core::apply_ended`] build their context here.
    pub(super) fn ctx_for(&self, now: u64, id: &str) -> jb::Ctx {
        let s = match self.job(id) {
            Some(j) => self.settings_of(j.phase.runner().unwrap_or(LOCAL), j.place.sizing.as_ref()),
            None => self.settings_of(LOCAL, None),
        };
        self.ctx_of(now, &s)
    }

    /// The context of a store operation that is no one job's event (a new job, the clock, a restart, a check's opening)
    /// at NOW: this machine's retry counts as the settings say now.
    pub(super) fn ctx_local(&self, now: u64) -> jb::Ctx {
        self.ctx_of(now, &self.settings_of(LOCAL, None))
    }

    /// EV happens to job ID at NOW (the store's one writer): what it causes. An event the job's phase can't take (a
    /// frame that came after its end, a requeue of a job the user stopped) changes nothing.
    pub(super) fn apply(&mut self, id: &str, ev: jb::Event, now: u64) -> Vec<(String, jb::Effect)> {
        let ctx = self.ctx_for(now, id);
        match self.store.apply(id, ev, &ctx) {
            Ok(fx) => fx,
            Err(e) => {
                tracing::debug!("runners: job {id}: {}", e.message());
                vec![]
            }
        }
    }

    /// Job ID's attempt ended with VERDICTS at NOW, with the units it ran that passed (EV): its end and their passes, in
    /// the store's one transaction ([`jb::Store::apply_ended`]).
    pub(super) fn apply_ended(
        &mut self,
        id: &str,
        verdicts: impl Into<jb::Verdicts>,
        ev: &jb::Evidence,
        oom: Option<jb::OomRun>,
        now: u64,
    ) -> Vec<(String, jb::Effect)> {
        let ctx = self.ctx_for(now, id);
        match self.store.apply_ended(id, verdicts, ev, oom, &ctx) {
            Ok(fx) => fx,
            Err(e) => {
                tracing::debug!("runners: job {id}: {}", e.message());
                vec![]
            }
        }
    }

    /// Job ID's test rows RESULT says, kept beside the job in the store (how many ran and how many did not pass) before
    /// its end, for its stage's row in a check: the store reads them in the transaction that ends the job. The counts are
    /// the end's evidence too ([`jb::Evidence::rows`]).
    pub(super) fn keep_counts(&mut self, id: &str, result: &Value) -> jb::RowCounts {
        let rows = result.get("rows").and_then(Value::as_array);
        let ran = rows.map_or(0, Vec::len);
        let failed = rows.into_iter().flatten().filter(|r| {
            !matches!(
                r.get("verdict").and_then(Value::as_str),
                Some("pass" | "skip" | "skipped")
            )
        });
        let failed = failed.count();
        let named: Vec<TestRow> = rows
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let verdict = match r.get("verdict").and_then(Value::as_str)? {
                    "pass" => TestVerdict::Pass,
                    "skip" | "skipped" => TestVerdict::Skip,
                    _ if r.get("class").and_then(Value::as_str) == Some("crash") => {
                        TestVerdict::Crash
                    }
                    _ => TestVerdict::Fail,
                };
                Some(TestRow {
                    name: r.get("name").and_then(Value::as_str)?.to_owned(),
                    verdict,
                })
            })
            .collect();
        if ran > 0
            && let Err(e) = self.store.put_tests(id, ran as u32, failed as u32, &named)
        {
            tracing::warn!(
                "runners: job {id}: its test rows are not kept: {}",
                e.message()
            );
        }
        jb::RowCounts {
            ran: ran as u32,
            failed: failed as u32,
        }
    }

    /// The store's jobs in flight that carry a stage's identity: what a job of that identity joins.
    pub(super) fn in_flight(&self) -> Vec<super::checks::InFlight> {
        self.store
            .live_arcs()
            .into_iter()
            .filter_map(|j| {
                let p = j.place.pack.as_ref()?;
                Some(super::checks::InFlight {
                    identity: p.identity.clone(),
                    role: p.role,
                    job: super::checks::LiveJob {
                        id: j.id.clone(),
                        by: j.session.clone(),
                        at: j.submitted,
                    },
                })
            })
            .collect()
    }

    /// The machine-local paths SPEC holds exclusively: its `state`, and the folders of its `locked` caches
    /// ([`forseti::caches::locked_state`], from `derived.caches`).
    pub(super) fn held_paths(spec: &JobSpec) -> Vec<PathBuf> {
        let mut paths = spec.state.clone();
        paths.extend(forseti::caches::locked_state(
            &spec.project.0,
            spec.role,
            &spec.derived.caches,
        ));
        paths
    }

    /// The path of SPEC that a job past the queue holds, and that job: the second job naming a path waits for the first
    /// and holds nothing (`WaitReason::State`).
    pub(super) fn state_holder(&self, id: &str, spec: &JobSpec) -> Option<(PathBuf, JobId)> {
        let mine = Self::held_paths(spec);
        if mine.is_empty() {
            return None;
        }
        self.store
            .live_arcs()
            .into_iter()
            .filter(|j| !j.phase.queued() && j.id != id)
            .find_map(|j| {
                let theirs = Self::held_paths(&j.spec);
                mine.iter()
                    .find(|p| theirs.contains(p))
                    .map(|p| (p.clone(), JobId(j.id.clone())))
            })
    }

    /// What SPEC's history expects on MACHINE: its runs there, else its runs elsewhere (`forseti::expected`); unknown
    /// without any. Admission sizes the grant and the start gap from it.
    pub(super) fn expected_on(&self, spec: &JobSpec, machine: &str) -> Expected {
        let (here, other): (Vec<HistRow>, Vec<HistRow>) = self
            .history_of(&forseti::history_key(spec))
            .into_iter()
            .partition(|r| r.machine == machine);
        forseti::expected(
            &here,
            &other,
            1.0,
            None,
            &self.settings_of(machine, None).history,
        )
    }

    /// The `machine` frame of machine NAME in ROLE: the role and the machine's own `jobs.sizing` settings as they stand
    /// now. `serve` is the one reader of the keys; the hub only resolves the layers and sends them.
    pub(super) fn machine_frame(&self, name: &str, role: forseti::MachineRole) -> Frame {
        Frame::Machine {
            role,
            sizing: Box::new(self.settings_of(name, None)),
        }
    }

    /// The sizing settings of MACHINE as the settings say now: the user's table, then the machine's own keys over it,
    /// then PROJECT's table (the job's project, when it sets one) for what makes the rules safer. A user table that does
    /// not decode is said in the log and the defaults hold: sizing never stops for a typo. A project table that does not
    /// decode is ignored alone (said once): the user's and the machine's values hold, so a project's typo never raises a
    /// count the user lowered.
    pub(super) fn settings_of(
        &self,
        machine: &str,
        project: Option<&crate::runners::sizing_table::ProjectSizing>,
    ) -> forseti::SizingSettings {
        use crate::runners::sizing_table as table;
        let user = self.sizing.as_ref().map_or(Value::Null, |read| read());
        let base = match table::for_machine(&user, machine) {
            Ok(s) => s,
            Err(e) => {
                self.say_once(format!("runners: {e}; the sizing defaults hold"));
                return forseti::SizingSettings::default();
            }
        };
        let Some(project) = project.map(table::ProjectSizing::table) else {
            return base;
        };
        match table::with_project(&base, &project) {
            Ok((s, refused)) => {
                if !refused.is_empty() {
                    self.say_once(format!(
                        "runners: a project's jobs.sizing may only make the rules safer; ignored: {}",
                        refused.join(", ")
                    ));
                }
                s
            }
            Err(e) => {
                self.say_once(format!(
                    "runners: a project's jobs.sizing is ignored ({e}); the user's and the machine's values hold"
                ));
                base
            }
        }
    }

    /// WHAT in the log as a warning, once for each distinct text (the settings are read at every transition).
    fn say_once(&self, what: String) {
        if saman::lock(&self.sizing_said).insert(what.clone()) {
            tracing::warn!("{what}");
        }
    }

    /// What the hub knows of SPEC's key for its sizing on MACHINE ([`forseti::Basis`]): the estimate an offer there
    /// carries ([`Core::estimate_on`], the one estimate: `jobs why` and the grant read the same figure), the warm mode,
    /// and the key's settings. A pure read of the history: nothing is kept.
    pub(super) fn basis_on(
        &self,
        spec: &JobSpec,
        project: Option<&crate::runners::sizing_table::ProjectSizing>,
        machine: &str,
        evictions: u32,
    ) -> forseti::Basis {
        let settings = self.settings_of(machine, project);
        let here: Vec<HistRow> = self
            .history_of(&forseti::history_key(spec))
            .into_iter()
            .filter(|r| r.machine == machine)
            .collect();
        forseti::Basis {
            estimate: self.estimate_on(spec, project, machine, evictions, false),
            mode: forseti::warm::mode(&here, &settings),
            evictions,
            settings,
        }
    }

    /// The rows SPEC's estimate reads: its key's rows on every machine (a mode with no row of its own reads the others);
    /// a key with none reads its siblings' ([`Core::sibling_rows`]).
    fn estimate_rows(&self, spec: &JobSpec, machine: &str) -> Vec<HistRow> {
        let own_key = forseti::history_key(spec);
        let rows = self.history_of(&own_key);
        if rows.is_empty() {
            return self.sibling_rows(&own_key, machine);
        }
        rows
    }

    /// The rows of the nearest tree-size bucket's key of KEY's stage that has some on MACHINE: a stage on a new tree finds
    /// its own past (proof ipf13: xtask-bin with 13 runs asked 24312 MiB). None: it has no other key with rows there.
    fn sibling_rows(&self, key: &str, machine: &str) -> Vec<HistRow> {
        forseti::sibling_keys(key, self.history.keys())
            .into_iter()
            .find_map(|(_, key)| {
                self.history
                    .get(key)
                    .and_then(|m| m.get(machine))
                    .filter(|r| !r.is_empty())
                    .cloned()
            })
            .unwrap_or_default()
    }

    /// The largest memory p95 of the keys whose runs did the work of SPEC ([`forseti::history::work_of`]); none when
    /// nothing says its work, or no key did it.
    fn alike_p95(
        &self,
        spec: &JobSpec,
        mode: forseti::estimate::RunMode,
        shed: &forseti::estimate::ShedHistory,
        settings: &forseti::SizingSettings,
    ) -> Option<u64> {
        let work = forseti::history::work_of(spec);
        if work.is_empty() {
            return None;
        }
        self.history
            .values()
            .filter(|m| m.values().flatten().any(|r| r.sz.work == work))
            .filter_map(|m| {
                let rows: Vec<HistRow> = m.values().flatten().cloned().collect();
                forseti::estimate::of(&rows, mode, shed, settings.evict_max, &settings.history)
                    .mem_p95_mib
            })
            .max()
    }

    /// The usual need of SPEC's key on MACHINE in MODE, from its own runs and those of the same stage on trees of a near
    /// size there ([`forseti::estimate::usual_beside`]): for a key with too few runs of its own.
    fn usual_beside(
        &self,
        spec: &JobSpec,
        machine: &str,
        mode: forseti::estimate::RunMode,
        counts: &forseti::history::Counts,
    ) -> Option<(u64, UsualFrom)> {
        let key = forseti::history_key(spec);
        let near: Vec<&[HistRow]> = forseti::near_size_keys(&key, self.history.keys())
            .into_iter()
            .filter_map(|k| self.history.get(k)?.get(machine))
            .map(|rows| rows.as_slice())
            .collect();
        forseti::estimate::usual_beside(&self.history_of(&key), &near, mode, counts)
    }

    /// The swap that a paused job can move to on MACHINE, in MiB, from its runner's last state (what decides which figure
    /// of an estimate counts there, [`forseti::estimate::KeyEstimate::counted_mib`]); 0 while the runner said none.
    pub(super) fn pause_swap_of(&self, machine: &str) -> u64 {
        self.runners
            .get(machine)
            .and_then(|r| r.ready.as_ref())
            .map_or(0, |rd| rd.state.pause_swap_mib)
    }

    /// The estimate of SPEC's key that an offer to MACHINE carries ([`forseti::estimate::of`]): the key's rows
    /// ([`Core::estimate_rows`]), its warm or cold mode there, and what the runners shed of it (EVICTIONS times; the need
    /// at the last shed is not kept). While the key has too few runs for a usual need, its memory is at least its
    /// siblings' ([`Core::sibling_rows`]), and its usual need reads the runs on trees of a near size too
    /// ([`Core::usual_beside`]). A pure read of the history: nothing is kept.
    pub(super) fn estimate_on(
        &self,
        spec: &JobSpec,
        project: Option<&crate::runners::sizing_table::ProjectSizing>,
        machine: &str,
        evictions: u32,
        oomed: bool,
    ) -> forseti::estimate::KeyEstimate {
        self.estimate_from(spec, project, machine, evictions, oomed)
            .0
    }

    /// [`Core::estimate_on`], with the runs that its usual need was read from (for `jobs why`).
    pub(super) fn estimate_from(
        &self,
        spec: &JobSpec,
        project: Option<&crate::runners::sizing_table::ProjectSizing>,
        machine: &str,
        evictions: u32,
        oomed: bool,
    ) -> (forseti::estimate::KeyEstimate, UsualFrom) {
        let settings = self.settings_of(machine, project);
        let key = forseti::history_key(spec);
        let mut from = if self.history_of(&key).is_empty() {
            UsualFrom::Other
        } else {
            UsualFrom::Own
        };
        let rows = self.estimate_rows(spec, machine);
        let here: Vec<HistRow> = rows
            .iter()
            .filter(|r| r.machine == machine)
            .cloned()
            .collect();
        let mode = match forseti::warm::mode(&here, &settings) {
            forseti::WarmMode::Warm => forseti::estimate::RunMode::Warm,
            forseti::WarmMode::Cold { .. } => forseti::estimate::RunMode::Cold,
        };
        let shed = forseti::estimate::ShedHistory {
            sheds: evictions,
            last_need_mib: None,
        };
        let of = |rows: &[HistRow]| {
            forseti::estimate::of(rows, mode, &shed, settings.evict_max, &settings.history)
        };
        let mut est = of(&rows);
        // with too few runs for a usual need, one small run would hide what the stage took on its last tree: the memory
        // figures are then the siblings' where those are larger
        if est.mem_usual_mib.is_none() && !est.protected {
            let past = of(&self.sibling_rows(&key, machine));
            if past.mem_p95_mib > est.mem_p95_mib {
                (est.mem_p95_mib, est.mem_usual_mib) = (past.mem_p95_mib, past.mem_usual_mib);
                from = UsualFrom::Other;
            }
            // one large run of a key with few runs is its p95; what most runs of the stage need is its usual need
            if let Some((usual, runs)) = self.usual_beside(spec, machine, mode, &settings.history) {
                est.mem_usual_mib = est.mem_p95_mib.map(|p95| usual.min(p95));
                from = runs;
            }
        }
        // a key with no run of its own or of its stage is not a small job: it may take what the same work takes
        if est.mem_p95_mib.is_none()
            && let Some(mib) = self.alike_p95(spec, mode, &shed, &settings)
        {
            let most = self
                .runners
                .get(machine)
                .and_then(|r| r.ceiling_mib)
                .map(|c| forseti::control::largest_admitted(c, settings.cache_margin_mib));
            est.mem_p95_mib = Some(most.map_or(mib, |m| mib.min(m)));
            from = UsualFrom::Alike;
        }
        // a job that ran out of memory starts again with an estimate that the machine admits when it is empty (the
        // history keeps the measured peak)
        if oomed && let Some(ceiling) = self.runners.get(machine).and_then(|r| r.ceiling_mib) {
            let most = forseti::control::largest_admitted(ceiling, settings.cache_margin_mib);
            est.mem_p95_mib = est.mem_p95_mib.map(|m| m.min(most));
        }
        // the usual need is for a job that a pause can help when it needs more: a keyed job's memory never goes to swap, and
        // a job that ran out of memory once is started with care
        if oomed || !spec.keys.is_empty() {
            est.mem_usual_mib = None;
        }
        (est, from)
    }

    /// The CPU time SPEC may use on MACHINE, in CPU seconds, from its history there ([`forseti::history::cpu_limit_s`]):
    /// none before ten cold passes. The wall time box stays the pack's: a loaded machine stretches a job's wall time, not
    /// its CPU time (a wall limit of three times a few quiet runs ended `xtask` on a loaded laptop, proof run 9).
    /// None on a Mac (OS): its runner reads no CPU time of a job's processes, so its time box stays the wall maximum.
    /// None for a selection (`STAGE=ROWS`): its runs chose different rows, so they are not one amount of work and give no
    /// budget (gates c51-all2/3). A stage that splits its rows by itself (shards) is held by rows: the guard counts the
    /// budget from the job's last row (`jord::linux::progress`).
    pub(super) fn cpu_limit_on(
        &self,
        spec: &JobSpec,
        machine: &str,
        os: forseti::Os,
    ) -> Option<forseti::history::CpuLimit> {
        if os != forseti::Os::Linux || spec.select.is_some() {
            return None;
        }
        let rows = self.history_of(&forseti::history_key(spec));
        forseti::history::cpu_limit(
            &rows,
            &|r: &HistRow| r.machine == machine,
            &self.settings_of(machine, None).history,
        )
    }
}
