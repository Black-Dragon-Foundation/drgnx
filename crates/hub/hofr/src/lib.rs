//! The hub–runner protocol (`docs/develop/sleipnir.md`, "The protocol"): the frames ([`Frame`]) and their wire
//! ([`FrameReader`], [`FrameWriter`]). Pure: serde, serde_json, `forseti`'s types, and `secrecy` and `zeroize` for a key's
//! value.
//!
//! The control channel carries every job's frames, its logs and its keys; the bulk channels carry `blob` and
//! `bundle` frames in the same format. The version is checked at `hello`. Every job frame carries its
//! [`JobRef`] (job, attempt, nonce).

mod codec;
mod frame;
pub mod net;
pub mod telemetry;
mod testprogress;

pub use codec::{CodecError, FrameReader, FrameWriter, MAX_CHUNK, MAX_LINE};
pub use frame::{
    AttemptInfo, AttemptState, Facts, Frame, FrozenInfo, Held, JobRef, Key, KeyValue,
    ManifestEntry, Missing, Nonce, OutputSpec, ProgramDigest, Sha256, SlowCall, StreamEnd, Then,
    UnitsPhase, run_id_parts,
};
pub use testprogress::{RunningTest, TestProgress};

/// The feature word of a runner that serves a debug stream (`stream-open` and its answers). A hub sends none of them
/// to a runner without it, and gives it no debug job.
pub const FEATURE_DEBUG_STREAM: &str = "debug-stream";

/// The protocol's version. A hub and a runner of different versions don't talk: the hub copies its own bundle to
/// the runner first, and the old binaries stay while their attempts run. 2: `inventory` and `committed` name each
/// artifact's project. 3: artifacts by variant with their kind and content digest; `evicting`; the copy frames
/// (artifact placement spec §6, §7.2, §9.1). 4: `ready`'s sample time and `pong`'s slow call (serve frame loop
/// design, item 5). 5: `disk-policy`, `reclaim` and `reclaimed`; the `disk` report's `round`, `policy_hash`, `states`
/// and `foreign` (runner disk spec §6.2). 6: `pins` carries `user`, the user's pins apart from a queued job's (an old runner
/// would take them as queued pins, which a quota takes); `probe-result`'s facts carry `net`, the host's interfaces
/// (runner networking design §4.3). 7: the `room` frame (runners repair batch 3). 8: the `room` carries the disk (`disk`, `disk_waits`), and the `disk` report is the whole item set (`items`, no `gone`), each item with its exclusive and shared bytes, family and sizing (batch 4). 10: the `disk-policy` frame has no `folder_cap` (the folder cap and the trim at release are gone, output-folder review step 5). 11: `pins` carries `costs`, the measured cost of each artifact copy from the hub's artifact table, and the `disk` report's `quota_short` names its budget and the biggest pool folder (`budget`, `pool`; the disk plan review of 2026-12-20).
/// 12: `hello-ok` carries `ceiling_mib`, the machine's one ceiling for a job (allocator design 5.3.7); the `state` frame
/// (the controller's state, `free for jobs`, the mode and the role; on change only) replaces `ready` and `room`, and the
/// `offer` carries the key's estimate in place of its sizing basis (5.2, 5.3); `froze` carries the controller's figures
/// (`need_mib`, `signal`, `pct`, `since_ms`) in place of the ladder's, and a hello's frozen attempt the same; the `thawed`
/// frame says the controller let a frozen job go on, with its frozen time (allocator design 5.3.5).
/// 13: the `job` frame's spec has no `priority` (the frame's own `priority` carries the job's priority; the spec's copy
/// had no reader).
/// 14: `job-waiting` carries the head (`head`: its priority and `mem_p95`), and `froze` and a hello's frozen attempt carry
/// `for_prio`, the priority of the head a priority freeze was for (the priority-room design, 3 and 4); `hello-ok` and
/// `probe-result` carry no reservation figures (the machine's `others` and the scheduler mode go, allocator step 8); the
/// `state` frame's reasons carry `Over` with the mode's target and the signal `mem-some-outside` (step 9, 5.3.2); the
/// `machine` frame's sizing has no dead keys and none of the old grant's fields (step 9, spec 5.7).
/// 15: the frames `fetch` (no sender, no reader) and `draining` (no sender) are gone; `rules` has no `max_job_mib` (the
/// machine's `max-job-mib` key in the `machine` frame is the one store, allocator design 5.8.7); the `machine` frame's
/// sizing has no `probes` and no `heavy_share_pct` (no rule read them), and its `control` targets of a dedicated machine
/// hold no start on CPU pressure (allocator design 5.3.2, H3).
/// 16: the frame `outputs-free` (runner → hub: a settle of the output pool ended and its folders are lendable): the hub
/// gives back the jobs the runner refused for an output folder, so a job that waits for its share's folder starts when
/// that folder's merge or walk ends (an event, no timer).
/// 17: the `disk-policy` frame's kind rules carry `idle_s`, the age at which the runner's report reads an item as
/// evictable (a policy with none reads it as never aging).
/// 18: `pong`'s slow call carries `queued_ms`, the call's time in its class's queue apart from its run time (`age_ms`).
/// 19: the `job` frame's spec carries `derived.lock_blobs`, the blob ids of the lock files its outputs reuse by (from the
/// tree the hub froze), so the runner's admission and its launch key a pool folder from the same ids; it has no
/// `derived.unit_mib` (no estimate read it since the one estimator); the `machine` frame's sizing has no `cold_runs`,
/// `keep_warm`, `keep_for_s` or `heavy_units` (the one estimator reads its rows).
/// 20: unit keys. `units-ask` has `output` (the stage's output-key commands), `units` has `phase`, `programs` and
/// `no_key` (the second answer, after the build, with the digest of each program), `units-plan` has `then` (build
/// first) and `views` (the resolved view of each unit that runs), and the probe's facts have `view` and `view_digest`.
/// 21: the frame `demand` (hub → runner: per pool folder, the jobs that wait for
/// its merge, their highest priority and most dependents; the settle scheduler's rule 1), the `machine` frame's sizing
/// carries `merge` (the settle's targets and settings), and `merge-waiting` names its `folders`. The frame `settle`
/// (runner → hub: the settle scheduler's view, whole, on change and after each `hello-ok`) joined 21 in place, in the
/// same install. 21 holds every change of 20.
/// 22: the `job` frame's spec carries `derived.cpu_runs`, the count of runs its `cpu_s` came from, which the guard's cpu
/// stop names; a job that selects rows has no `cpu_s`.
/// 23: the `job` frame's spec carries `derived.net_errors`, the lines of a fetch's tool that say the network failed it
/// (the preset's `[fetch] net-errors`): the hub reads a red fetch whose last lines hold one as `infra: network`.
/// 24: the `machine` frame's sizing carries `history` (the estimates' counts), `link` (the link's ping and lost timers,
/// which the runner keeps from it) and `store` (the job store's bounds; the hub's own), and the `disk-policy` frame's
/// policy carries `first_check_s`, `measure_budget_s` and `foreign_budget_s` (the free-space check's first time and its
/// two budgets). The control-loops inventory's R4, R8/R9, R12 and R14. 23 was installed (c55) before them.
/// 25: `outputs-free` names its folders and is sent when they can be used (after the walk), and a `refuse` may come after
/// the attempt's `admit`, until its `started`: a job that must wait for a folder waits in the hub.
/// 26: `units-plan` says `why` the job makes no pass record, and the output spec of `units-ask` names the folder of the
/// program `lists` that the runner removes before the build. `starting` says, before the `hello-ok`, the step that the
/// start of the runner's `serve` came to.
/// 27: the frame `priority` (hub → runner: a running attempt counts with another priority), the `state` frame says which
/// priorities may start beside a paused job (`above`) and how much of a job a pause can move to swap (`pause_swap_mib`),
/// the `job` frame's estimate carries `mem_usual_mib`, and the `machine` frame's targets carry `disk_freeze`.
/// 28: the results of builds: the frames `results` (hub → runner: the results that jobs need) and `held` (runner → hub:
/// the results that it has), `derived.start_from` and `derived.result_key` in the `job` frame's spec, `disk_mib` in
/// `job-waiting`, `counted` in `disk` (its sizes are real bytes), and `build_again_max` in the `machine` frame's sizing. The frames of the output pool (`outputs-free`, `demand`,
/// `settle`) are gone, and so is `merge` in the sizing.
/// 29: `froze` and a hello's frozen attempt carry `disk_mbs`, the job's own work on the full disk that a freeze was for;
/// `bye` carries `account`, the runner that has the account, so this `serve` did not start; the `job` frame's spec has no
/// `derived.io_heavy`, and the wait reasons `DiskAlloc` and `DiskNetwork` are gone.
/// 30: the frame `returned-taken` (hub → runner: the credit of the returned files); the wait reason `OverCeiling` and the
/// controller's reason of the same name in the `state` frame (the machine's ceiling for jobs refuses, not its free memory),
/// and the wait reasons `LastAttempt` and `LogAside`.
/// 31: the `disk-policy` frame's policy carries `stack_max`, the most parts of a build's result (`disk.stack-max`); the `disk`
/// report carries `stuck` and each kind's `measuring`; `telemetry-range` carries `room_bytes`, `points` and `place`, and
/// `telemetry-ranged` carries `next`, `place` and `missing`, so a long history comes in several answers.
/// 32: the `state` frame carries `when_empty` (what the runner would have with none of the hub's jobs, and whether it is
/// settled) and no `backfill`; the frame `no-job` is gone, `job` and `job-waiting` carry no head, and `froze` and a
/// hello's frozen attempt carry no `for_prio`: the hub keeps the room for a job that waits, and no job is paused for a
/// priority.
/// 33: the frames of a debug job's stream, `stream-open`, `stream-data`, `stream-credit` and `stream-close`, and
/// `derived.debug` in the `job` frame's spec.
pub const PROTO_VERSION: u32 = 33;
/// A job's returned outputs larger than this stay on the runner, for a `fetch`; the hub's limit and the runner's are this
/// one. The install package is 276 MB; both sides hold the archive in memory while they move it.
pub const OUTPUTS_MAX: u64 = 512 << 20;

#[cfg(test)]
mod shape;

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::{
        Expect, Expected, Grant, JobSpec, JobTrust, Kind, Lane, Priority, Range, WaitReason, Weight,
    };
    use proptest::prelude::*;
    use secrecy::SecretString;
    use std::path::PathBuf;

    fn r() -> JobRef {
        JobRef {
            job: "a3f".into(),
            attempt: 2,
            nonce: Nonce([0xab; 16]),
        }
    }

    fn spec() -> JobSpec {
        JobSpec {
            os: Default::default(),
            name: "unit".into(),
            kind: Kind::Test,
            weight: Weight::Heavy,
            suite: Some("cargo".into()),
            tree: PathBuf::from("/src/p"),
            cwd: PathBuf::from("."),
            command: vec!["cargo".into(), "test".into()],
            select: None,
            needs: vec![],
            inputs_extra: vec![],
            inputs_outside: vec![],
            features: vec!["podman".into()],
            cores: Range { min: 1, max: 4 },
            mem_mib: Range {
                min: 512,
                max: 2048,
            },
            disk_gib: 1,
            timeout_s: 600,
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
            project: "p".into(),
            role: Default::default(),
            trust: JobTrust::PrivateKeys,
            keys: vec!["TOKEN".into()],
            local_only: false,
            writes: vec![],
            derived: Default::default(),
            artifacts: Default::default(),
        }
    }

    const SECRET: &str = "s3cr3t-value-that-must-not-leak";

    fn key() -> Frame {
        Frame::Key(Key {
            r: r(),
            name: "TOKEN".into(),
            value: KeyValue::new(SecretString::from(SECRET)),
        })
    }

    /// A disk report with every field filled.
    fn disk_report() -> forseti::disk::DiskReport {
        use forseti::disk::{ClassUse, DiskItem, DiskReport, ItemKind};
        DiskReport {
            free: 90 << 30,
            total: 1 << 40,
            ours: 30 << 30,
            counted: Some(111 << 30),
            quota: Some(200_000_000_000),
            btrfs_unallocated: Some(7 << 30),
            fs: vec![forseti::disk::FsReading {
                mount: "/srv".into(),
                fstype: "btrfs".into(),
                free: 90 << 30,
                total: 1 << 40,
                inodes_free: Some(5),
                inodes_total: Some(9),
                reserved: Some(1 << 20),
                read_only: true,
                quota_free: Some(1 << 30),
                latency_ms: Some(4.5),
                temp_c: Some(47.0),
                adapter: true,
                network: true,
                memory: true,
                btrfs: Some(forseti::disk::Btrfs {
                    uuid: "u-1".into(),
                    unallocated: 7 << 30,
                    data_total: 300 << 30,
                    data_used: 100 << 30,
                    meta_total: 10 << 30,
                    meta_used: 5 << 30,
                    reclaim_count: Some(7),
                    reclaim_bytes: Some(4096),
                    dynamic_reclaim: Some(false),
                }),
                notes: vec![forseti::disk::DiskNote {
                    level: forseti::disk::FsLevel::Alarm,
                    text: "btrfs: 7.0 GiB unallocated".into(),
                    command: Some("sudo btrfs balance start -dusage=50 /srv".into()),
                }],
            }],
            ephemeral: true,
            hosted: true,
            classes: vec![ClassUse {
                kind: ItemKind::BuildDir,
                items: 1,
                bytes: 5 << 30,
                evictable_bytes: 5 << 30,
                measuring: 1,
            }],
            items: vec![DiskItem {
                id: "build:s1".into(),
                kind: ItemKind::BuildDir,
                owner: "p".into(),
                machine: String::new(),
                bytes: 5 << 30,
                last_used: 100,
                created: 50,
                name: None,
                budget_bytes: Some(1 << 30),
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            }],
            round: 9,
            policy_hash: "abc123".into(),
            role: Some(forseti::MachineRole::Dedicated),
            states: std::collections::BTreeMap::from([(
                "build:s1".to_string(),
                forseti::disk::state::ItemState::Making,
            )]),
            values: std::collections::BTreeMap::from([(
                "build:s1".to_string(),
                forseti::disk::value::ItemValue {
                    per_gb: 12.5,
                    prior: true,
                    cost_s: Some(60.0),
                    uses: 2.0,
                },
            )]),
            foreign: vec![forseti::disk::Foreign {
                what: "podman images".into(),
                bytes: 3 << 30,
            }],
            stuck: vec!["b2/target: its parts did not become one folder".into()],
            quota_short: Some(forseti::disk::QuotaShort {
                budget: forseti::disk::plan::Budget::Total,
                over: 9 << 30,
                holder: "output:pool/p/private/author/sha256%3Aaa/target/o1".into(),
                holder_bytes: 109 << 30,
                held_by: forseti::disk::plan::HeldBy::QueuedJob,
                family: None,
                pool: Some(forseti::disk::plan::PoolFolder {
                    id: "output:pool/p/private/author/sha256%3Aaa/target/o1".into(),
                    bytes: 109 << 30,
                    role: Some(forseti::Role::Author),
                }),
            }),
        }
    }

    /// One of every frame, with its fields filled.
    pub(super) fn every_frame() -> Vec<Frame> {
        let grant = Grant {
            cores: 2,
            mem_cap_mib: 1024,
            reserve_mib: 512,
        };
        vec![
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hub-1".into(),
            },
            Frame::Starting {
                step: "waits for the old serve (process 12, starting)".into(),
            },
            Frame::Named {
                attempts: vec![r()],
            },
            Frame::Logged { r: r(), upto: 8192 },
            Frame::StreamOpen { r: r() },
            Frame::StreamData {
                r: r(),
                offset: 3,
                bytes: b"Content-Length: 2\r\n\r\n{}".to_vec(),
            },
            Frame::StreamCredit { r: r(), upto: 24 },
            Frame::StreamClose {
                r: r(),
                why: crate::StreamEnd::Protocol {
                    what: "offset 9, not 3".into(),
                },
            },
            Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: "0.1.0".into(),
                hub_id: "hub-1".into(),
                runner_id: "desk".into(),
                boot_id: "b00t".into(),
                linger: true,
                attempts: vec![AttemptInfo {
                    r: r(),
                    state: AttemptState::Running,
                    log_offset: 4096,
                    frozen: Some(FrozenInfo {
                        by: Some("ana".into()),
                        box_left_s: 60,
                        ..Default::default()
                    }),
                }],
                missing: vec![Missing {
                    what: "linger".into(),
                    fix: "loginctl enable-linger".into(),
                    late: false,
                }],
                ceiling_mib: 26_112,
            },
            Frame::Probe,
            Frame::ProbeResult {
                facts: Some(Facts {
                    arch: "x86_64".into(),
                    cores: 16,
                    ..Facts::default()
                }),
                missing: vec![],
                limits: Some("no controllers".into()),
                features: vec!["podman".into()],
                mem_available_mib: 5376,
            },
            Frame::ProbeResult {
                facts: Some(Facts {
                    arch: "x86_64".into(),
                    cores: 16,
                    view: true,
                    view_digest: "ab".repeat(32),
                    ..Facts::default()
                }),
                missing: vec![],
                limits: Some("no controllers".into()),
                features: vec!["podman".into()],
                mem_available_mib: 5376,
            },
            Frame::NetChanged {
                net: vec![net::NetFact {
                    iface: "wg0".into(),
                    kind: net::NetKind::Wireguard,
                    addrs: vec![net::NetAddr {
                        ip: "10.9.0.2".parse().unwrap(),
                        prefix: 24,
                    }],
                    mtu: 1420,
                    up: true,
                    hint: None,
                }],
            },
            Frame::State {
                version: forseti::attempt::Version {
                    epoch: 9,
                    counter: 3,
                },
                frame: forseti::control::StateFrame {
                    state: forseti::control::State::Hold(forseti::control::Reason::Over {
                        signal: forseti::control::Signal::MemSomeSystem,
                        pct: 1.4,
                        target: 1.0,
                    }),
                    free_for_jobs_mib: 14_100,
                    mode: forseti::ceiling::Mode::Present,
                    role: forseti::MachineRole::Shared,
                    ceiling_mib: 26_112,
                    need_mib: 9_200,
                    terms: forseti::control::FreeTerms {
                        avail_mib: 20_000,
                        floor_mib: 1_536,
                        reserve_mib: 4_096,
                        owed_mib: 264,
                    },
                    cache_margin_mib: 1024,
                    above: Some(Priority::P4),
                    pause_swap_mib: 24_000,
                    when_empty: Some(forseti::control::WhenEmpty {
                        free_mib: 24_100,
                        settled: true,
                    }),
                },
                running: vec![r()],
                slots: vec!["s1".into()],
                images: vec!["fedora@sha256:00".into()],
                on_battery: true,
                disk: Some(forseti::attempt::DiskRoom {
                    free_mib: 90_000,
                    stop_mib: 20_480,
                }),
            },
            Frame::Froze {
                r: r(),
                need_mib: 6000,
                signal: Some(forseti::control::Signal::MemSomeUser),
                pct: 3,
                since_ms: 1_700_000_000_000,
                box_left_s: 3000,
                by: None,
                disk_mbs: Some(180),
            },
            Frame::Froze {
                r: r(),
                need_mib: 0,
                signal: None,
                pct: 0,
                since_ms: 0,
                box_left_s: 3000,
                by: Some("user".into()),
                disk_mbs: None,
            },
            Frame::Thawed {
                r: r(),
                frozen_ms: 120_000,
            },
            Frame::Freeze {
                r: r(),
                by: "user".into(),
            },
            Frame::Thaw { r: r() },
            Frame::Priority {
                r: r(),
                priority: Priority::P2,
            },
            Frame::Pull {
                version: forseti::attempt::Version {
                    epoch: 3,
                    counter: 9,
                },
                free_for_jobs_mib: 4096,
            },
            Frame::Job {
                r: r(),
                spec: Box::new(spec()),
                priority: Priority::P3,
                input_key: "k1".into(),
                est: forseti::estimate::KeyEstimate {
                    mem_p95_mib: Some(700),
                    mem_usual_mib: Some(500),
                    wall_p50_s: Some(60.0),
                    wall_p95_s: Some(90.0),
                    cpu_p50: Some(1.5),
                    par_peak: Some(4),
                    protected: false,
                },
                expected: Some(Expected {
                    minutes: 2.0,
                    cpu: 1.0,
                    mem_p95_mib: Some(700),
                    io_p95_mbps: None,
                }),
            },
            Frame::Results {
                needed: vec![forseti::results::Name::new("j1", "target")],
            },
            Frame::Held {
                results: vec![forseti::results::HeldResult {
                    name: forseti::results::Name::new("j1", "target"),
                    key: "k1".into(),
                }],
            },
            Frame::Refuse {
                r: r(),
                why: "the result it starts from is gone".into(),
                reason: Some(WaitReason::ResultGone {
                    name: forseti::results::Name::new("j1", "target"),
                    why: forseti::results::Gone::PowerLoss,
                }),
            },
            Frame::JobWaiting {
                yes: true,
                disk_mib: Some(52_000),
            },
            Frame::Admit { r: r(), grant },
            Frame::Refuse {
                r: r(),
                why: "no room".into(),
                reason: Some(WaitReason::NoRoom {
                    need_mib: 2048,
                    free_mib: 100,
                }),
            },
            // a runner whose admission has no place for the offer: the hub holds the job off it (`WaitReason::Busy`)
            Frame::Refuse {
                r: r(),
                why: "busy".into(),
                reason: Some(WaitReason::Busy),
            },
            Frame::SyncHave {
                r: r(),
                repo: "p-0a1b2c3d".into(),
                input_key: "k1".into(),
                commit: "c0ffee".into(),
                tree: "7ree".into(),
                manifest: vec![
                    ManifestEntry::File {
                        path: b"a b\n\xff".to_vec(),
                        mode: 0o100644,
                        sha256: Sha256([7; 32]),
                        size: 12,
                    },
                    ManifestEntry::Deleted {
                        path: b"gone".to_vec(),
                    },
                ],
            },
            Frame::SyncNeed {
                r: r(),
                blobs: vec![Sha256([7; 32])],
                commit: true,
                refs: vec!["c0ffee".repeat(6) + "c0ff"],
            },
            Frame::Blob {
                r: r(),
                sha256: Sha256([7; 32]),
                offset: 0,
                total: 7,
                bytes: b"\0blob\n\xff".to_vec(),
            },
            Frame::Bundle {
                r: r(),
                id: "b1".into(),
                offset: 1 << 20,
                total: 3 << 20,
                sha256: Some(Sha256([9; 32])),
                bytes: vec![1; 300],
            },
            Frame::OriginFetch {
                r: r(),
                repo: "p".into(),
                url: "https://example.org/p.git".into(),
                commit: "c0ffee".into(),
                cred: Some("DEPLOY".into()),
            },
            Frame::Start {
                r: r(),
                image: Some("fedora@sha256:00".into()),
                env: vec![("CI".into(), "1".into())],
                net_hosts: vec!["crates.io:443".into()],
                net: vec!["*.crates.io:443".into()],
                pins: vec![("registry.corp".into(), "10.0.0.5".parse().unwrap())],
                parser: "junit".into(),
            },
            Frame::UnitsAsk {
                r: r(),
                argv: vec!["cargo".into(), "metadata".into()],
                output: None,
            },
            Frame::UnitsAsk {
                r: r(),
                argv: vec!["cargo".into(), "metadata".into()],
                output: Some(OutputSpec {
                    build: vec!["sh".into(), "build.sh".into()],
                    executables: vec!["sh".into(), "-c".into(), "list".into()],
                    view_hook_env: Some("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER".into()),
                    view_skip_args: vec!["--list".into()],
                    lists: Some("/outputs/target/drgnx-view".into()),
                }),
            },
            Frame::Units {
                r: r(),
                text: "{\"packages\":[]}".into(),
                err: None,
                phase: UnitsPhase::Listed,
                programs: vec![],
                no_key: vec![],
            },
            Frame::Units {
                r: r(),
                text: String::new(),
                err: Some("cargo: not found".into()),
                phase: UnitsPhase::Listed,
                programs: vec![],
                no_key: vec![],
            },
            Frame::Units {
                r: r(),
                text: String::new(),
                err: None,
                phase: UnitsPhase::Built,
                programs: vec![ProgramDigest {
                    unit: "a".into(),
                    kind: forseti::unitkey::ProgramKind::Test,
                    path: "target/debug/deps/a-1".into(),
                    sha256: "cd".repeat(32),
                }],
                no_key: vec![(
                    "b".into(),
                    forseti::unitkey::Unkeyed::ProgramUnknown("target/debug/b".into()),
                )],
            },
            Frame::UnitsPlan {
                r: r(),
                why: Some("the runner's facts are not known".into()),
                argv: Some(vec!["cargo".into(), "test".into(), "-p".into(), "a".into()]),
                skip: false,
                then: None,
                views: vec![],
            },
            Frame::UnitsPlan {
                r: r(),
                why: None,
                argv: None,
                skip: true,
                then: None,
                views: vec![],
            },
            Frame::UnitsPlan {
                r: r(),
                why: None,
                argv: None,
                skip: false,
                then: Some(Then::Build),
                views: vec![],
            },
            Frame::UnitsPlan {
                r: r(),
                why: None,
                argv: Some(vec!["cargo".into(), "nextest".into(), "run".into()]),
                skip: false,
                then: None,
                views: vec![forseti::unitkey::UnitView {
                    unit: "a".into(),
                    tree: vec!["crates/a".into(), ".config/nextest.toml".into()],
                    git: false,
                    outputs: vec!["target/debug/build/a-1/out".into()],
                    exes: vec![("target/debug/deps/a-1".into(), "cd".repeat(32))],
                }],
            },
            Frame::Started {
                r: r(),
                unit: "drgnx-run-a3f-2.service".into(),
                at: 1000,
            },
            Frame::Log {
                r: r(),
                offset: 77,
                at_ms: 1_700_000_000_123,
                bytes: b"line\n\x1b[0m".to_vec(),
            },
            Frame::Returned {
                r: r(),
                what: "patch".into(),
                offset: 0,
                total: 9,
                sha256: Sha256([7; 32]),
                left: vec![("w/bin".into(), "a binary file".into())],
                kept: false,
                bytes: b"diff --gi".to_vec(),
            },
            Frame::ReturnedTaken { bytes: 1 << 20 },
            Frame::Row {
                r: r(),
                name: "t::a".into(),
                verdict: "pass".into(),
            },
            key(),
            Frame::KeyUse {
                r: r(),
                name: "TOKEN".into(),
                at: 1001,
            },
            Frame::Finished {
                r: r(),
                result: serde_json::json!({"verdict": "Pass", "counts": {"ran": 3}}),
            },
            Frame::Cancel { r: r() },
            Frame::Attach {
                r: r(),
                log_offset: 4096,
            },
            Frame::Done { r: r() },
            Frame::Preempting { at: 5 },
            Frame::Idle { since: 6 },
            Frame::Disk(Box::new(disk_report())),
            Frame::Pins {
                pins: forseti::disk::Pins {
                    active: ["slot:s1".to_string()].into(),
                    pinned: ["artifacts/a".to_string(), "output:o".to_string()].into(),
                    user: ["output:o".to_string()].into(),
                    learned_at: Some(9),
                    merged: ["slot:m".to_string()].into(),
                    costs: [("artifact:gate:p:k".to_string(), 120)].into(),
                },
            },
            Frame::Evict {
                order: 3,
                ids: vec!["build:s1".into(), "image:ab12".into()],
                why: "reclaim".into(),
            },
            Frame::Evicted {
                order: Some(3),
                done: vec![
                    forseti::disk::Evicted {
                        id: "build:s1".into(),
                        kind: forseti::disk::ItemKind::BuildDir,
                        bytes: 5 << 30,
                        why: forseti::disk::Why::Ordered("reclaim".into()),
                        at: 10,
                        refused: None,
                        freed: Some(4 << 30),
                    },
                    forseti::disk::Evicted {
                        id: "image:ab12".into(),
                        kind: forseti::disk::ItemKind::Image,
                        bytes: 1 << 30,
                        why: forseti::disk::Why::Floor,
                        at: 11,
                        refused: Some("in use".into()),
                        freed: None,
                    },
                ],
            },
            Frame::DiskPolicy {
                hash: "abc123".into(),
                policy: Box::new(forseti::disk::policy::DiskPolicy {
                    stop_floor: 2 << 30,
                    // a kind with its idle age: the shape carries the field the report's evictable state reads
                    kinds: [(
                        forseti::disk::ItemKind::Output,
                        forseti::disk::policy::defaults_kind(forseti::disk::ItemKind::Output),
                    )]
                    .into(),
                    hash: "abc123".into(),
                    ..Default::default()
                }),
            },
            Frame::Reclaim {
                order: 4,
                dry_run: true,
            },
            Frame::Reclaimed {
                order: 4,
                plan: vec![forseti::disk::plan::Evict {
                    id: "build:s1".into(),
                    step: 0,
                    why: forseti::disk::plan::Why::Ordered("reclaim".into()),
                    score: Some(1.5),
                    rule: "reclaim".into(),
                }],
            },
            Frame::Inventory {
                artifacts: vec![Held {
                    project: "p".into(),
                    key: "k".repeat(64),
                    variant: forseti::artifact::Variant::Any,
                    kind: "fetch".into(),
                    digest: format!("sha256:{}", "d".repeat(64)),
                    bytes: 4096,
                }],
            },
            Frame::Committed {
                project: "p".into(),
                key: "k".repeat(64),
                variant: forseti::artifact::Variant::Gate,
                kind: "image".into(),
                digest: format!("sha256:{}", "e".repeat(64)),
                bytes: 1 << 30,
                cost_s: 312.5,
            },
            Frame::Evicting {
                items: vec![(
                    "artifact:gate:p:kk".into(),
                    forseti::disk::plan::Why::Step(1),
                )],
            },
            Frame::Export {
                copy: "cp1".into(),
                project: "p".into(),
                key: "kk".into(),
                variant: forseti::artifact::Variant::Author,
                kind: "command".into(),
                offset: 1 << 20,
            },
            Frame::ExportChunk {
                copy: "cp1".into(),
                offset: 1 << 20,
                total: 3 << 20,
                digest: "sha256:aa".into(),
                error: None,
                bytes: vec![7; 64],
            },
            Frame::ExportChunk {
                copy: "cp1".into(),
                offset: 0,
                total: 0,
                digest: String::new(),
                error: Some("the artifact is gone".into()),
                bytes: vec![],
            },
            Frame::ImportBegin {
                copy: "cp1".into(),
                project: "p".into(),
                key: "kk".into(),
                variant: forseti::artifact::Variant::Author,
                kind: "command".into(),
                total: 3 << 20,
                digest: "sha256:aa".into(),
            },
            Frame::ImportPart {
                copy: "cp1".into(),
                have: 1 << 20,
            },
            Frame::ImportChunk {
                copy: "cp1".into(),
                offset: 1 << 20,
                total: 3 << 20,
                bytes: vec![8; 32],
            },
            Frame::Imported {
                copy: "cp1".into(),
                digest: Some("sha256:aa".into()),
                error: None,
            },
            Frame::CopyCancel { copy: "cp1".into() },
            Frame::CopyBusy {
                copy: "cp1".into(),
                item: "import:gate:p:k".into(),
            },
            Frame::ItemFree {
                item: "import:gate:p:k".into(),
            },
            Frame::TelemetryWatch {
                id: 4,
                level: telemetry::Level::Slot,
                ids: vec!["s1-0".into()],
                every_ms: 5,
            },
            Frame::TelemetryUnwatch { id: 4 },
            Frame::Telemetry {
                id: 4,
                every_ms: 5,
                samples: vec![telemetry::Sample {
                    at_ms: 1_700_000_000_123,
                    level: telemetry::Level::Job,
                    id: "a3f".into(),
                    values: [("cpu".to_string(), 1.5), ("mem_mib".to_string(), 812.0)].into(),
                }],
                markers: vec![telemetry::Marker {
                    at_ms: 1_700_000_000_100,
                    id: "a3f".into(),
                    kind: "admitted".into(),
                    detail: String::new(),
                }],
            },
            Frame::TelemetryRange {
                id: 5,
                range: telemetry::Range {
                    level: telemetry::Level::Runner,
                    ids: vec![],
                    from: 1,
                    to: 2,
                    step_ms: 1000,
                    room_bytes: 1 << 19,
                    points: 1024,
                    place: Some(telemetry::Place { day: 0, offset: 96 }),
                },
            },
            Frame::TelemetryRanged {
                id: 5,
                ranged: telemetry::Ranged {
                    series: vec![telemetry::Series {
                        level: telemetry::Level::Runner,
                        id: "runner".into(),
                        metric: "cpu".into(),
                        points: vec![telemetry::Point {
                            t: 1,
                            min: 0.5,
                            max: 3.0,
                            mean: 1.0,
                            last: 2.0,
                        }],
                    }],
                    markers: vec![],
                    next: Some(2),
                    place: Some(telemetry::Place { day: 0, offset: 96 }),
                    missing: vec!["2026-12-27.bin".into()],
                },
            },
            Frame::Rules {
                battery_ok: true,
                heavy_until: Some(1_700_000_000),
            },
            Frame::Rules {
                battery_ok: false,
                heavy_until: None,
            },
            Frame::Machine {
                role: forseti::MachineRole::Shared,
                sizing: Box::new(forseti::SizingSettings {
                    reserve_mib: Some(4096),
                    reserve_threads: Some(4),
                    max_job_mib: Some(12_288),
                    ..forseti::SizingSettings::default()
                }),
            },
            Frame::Ceiling { mib: 26_112 },
            Frame::Ping { at: 7, ms: 7_001 },
            Frame::Pong {
                at: 8,
                ms: 8_001,
                now_ms: 8_050,
                slow: None,
                watch: None,
            },
            Frame::Pong {
                at: 9,
                ms: 9_001,
                now_ms: 9_050,
                slow: Some(SlowCall {
                    label: "launch".into(),
                    attempt: Some("j1.2".into()),
                    age_ms: 75_000,
                    queued_ms: 3_000,
                    call: 12,
                }),
                watch: Some("inotify_init1: Too many open files".into()),
            },
            Frame::bye("done"),
            Frame::Bye {
                why: "refused".into(),
                account: Some("the runner in /r of hub h, process 7, serving".into()),
            },
        ]
    }

    fn wire(frames: &[Frame]) -> Vec<u8> {
        let mut w = FrameWriter::new(Vec::new());
        for f in frames {
            w.write(f).unwrap();
        }
        w.into_inner()
    }

    fn read_all(bytes: &[u8]) -> Result<Vec<Frame>, CodecError> {
        let mut r = FrameReader::new(bytes);
        let mut out = vec![];
        while let Some(f) = r.read()? {
            out.push(f);
        }
        Ok(out)
    }

    /// [D] Every frame, written and read back in one stream, is the frame it was, bytes and key value included.
    #[test]
    fn every_frame_round_trips() {
        let frames = every_frame();
        let back = read_all(&wire(&frames)).unwrap();
        assert_eq!(back.len(), frames.len());
        for (a, b) in frames.iter().zip(&back) {
            assert_eq!(a, b);
        }
    }

    /// [D] A frame of protocol 16 or 17 has none of the unit-key fields: they read as `None`, empty and `Listed`, so an
    /// older runner or hub gives the declared keys; a frame of protocol 18 with them reads them back.
    #[test]
    fn a_protocol_16_units_ask_has_no_output() {
        let r = r#""r":{"job":"a","attempt":1,"nonce":"abababababababababababababababab"}"#;
        let old = format!(
            "{{\"t\":\"units-ask\",{r},\"argv\":[\"a\"]}}\n{{\"t\":\"units\",{r},\"text\":\"x\"}}\n\
             {{\"t\":\"units-plan\",{r},\"skip\":true}}\n"
        );
        let frames = read_all(old.as_bytes()).unwrap();
        assert!(
            matches!(&frames[0], Frame::UnitsAsk { output: None, .. }),
            "{:?}",
            frames[0]
        );
        assert!(
            matches!(&frames[1], Frame::Units { phase: UnitsPhase::Listed, programs, no_key, .. }
                if programs.is_empty() && no_key.is_empty()),
            "{:?}",
            frames[1]
        );
        assert!(
            matches!(&frames[2], Frame::UnitsPlan { then: None, views, .. } if views.is_empty()),
            "{:?}",
            frames[2]
        );
        let new = format!(
            "{{\"t\":\"units-ask\",{r},\"argv\":[],\"output\":{{\"build\":[\"b\"],\"executables\":[\"e\"],\
             \"view_hook_env\":\"V\",\"view_skip_args\":[]}}}}\n\
             {{\"t\":\"units-plan\",{r},\"then\":\"build\"}}\n"
        );
        let frames = read_all(new.as_bytes()).unwrap();
        assert!(
            matches!(&frames[0], Frame::UnitsAsk { output: Some(o), .. } if o.build == ["b"]),
            "{:?}",
            frames[0]
        );
        assert!(
            matches!(
                &frames[1],
                Frame::UnitsPlan {
                    then: Some(Then::Build),
                    ..
                }
            ),
            "{:?}",
            frames[1]
        );
    }

    /// [D] A newer peer's fields are ignored, its frames read as `Unknown` (their bytes skipped, so the next frame
    /// still reads), and fields an older peer doesn't send take their defaults.
    #[test]
    fn unknown_fields_and_frames_are_ignored() {
        let mut stream = Vec::new();
        stream.extend_from_slice(
            br#"{"t":"hello","version":1,"hub_id":"h","new_field":{"x":[1,2]}}"#,
        );
        stream.push(b'\n');
        stream.extend_from_slice(br#"{"t":"teleport","to":"mars","len":3}"#);
        stream.push(b'\n');
        stream.extend_from_slice(&3u32.to_be_bytes());
        stream.extend_from_slice(b"xyz");
        stream.extend_from_slice(br#"{"t":"hello-ok","version":1}"#);
        stream.push(b'\n');
        stream.extend_from_slice(
            br#"{"t":"refuse","r":{"job":"a","attempt":1,"nonce":"abababababababababababababababab"},"why":"w","reason":{"Wormhole":3}}"#,
        );
        stream.push(b'\n');
        let frames = read_all(&stream).unwrap();
        assert_eq!(
            frames,
            vec![
                Frame::Hello {
                    version: 1,
                    hub_id: "h".into()
                },
                Frame::Unknown,
                Frame::HelloOk {
                    version: 1,
                    bundle: String::new(),
                    hub_id: String::new(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: false,
                    attempts: vec![],
                    missing: vec![],
                    ceiling_mib: 0,
                },
                Frame::Refuse {
                    r: JobRef {
                        job: "a".into(),
                        attempt: 1,
                        nonce: Nonce([0xab; 16])
                    },
                    why: "w".into(),
                    reason: None,
                },
            ]
        );
    }

    /// [D] A key's value is in no `Debug` text and no loggable line, and serde writes it only inside the codec.
    #[test]
    fn a_key_frame_is_never_loggable_or_debug_printed() {
        let f = key();
        assert!(!format!("{f:?}").contains(SECRET));
        assert!(!format!("{f:#?}").contains(SECRET));
        assert_eq!(f.loggable(), None);
        assert!(
            serde_json::to_string(&f).is_err(),
            "serde outside the codec"
        );
        // the codec does write it, and only there
        assert!(String::from_utf8_lossy(&wire(&[f])).contains(SECRET));
        // other frames are loggable, without their bytes
        let log = Frame::Log {
            r: r(),
            offset: 0,
            at_ms: 0,
            bytes: b"BYTES".to_vec(),
        };
        let line = log.loggable().unwrap();
        assert!(line.contains("\"t\":\"log\"") && !line.contains("BYTES"));
        // a nonce shows 8 hex digits in Debug
        assert_eq!(format!("{:?}", Nonce([0xab; 16])), "Nonce(abababab)");
    }

    /// [D] A chunk over 1 MiB is refused on both sides: the writer sends nothing, the reader keeps nothing.
    #[test]
    fn binary_chunks_over_1_mib_are_refused() {
        let big = Frame::Blob {
            r: r(),
            sha256: Sha256([0; 32]),
            offset: 0,
            total: 0,
            bytes: vec![0; MAX_CHUNK + 1],
        };
        let mut w = FrameWriter::new(Vec::new());
        assert!(matches!(w.write(&big), Err(CodecError::TooLong { .. })));
        assert!(w.into_inner().is_empty());
        // exactly 1 MiB passes
        let ok = Frame::Blob {
            r: r(),
            sha256: Sha256([0; 32]),
            offset: 0,
            total: 0,
            bytes: vec![0; MAX_CHUNK],
        };
        assert_eq!(read_all(&wire(&[ok])).unwrap().len(), 1);
        // a reader is told a bigger chunk follows: refused before reading it
        let mut stream = br#"{"t":"blob","r":{"job":"a","attempt":1,"nonce":"abababababababababababababababab"},"sha256":"0000000000000000000000000000000000000000000000000000000000000000","len":1048577}"#.to_vec();
        stream.push(b'\n');
        stream.extend_from_slice(&((MAX_CHUNK + 1) as u32).to_be_bytes());
        assert!(matches!(
            read_all(&stream),
            Err(CodecError::TooLong { what: "chunk", .. })
        ));
    }

    /// [D] A job frame needs its whole `JobRef`: without the nonce, or with a short one, it doesn't parse.
    #[test]
    fn a_job_frame_without_a_nonce_does_not_parse() {
        for line in [
            br#"{"t":"cancel","r":{"job":"a","attempt":1}}"#.as_slice(),
            br#"{"t":"cancel","r":{"job":"a","attempt":1,"nonce":"abab"}}"#.as_slice(),
            br#"{"t":"log","r":{"job":"a","attempt":1},"offset":0}"#.as_slice(),
            br#"{"t":"cancel"}"#.as_slice(),
        ] {
            let mut s = line.to_vec();
            s.push(b'\n');
            assert!(
                matches!(read_all(&s), Err(CodecError::Json(_))),
                "{}",
                String::from_utf8_lossy(line)
            );
        }
    }

    proptest! {
        /// [D] Whatever bytes arrive, the reader returns frames or an error, and never panics.
        #[test]
        fn codec_never_panics_on_any_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
            drop(read_all(&bytes));
            // and the same bytes after a valid frame
            let mut s = wire(&[Frame::Ping { at: 1, ms: 0 }]);
            s.extend_from_slice(&bytes);
            drop(read_all(&s));
        }
    }
}
