//! `serve` against a fake [`Platform`]: the protocol loop reaches the machine only through it (the platform split,
//! `docs/develop/sleipnir.md`, "Platforms").

use super::platform::fake::{Calls, Fake, Shared, Up};
use super::*;
use crate::jobs::result::RESULT;
use crate::sync::guard::{GB, Why};
use crate::sync::register::Register;
use forseti::disk::{DiskItem, ItemKind};
use forseti::safety::Level;
use hofr::FrameReader;
use std::sync::{Arc, Mutex};

mod load;

/// What `serve` wrote, shared with the test.
#[derive(Clone, Default)]
struct Out(Shared<Vec<u8>>);

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        saman::lock(&self.0).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Out {
    /// The frames written since the last call.
    fn take(&self) -> Vec<Frame> {
        let bytes = std::mem::take(&mut *saman::lock(&self.0));
        let mut r = FrameReader::new(&bytes[..]);
        let mut v = vec![];
        while let Some(f) = r.read().unwrap() {
            v.push(f);
        }
        v
    }
}

fn serve(b: &saman::Blocking, d: &Path) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_with(b, d, MachineRole::Dedicated, Shared::default())
}

/// [`serve`] as PROFILE, with the fake's memory-pressure level shared with the test.
fn serve_with(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_reserving(b, d, role, pressure, None)
}

/// [`serve_with`], with `--reserve-mib`.
fn serve_reserving(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_full(b, d, role, pressure, reserve_mib, None)
}

/// A dedicated [`serve`] with `--island ISLAND`.
fn serve_island(
    b: &saman::Blocking,
    d: &Path,
    island: &str,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_full(
        b,
        d,
        MachineRole::Dedicated,
        Shared::default(),
        None,
        Some(island),
    )
}

/// [`serve_reserving`], with `--island`.
fn serve_full(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_up(b, d, role, pressure, reserve_mib, island, Up::default())
}

/// [`serve_full`] over the attempt units UP says are running: a `serve` started again beside what an earlier one left.
fn serve_up(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    try_serve_up(b, d, role, pressure, reserve_mib, island, up).unwrap()
}

/// The file whose presence in a test's folder makes the fake commit builds for real ([`start_on`]).
const COMMITS: &str = "fake-commits";

/// A started `serve`, its output, the fake platform's calls and the fake's state.
type Started = (Serve<Out>, Out, Shared<Calls>, Up);

/// [`serve_up`], as the `Result` of starting.
fn try_serve_up(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> villa::Result<Started> {
    let island = island.map(str::to_string);
    let tweak = move |c: &mut Config| {
        c.island = island;
    };
    let (mut s, out, calls, up) = try_serve_as(b, d, role, pressure, up, tweak)?;
    // the reserve is the machine's `jobs.sizing` keys, which the hub sends in the `machine` frame
    if let Some(mib) = reserve_mib {
        let keys = forseti::SizingSettings {
            reserve_mib: Some(mib),
            dedicated_reserve_mib: mib,
            ..Default::default()
        };
        s.machine(b, role, keys);
    }
    Ok((s, out, calls, up))
}

/// A `serve` as PROFILE over the units UP, with TWEAK applied to the config before it starts.
fn try_serve_as(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    up: Up,
    tweak: impl FnOnce(&mut Config),
) -> villa::Result<Started> {
    let out = Out::default();
    let (s, calls) = start_on(b, d, role, pressure, up.clone(), tweak, out.clone())?;
    Ok((s, out, calls, up))
}

/// A `serve` as PROFILE on the fake (pressure and units UP shared with the test), TWEAK on the config, writing to OUT.
fn start_on<W: Write>(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    pressure: Shared<Option<Level>>,
    up: Up,
    tweak: impl FnOnce(&mut Config),
    out: W,
) -> villa::Result<(Serve<W>, Shared<Calls>)> {
    let calls = Shared::<Calls>::default();
    // (the role comes as the hub sends it: the `machine` frame, applied below)
    // a test that wants the fake to commit finished builds into the runner folder's store (as the real platform does,
    // also at the start, for a build that ended while `serve` was down) leaves this file in D first
    if eitri::fs::present(b, d.join(COMMITS)) {
        saman::lock(&calls).commit_root = Some(d.join("root"));
    }
    let runtime = d.join("run");
    eitri::fs::create_dir_all(b, &runtime).unwrap();
    let fake = Fake {
        calls: calls.clone(),
        up,
        pressure,
        ..Fake::new(runtime)
    };
    saman::lock(&calls).avail = Some(fake.avail_mib.clone());
    let mut cfg = Config {
        root: d.join("root"),
        prefix: "t".into(),
        hub_id: "hubA".into(),
        name: "fake".into(),
        watchdog: None,
        allow: Default::default(),
        io_pct: None,
        island: None,
        features: vec![],
        exe: None,
        light: false,
    };
    tweak(&mut cfg);
    let mut s = Serve::with_platform(b, cfg, out, Box::new(fake))?;
    s.machine(b, role, forseti::SizingSettings::default());
    Ok((s, calls))
}

mod act;
mod admission;
mod backlog;
mod cleanup_pass;
mod copies;
mod disk_minutes;
#[cfg(target_os = "linux")]
mod disk_owners;
mod disk_pass;
mod gone_entries;
mod hand;
mod idle;
mod net_watch;
mod no_inputs;
mod one_writer;
mod own_tree;
mod parallel_record;
mod pause;
mod phases;
mod pool_per_job;
mod pool_sizing;
mod presence;
mod psi;
mod pulls;
mod ready;
mod record;
mod refused_starts;
mod reread;
mod results;
mod returned;
mod sizes;
mod stream;
mod time_limit;
mod trigger;
mod wire;

/// A link the hub does not read: each write waits until the test lets the link go (drops its end of GATE), and says
/// first that it has begun (ENTERED); then it keeps what it is given.
struct Held {
    gate: mpsc::Receiver<()>,
    entered: mpsc::Sender<()>,
    out: Shared<Vec<u8>>,
}

impl Write for Held {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        annall::done(self.entered.send(()), "the test reads no more");
        // the test's end of the gate dropped: the hub reads again
        // the writer thread is no runtime's, and `Write::write` carries no token: this makes its own
        annall::done(
            saman::entry(|b| saman::recv(b, &self.gate))
                .expect("the writer's thread takes the token"),
            "the gate is open",
        );
        saman::lock(&self.out).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [D] (serve frame loop design, item 1a) The loop writes through the writer thread's bounded queue: while the hub
/// reads nothing, events are queued and the loop goes on; a full queue ends the link at once (a fault, never a wait), but a
/// ping finds its answer a place also then; once the hub reads, the last pong goes first and what was queued in order.
#[test]
fn events_are_queued_while_the_pipe_is_full_and_a_pong_needs_no_room() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (open, gate) = mpsc::channel::<()>();
        let (entered_tx, entered) = mpsc::channel();
        let written = Shared::<Vec<u8>>::default();
        let held = Held {
            gate,
            entered: entered_tx,
            out: written.clone(),
        };
        let (outbox, writer) = outbox::start(held, 2).unwrap();
        let (mut s, _calls) = start_on(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            Up::default(),
            |_| {},
            outbox,
        )
        .unwrap();
        let ping = |at| Frame::Ping { at, ms: at * 1000 };
        let free = |n: u32| Frame::ItemFree {
            item: n.to_string(),
        };
        // the writer takes the first frame and waits on the link
        assert!(s.send(&free(1)) == Next::Go);
        saman::recv(b, &entered).unwrap();
        // two more fill the queue: the loop goes on, and it answers a ping
        assert!(s.send(&free(2)) == Next::Go, "an event is queued");
        assert!(s.send(&free(3)) == Next::Go, "an event is queued");
        assert!(s.handle(b, ping(1)) == Next::Go, "a pong needs no room");
        assert!(s.handle(b, ping(2)) == Next::Go, "a pong needs no room");
        // the queue is full: the link ends now, rather than the loop waiting for it
        assert!(
            s.send(&free(4)) == Next::Stop,
            "a full queue is a link fault"
        );
        drop(open);
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let mut went = vec![];
        while let Some(f) = r.read().unwrap() {
            match f {
                Frame::Pong { at, .. } => went.push(format!("pong {at}")),
                Frame::ItemFree { item } => went.push(item),
                _ => {}
            }
        }
        assert_eq!(went, ["1", "pong 2", "2", "3"]);
    })
    .unwrap();
}

/// [D] (container-git-reset-org-folder: git climbing out of a cache reset the org folder) A runner folder inside a
/// git work tree is refused when `serve` starts, naming the work tree; the same folder elsewhere starts.
#[test]
fn a_runner_root_inside_a_git_tree_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::create_dir_all(b, d.path().join(".git")).unwrap();
        let up = Up::default();
        let Err(e) = try_serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        ) else {
            panic!("a runner folder in a git work tree started");
        };
        let e = e.to_string();
        assert!(
            e.contains("git work tree") && e.contains(&d.path().display().to_string()),
            "{e}"
        );
        let clean = tempfile::tempdir().unwrap();
        let up = Up::default();
        assert!(
            try_serve_up(
                b,
                clean.path(),
                MachineRole::Dedicated,
                Shared::default(),
                None,
                None,
                up
            )
            .is_ok()
        );
    })
    .unwrap();
}

fn jr() -> JobRef {
    JobRef {
        job: "j1".into(),
        attempt: 1,
        nonce: hofr::Nonce([1; 16]),
    }
}

/// [D] pure (Review 22, blocker 2): what is in use names the caches a running attempt mounts (shared and private), so
/// the disk guard never trims one under a build
#[test]
fn the_live_ids_name_the_caches_a_running_attempt_mounts() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = serve(b, d.path());
        let cache = |name: &str, sharing| forseti::CacheSpec {
            name: name.into(),
            inside: format!("/{name}"),
            kind: None,
            sharing,
            budget_gib: Some(1),
            env: vec![],
            readonly_env: vec![],
            size_env: None,
            stats: None,
        };
        let mut spec = tests_spec();
        spec.derived.caches = vec![
            cache("cargo-home", forseti::Sharing::Shared),
            cache("dnf", forseti::Sharing::Private),
        ];
        let meta = attempts::Meta {
            hub_id: "hubA".into(),
            r: jr(),
            spec: spec.clone(),
            priority: forseti::Priority::P3,
            grant: forseti::Grant {
                cores: 1,
                mem_cap_mib: 256,
                reserve_mib: 128,
            },
            jobs: 1,
            expected: None,
            est: Default::default(),
            bundle: String::new(),
            unit: None,
            record: forseti::attempt::Attempt::restored("j", 1, 0, 0, None),
            input_key: String::new(),
            slot: None,
            no_trace: None,
            test_job: false,
        };
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        s.live.insert(("j1".into(), 1), Live::new(dir, meta));
        let want = crate::sync::cache::item_ids(
            spec.project.as_str(),
            spec.trust,
            spec.role,
            "j1.1",
            &spec
                .derived
                .caches
                .iter()
                .map(crate::sync::cache::SuiteCache::from)
                .collect::<Vec<_>>(),
        );
        assert_eq!(want.len(), 2, "{want:?}");
        let ids = s.live_held();
        for id in &want {
            assert!(ids.contains(id), "{id} is not kept: {ids:?}");
        }
    })
    .unwrap();
}

/// [D] hello answers from the platform: its boot id, whether attempts outlive the link, and the contract's missing
/// items; the probe sends the platform's job-runner features.
#[test]
fn hello_and_probe_come_from_the_platform() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        assert!(
            s.handle(
                b,
                Frame::Hello {
                    version: PROTO_VERSION,
                    hub_id: "hubA".into()
                }
            ) == Next::Go
        );
        let frames = out.take();
        let Some(Frame::HelloOk {
            boot_id,
            linger,
            missing,
            ..
        }) = frames.first()
        else {
            panic!("no hello-ok: {frames:?}");
        };
        assert_eq!(boot_id, "fake-boot");
        assert!(*linger);
        assert_eq!(missing[0].what, "fake item");
        assert!(s.handle(b, Frame::Probe) == Next::Go);
        let frames = out.take();
        let Some(Frame::ProbeResult { features, .. }) = frames.first() else {
            panic!("no probe-result: {frames:?}");
        };
        assert_eq!(features, &vec!["fake-feature".to_string()]);
    })
    .unwrap();
}

/// [D] The probe and every ready say the memory the machine has available, so the hub can tell a user whose floor and
/// reserve leave no room for jobs; a shared machine's `--reserve-mib` is the reserve the budget takes.
#[test]
fn the_available_memory_and_the_set_reserve_reach_the_hub() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve_reserving(
            b,
            d.path(),
            MachineRole::Shared,
            Shared::default(),
            Some(1024),
        );
        assert!(
            s.handle(
                b,
                Frame::Hello {
                    version: PROTO_VERSION,
                    hub_id: "hubA".into()
                }
            ) == Next::Go
        );
        // the look at the hello says the room
        let hello_frames = out.take();
        assert_eq!(
            wire::state_free(&hello_frames),
            Some(16_384 - 1536 - 1024),
            "{hello_frames:?}"
        );
        assert!(s.handle(b, Frame::Probe) == Next::Go);
        let frames = out.take();
        let Some(Frame::ProbeResult {
            mem_available_mib, ..
        }) = frames.first()
        else {
            panic!("no probe-result: {frames:?}");
        };
        assert_eq!(*mem_available_mib, 16_384);
        // a look that finds the memory as it was says nothing more: the `state` of the hello holds the figure
        assert!(s.ready(b) == Next::Go);
        assert!(wire::states(&out.take()).is_empty());
    })
    .unwrap();
}

/// A workstation `serve` on the fake, with TWEAK applied to its config.
fn serve_tweaked(
    b: &saman::Blocking,
    d: &Path,
    tweak: impl FnOnce(&mut Config),
) -> (Serve<Out>, Out) {
    let up = Up::default();
    let (s, out, _, _) =
        try_serve_as(b, d, MachineRole::Shared, Shared::default(), up, tweak).unwrap();
    (s, out)
}

/// A heavy job's offer, as the hub's `offer` frame.
fn heavy_offer() -> Frame {
    let mut spec = super::tests_spec();
    spec.weight = forseti::Weight::Heavy;
    Frame::Job {
        r: jr(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        est: Default::default(),
    }
}

/// [D] A light `serve` (the hub's own machine) takes the laptop's rules: its `ready` counts the user's 2 GiB out of the
/// memory, and a heavy offer is refused for the mode, where the same offer to an ordinary workstation is admitted.
#[test]
fn a_light_serve_holds_heavy_jobs_and_keeps_the_users_reserve() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out) = serve_tweaked(b, d.path(), |c| c.light = true);
        hello(b, &mut s);
        // the first read (at the hello) says the room
        let free = wire::state_free(&out.take());
        assert_eq!(
            free,
            Some(16_384 - 1536 - forseti::LIGHT_RESERVE_MIB as i64)
        );
        s.handle(b, heavy_offer());
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::LightOnly),
                    ..
                }
            )),
            "{frames:?}"
        );

        let other = tempfile::tempdir().unwrap();
        let (mut s, out) = serve_tweaked(b, other.path(), |_| {});
        hello(b, &mut s);
        out.take();
        s.handle(b, heavy_offer());
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{frames:?}"
        );
    })
    .unwrap();
}

/// [D] The hub's `rules` change a light `serve`'s admission from the next offer: the laptop-only mode's end lets the
/// heavy offer in, and the battery switch reaches its limits. Another runner takes the battery switch only.
#[test]
fn rules_change_a_light_serves_admission_and_the_battery_of_every_serve() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out) = serve_tweaked(b, d.path(), |c| c.light = true);
        hello(b, &mut s);
        assert!(
            s.handle(
                b,
                Frame::Rules {
                    battery_ok: true,
                    heavy_until: Some(now_s() + 3600),
                }
            ) == Next::Go
        );
        assert_eq!(
            (s.limits.no_jobs_on_battery, s.limits.light_only),
            (false, true)
        );
        out.take();
        s.handle(b, heavy_offer());
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{frames:?}"
        );
        assert!(
            s.handle(
                b,
                Frame::Rules {
                    battery_ok: false,
                    heavy_until: None,
                }
            ) == Next::Go
        );
        assert!(s.limits.no_jobs_on_battery);

        let other = tempfile::tempdir().unwrap();
        let (mut s, _) = serve_tweaked(b, other.path(), |_| {});
        hello(b, &mut s);
        let before = s.limits;
        s.handle(
            b,
            Frame::Rules {
                battery_ok: false,
                heavy_until: Some(now_s() + 3600),
            },
        );
        assert_eq!(s.limits, before.with_battery_ok(false));
    })
    .unwrap();
}

/// [D] pure: the bundle folder is `<root>/bin/<version>/`, read from the binary's path; a binary elsewhere is in none.
#[test]
fn the_installed_bundle_is_the_folder_the_binary_runs_from() {
    assert_eq!(
        installed_bundle(
            Path::new("/r"),
            Path::new("/r/bin/0123456789abcdef/sleipnir")
        ),
        Some("/r/bin/0123456789abcdef".into())
    );
    assert_eq!(
        installed_bundle(Path::new("/r"), Path::new("/usr/bin/sleipnir")),
        None
    );
}

/// [D] The binary a `serve` runs from (the installed bundle, not the hub) names its bundle; with no binary given, the
/// process's own is no bundle.
#[test]
fn a_serve_with_its_own_binary_keeps_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("root/bin/b1/sleipnir");
        let (s, _) = serve_tweaked(b, d.path(), |c| {
            c.exe = Some(exe.clone());
        });
        assert_eq!(s.bundle, "b1");
        let plain = tempfile::tempdir().unwrap();
        let (s, _) = serve_tweaked(b, plain.path(), |_| {});
        assert_eq!(s.bundle, "");
    })
    .unwrap();
}

/// [D] An attempt from offer to finished through the platform: admitted on its machine, launched by it (on the
/// attempt's own empty source), its log and result pumped once the platform says its unit is down; a cancel of a
/// started attempt is the platform's kill.
#[test]
fn an_attempt_runs_through_the_platform() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        let frames = out.take();
        assert!(
            matches!(frames.first(), Some(Frame::Admit { .. })),
            "{frames:?}"
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let frames = out.take();
        assert!(
            matches!(frames.first(), Some(Frame::Started { unit, .. }) if unit == "fake-j1"),
            "{frames:?}"
        );
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        assert_eq!(
            saman::lock(&calls).launched,
            vec![("j1".to_string(), dir.join("src"))]
        );
        // a cancel while it runs is the platform's kill, after the reason is written
        s.handle(b, Frame::Cancel { r: jr() });
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        // the unit is down: the poll that checks units (tick's, every READY_EVERY) pumps the log, then finished; the
        // ended attempt's cleanup goes through the platform
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        s.cleanup(b);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Log { .. })),
            "{frames:?}"
        );
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Finished { .. })),
            "{frames:?}"
        );
        assert!(saman::lock(&calls).cleanups >= 1);
    })
    .unwrap();
}

/// A spec whose stage declares the output `target`, as a cargo stage does.
fn spec_with_target() -> forseti::JobSpec {
    let mut spec = super::tests_spec();
    spec.name = "build".into();
    spec.derived.outputs = vec![forseti::OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: forseti::Point::Env("OUT_DIR".into()),
        mtime: true,
        reuse: forseti::Reuse::Always,
        trim: forseti::TrimDecl::default(),
    }];
    spec
}

/// Offers SPEC's attempt to S and starts it; the frames the start gives.
fn offer_and_start(b: &saman::Blocking, s: &mut Serve<Out>, out: &Out, spec: &forseti::JobSpec) {
    offer_and_start_as(b, s, out, spec, &jr());
}

/// [`offer_and_start`] for the attempt R.
fn offer_and_start_as(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    spec: &forseti::JobSpec,
    r: &JobRef,
) {
    s.handle(
        b,
        Frame::Job {
            r: r.clone(),
            spec: Box::new(spec.clone()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            est: Default::default(),
        },
    );
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Admit { .. })),
        "{frames:?}"
    );
    s.handle(
        b,
        Frame::Start {
            r: r.clone(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
}

/// The `lend` of the result of the attempt S ends now (its unit down, the result written as a pass).
fn ended_lend(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    up: &Up,
    dir: &Path,
) -> serde_json::Value {
    eitri::replace_file(
        b,
        std::path::Path::new(&dir.join(RESULT)),
        br#"{"verdict":"Pass"}"#,
    )
    .unwrap();
    saman::lock(up).clear();
    assert!(s.pump(b, true) == Next::Go);
    s.cleanup(b);
    out.take()
        .into_iter()
        .find_map(|f| match f {
            Frame::Finished { result, .. } => Some(result),
            _ => None,
        })
        .expect("a finished frame")["lend"]
        .clone()
}

/// [D] (desktop, 2026-12-24: a borrow of 144 s, and no row said which part of it) The probe of the file system inside a
/// borrow has a phase row of its own, before the row of the whole borrow.
#[test]
fn the_probe_inside_a_borrow_has_its_own_phase_row() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        offer_and_start(b, &mut s, &out, &spec_with_target());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let phases: Vec<String> = crate::jobs::phases::read(b, &dir)
            .into_iter()
            .map(|r| r.phase)
            .filter(|p| p.starts_with("outputs-"))
            .collect();
        assert_eq!(phases, ["outputs-probe", "outputs-borrow"]);
    })
    .unwrap();
}

/// The folder of the parts under ROOT, broken: it is a file, so no start can be made.
fn break_parts(b: &saman::Blocking, root: &Path) {
    eitri::fs::write(b, root.join("parts"), b"").unwrap();
}

/// [D] A build that gets no start for a file error builds in folders of its own, and its result says so with the
/// typed reason, not only the runner's log.
#[test]
fn a_build_with_no_start_has_a_private_outputs_fact_in_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        let root = d.path().join("root");
        let spec = spec_with_target();
        hello(b, &mut s);
        out.take();
        break_parts(b, &root);
        offer_and_start(b, &mut s, &out, &spec);
        let dir = attempts::dir(&root, "j1", 1);
        let lend = ended_lend(b, &mut s, &out, &up, &dir);
        assert_eq!(
            lend,
            serde_json::json!({"outcome": "private", "reason": "io"})
        );
    })
    .unwrap();
}

/// [D] (the desktop, 2026-12-21: private `target` folders of closed jobs held 75 GiB for a day, until `keep`) When the hub
/// collects an attempt (`done`), the private folders of its declared outputs go; its log and its records stay for their
/// keep time.
#[test]
fn a_collected_attempt_loses_its_private_output_folders_and_keeps_its_records() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        let root = d.path().join("root");
        let spec = spec_with_target();
        hello(b, &mut s);
        out.take();
        // no start can be made: this attempt builds in a folder of its own
        break_parts(b, &root);
        offer_and_start(b, &mut s, &out, &spec);
        let dir = attempts::dir(&root, "j1", 1);
        let own = dir.join("outputs").join("target");
        eitri::fs::create_dir_all(b, own.join("debug")).unwrap();
        eitri::replace_file(b, std::path::Path::new(&own.join("debug/big")), b"built").unwrap();
        let lend = ended_lend(b, &mut s, &out, &up, &dir);
        assert_eq!(lend["outcome"], "private", "{lend}");
        assert!(
            eitri::fs::present(b, &own),
            "kept until the hub collects it"
        );
        s.look_due = false;
        s.handle(b, Frame::Done { r: jr() });
        assert!(
            !eitri::fs::present(b, &own),
            "the private output folder goes at the collect"
        );
        assert!(
            s.look_due,
            "an attempt that leaves the live map owes a look: the parts that it held go there"
        );
        assert!(eitri::fs::present(b, dir.join(RESULT)), "the result stays");
        assert!(
            eitri::fs::present(b, dir.join(attempts::LOG)),
            "the log stays"
        );
    })
    .unwrap();
}

/// [D] (serve frame loop design, 7b: the hub cancels a running attempt it never gave) An attempt an earlier `serve`
/// started, which this one only finds in its folder (and lists at hello), is killed by the hub's `cancel` all the same.
#[test]
fn a_cancel_for_a_listed_attempt_kills_its_unit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        hello(b, &mut s);
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Started { .. })),
            "it started"
        );
        drop(s);
        // the fake's job-exec wrote its result at launch; a running attempt has none yet
        eitri::fs::remove_file(
            b,
            attempts::dir(&d.path().join("root"), "j1", 1).join(RESULT),
        )
        .unwrap();
        // a new `serve` (the link came back): the attempt is only in its folder, its unit up
        let (mut s2, out2, calls2, _) = serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        hello(b, &mut s2);
        let listed = out2.take().into_iter().find_map(|f| match f {
            Frame::HelloOk { attempts, .. } => Some(attempts),
            _ => None,
        });
        assert!(
            listed.is_some_and(|a| a
                .iter()
                .any(|l| l.r == jr() && l.state == AttemptState::Running)),
            "it is listed running"
        );
        assert!(s2.handle(b, Frame::Cancel { r: jr() }) == Next::Go);
        assert_eq!(saman::lock(&calls2).killed, vec!["j1_1".to_string()]);
    })
    .unwrap();
}

/// [D] A `log` frame carries the runner's clock at the read of its chunk (`at_ms`, milliseconds since the epoch), and a
/// frame an old runner sent, with no `at_ms`, reads as 0.
#[test]
fn a_log_chunk_carries_the_runners_read_time() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        out.take();
        saman::lock(&up).clear();
        let before = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        assert!(s.pump(b, true) == Next::Go);
        let after = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let at: Vec<u64> = out
            .take()
            .iter()
            .filter_map(|f| match f {
                Frame::Log { at_ms, .. } => Some(*at_ms),
                _ => None,
            })
            .collect();
        assert!(!at.is_empty(), "no log frame was sent");
        assert!(
            at.iter().all(|t| (before..=after).contains(t)),
            "{at:?} not in {before}..={after}"
        );
        let mut sent = serde_json::to_value(Frame::Log {
            r: jr(),
            offset: 0,
            at_ms: 7,
            bytes: vec![],
        })
        .unwrap();
        assert_eq!(sent["at_ms"], 7);
        sent.as_object_mut().unwrap().remove("at_ms");
        let old: Frame = serde_json::from_value(sent).unwrap();
        assert!(matches!(old, Frame::Log { at_ms: 0, .. }), "{old:?}");
    })
    .unwrap();
}

// [D] (the org hub, 2026-11-28 06:10 and 06:21: the desktop's link lost for "no frame for 45 s" at load 33): the
// cleanup pass (`podman ps`, the unit and slice lists, the removals, each up to 30 s on a busy machine) runs on a thread
// of its own, never in the loop that sends the pings; a second pass asked for while one runs waits for its end
#[test]
fn the_cleanup_pass_runs_off_the_protocol_loop() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _up) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.cleanup(b);
        s.cleanup(b);
        let threads = saman::lock(&calls).cleanup_threads.clone();
        assert!(matches!(saman::recv(b, &rx).unwrap(), Event::Cleaned));
        assert_eq!(
            *saman::lock(&threads),
            vec!["serve-cleanup".to_string()],
            "one pass, on its own thread"
        );
        s.cleaned(b);
        assert!(matches!(saman::recv(b, &rx).unwrap(), Event::Cleaned));
        s.cleaned(b);
        assert_eq!(
            saman::lock(&threads).len(),
            2,
            "the pass asked for meanwhile ran after"
        );
        assert!(rx.try_recv().is_err(), "and no third");
    })
    .unwrap();
}

/// Offers `jr()` and answers its admit, with the units command ARGV asked for before `start`.
fn offered_with_units(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    argv: Option<Vec<String>>,
) {
    offered_with_output(b, s, out, argv, None);
}

/// [`offered_with_units`] for a stage with output keys: OUTPUT rides on the `units-ask`.
fn offered_with_output(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    argv: Option<Vec<String>>,
    output: Option<hofr::OutputSpec>,
) {
    s.handle(
        b,
        Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        },
    );
    out.take();
    s.handle(
        b,
        Frame::Job {
            r: jr(),
            spec: Box::new(super::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            est: Default::default(),
        },
    );
    out.take();
    if let Some(argv) = argv {
        s.handle(
            b,
            Frame::UnitsAsk {
                r: jr(),
                argv,
                output,
            },
        );
    }
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
}

/// [D] A stage that keeps pass records per unit: `start` lists the units through the platform and sends `units`, and
/// the attempt waits; the hub's plan then launches it with the plan's command, not the job's own.
#[test]
fn a_units_plan_replaces_the_command_and_launches() {
    saman::entry(|b| {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(b, d.path());
    saman::lock(&calls).units = Some("a crates/a\n".into());
    offered_with_units(b, &mut s, &out, Some(vec!["list".into()]));
    let frames = out.take();
    assert!(
        matches!(frames.as_slice(), [Frame::Units { text, err: None, .. }] if text == "a crates/a\n"),
        "{frames:?}"
    );
    assert_eq!(saman::lock(&calls).listed, vec![vec!["list".to_string()]]);
    assert!(
        saman::lock(&calls).launched.is_empty(),
        "it waits for the plan"
    );
    s.handle(b, Frame::UnitsPlan {
        r: jr(),
        why: None,
        argv: Some(vec!["only".into(), "a".into()]),
        skip: false,
        then: None,
        views: vec![],
    });
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Started { .. })),
        "{frames:?}"
    );
    assert_eq!(
        saman::lock(&calls).commands,
        vec![vec!["only".to_string(), "a".to_string()]]
    );
}).unwrap();
}

/// [D] A plan that says `skip` runs nothing: the attempt ends with a pass and no launch.
#[test]
fn a_skipped_plan_passes_without_running() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).units = Some("a crates/a\n".into());
        offered_with_units(b, &mut s, &out, Some(vec!["list".into()]));
        out.take();
        s.handle(
            b,
            Frame::UnitsPlan {
                r: jr(),
                why: None,
                argv: None,
                skip: true,
                then: None,
                views: vec![],
            },
        );
        assert!(saman::lock(&calls).launched.is_empty());
        let result = crate::jobs::result::ResultJson::read(
            b,
            &attempts::dir(&d.path().join("root"), "j1", 1),
        )
        .unwrap();
        assert_eq!(result.verdict, Verdict::Pass);
    })
    .unwrap();
}

/// [D] A plan of none runs the job as it is; an empty command is answered with empty text and no platform call.
#[test]
fn no_plan_runs_the_job_whole() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).units = Some("a crates/a\n".into());
        offered_with_units(b, &mut s, &out, Some(vec!["list".into()]));
        out.take();
        s.handle(
            b,
            Frame::UnitsPlan {
                r: jr(),
                why: None,
                argv: None,
                skip: false,
                then: None,
                views: vec![],
            },
        );
        assert!(matches!(out.take().first(), Some(Frame::Started { .. })));
        assert_eq!(
            saman::lock(&calls).commands,
            vec![super::tests_spec().command]
        );
        let d2 = tempfile::tempdir().unwrap();
        let (mut s2, out2, calls2, _) = serve(b, d2.path());
        offered_with_units(b, &mut s2, &out2, Some(vec![]));
        let frames = out2.take();
        assert!(
            matches!(frames.as_slice(), [Frame::Units { text, err: None, .. }] if text.is_empty()),
            "{frames:?}"
        );
        assert!(saman::lock(&calls2).listed.is_empty());
    })
    .unwrap();
}

/// [D] The cleanup has no timer (the rule: events, not timers): only time passing, with ticks between, runs none. It
/// runs at `serve`'s start, at the hello, at each attempt's end and at the hub's drop (those have their own tests).
#[test]
fn time_alone_runs_no_cleanup() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let before = saman::lock(&calls).cleanups;
        // 25 times 30 s, a frame read between (the link stays up): more than the old ten minutes
        for _ in 0..25 {
            clock.advance(Duration::from_secs(30));
            // the loop reads a frame (`frame_loop`): the link is not lost
            s.last_frame = stund::Instant::now();
            assert!(s.tick(b) == Next::Go);
        }
        assert_eq!(saman::lock(&calls).cleanups, before, "12 minutes passed");
    })
    .unwrap();
}

/// [D] The hello runs a cleanup pass after it took the running attempts on: a runner
/// that crashed leaves its units and cgroups, and the next link collects them.
#[test]
fn the_hello_runs_a_cleanup() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        assert_eq!(saman::lock(&calls).cleanups, 0);
        hello(b, &mut s);
        out.take();
        assert_eq!(saman::lock(&calls).cleanups, 1);
    })
    .unwrap();
}

/// The fake machine's available memory is MIB from now on (`Fake::avail_mib`; the calls' `read` holds no memory figure).
fn set_avail(calls: &Shared<Calls>, mib: u64) {
    let avail = saman::lock(calls).avail.clone().expect("a test's serve");
    *saman::lock(&avail) = mib;
}

fn offer(b: &saman::Blocking, s: &mut Serve<Out>) {
    s.handle(
        b,
        Frame::Job {
            r: jr(),
            spec: Box::new(super::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            est: Default::default(),
        },
    );
}

/// [D] A platform with its own memory-pressure event (a Mac's) is the controller's pressure: at warn the controller holds
/// (its `state` says so and it pulls no job), and at normal it holds no more.
#[test]
fn the_platforms_pressure_event_holds_the_offers() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(std::time::Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, _, _) = serve_with(b, d.path(), MachineRole::Shared, pressure.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        *saman::lock(&pressure) = Some(Level::Tight);
        clock.advance(std::time::Duration::from_secs(2));
        s.ready(b);
        let frames = out.take();
        assert!(
            wire::states(&frames)
                .last()
                .is_some_and(|(_, _, holds)| *holds),
            "{frames:?}"
        );
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::Pull { .. })),
            "{frames:?}"
        );
        *saman::lock(&pressure) = Some(Level::Normal);
        clock.advance(std::time::Duration::from_secs(2));
        s.ready(b);
        let frames = out.take();
        let last = frames.iter().rev().find_map(|f| match f {
            Frame::State { frame, .. } => Some(frame.state.clone()),
            _ => None,
        });
        assert!(
            last.is_some_and(|st| !matches!(
                st,
                forseti::control::State::Hold(forseti::control::Reason::Over { .. })
            )),
            "{frames:?}"
        );
    })
    .unwrap();
}

/// [D] The controller never acts on the hub's health canary (the fault of 2026-12-08: "the canary `true` ended
/// evicted" on the desktop, under pressure from other load): over the shed target a running canary, this hub's only
/// attempt, is neither shed nor killed. It frees nothing, and its end would fail the runner's health check.
#[test]
fn the_controller_never_sheds_a_health_canary() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(std::time::Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve_with(
            b,
            d.path(),
            MachineRole::Dedicated,
            Arc::new(Mutex::new(None)),
        );
        saman::lock(&calls).psi_trigger = true;
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        s.ready(b);
        out.take();
        let mut spec = super::tests_spec();
        spec.kind = forseti::Kind::Canary;
        spec.command = vec!["true".into()];
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(spec),
                priority: forseti::Priority::P1,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        // the fake's job-exec wrote its result at launch; a running canary has none yet
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        // the memory is short, and 30 % of each window the work slice stalls on it: over the dedicated shed target (20 %)
        set_avail(&calls, 900);
        for _ in 0..4 {
            clock.advance(std::time::Duration::from_secs(2));
            saman::lock(&calls).read.mem_full_work_us += 600_000;
            s.ready(b);
        }
        assert_eq!(saman::lock(&calls).killed, Vec::<String>::new());
        assert_eq!(crate::linux::jobexec::read_kill_reason(b, &dir), None);
    })
    .unwrap();
}

/// Offers timing job ID (attempt 1) to S.
fn offer_timing(b: &saman::Blocking, s: &mut Serve<Out>, id: &str) -> JobRef {
    let r = JobRef {
        job: id.into(),
        ..jr()
    };
    let mut spec = super::tests_spec();
    spec.lane = forseti::Lane::Timing { pinned: Some(0) };
    s.handle(
        b,
        Frame::Job {
            r: r.clone(),
            spec: Box::new(spec),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            est: super::warm_est(512),
        },
    );
    r
}

/// [D] (design §5.6) A timing attempt takes the island before it starts (work moves to the rest) and knows it
/// (`DRGNX_PERF_ISLAND`); a second waits `IslandBusy` while it runs; at its end the work gets every CPU again.
#[test]
fn the_work_slice_moves_off_the_island_and_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve_island(b, d.path(), "0-5,12-17");
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        saman::lock(&calls).islands.clear();
        let r = offer_timing(b, &mut s, "t1");
        s.handle(
            b,
            Frame::Start {
                r: r.clone(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        assert_eq!(
            saman::lock(&calls).islands,
            vec![Some("0-5,12-17".to_string())]
        );
        assert!(
            saman::lock(&calls).envs[0].contains(&("DRGNX_PERF_ISLAND".into(), "0-5,12-17".into())),
            "{:?}",
            saman::lock(&calls).envs
        );
        out.take();
        offer_timing(b, &mut s, "t2");
        let frames = out.take();
        assert!(
            matches!(
                frames.first(),
                Some(Frame::Refuse {
                    reason: Some(forseti::WaitReason::IslandBusy),
                    ..
                })
            ),
            "{frames:?}"
        );
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert!(s.tick(b) == Next::Go);
        assert_eq!(
            saman::lock(&calls).islands,
            vec![Some("0-5,12-17".to_string()), None]
        );
    })
    .unwrap();
}

/// [D] (design §5.6, plan risk 4) `serve` killed mid-timing: at its next start, with the timing job gone, the work
/// slice gets every CPU back before anything else.
#[test]
fn a_restart_restores_the_work_slices_cpus() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve_island(b, d.path(), "0-5,12-17");
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        let r = offer_timing(b, &mut s, "t1");
        s.handle(
            b,
            Frame::Start {
                r,
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        assert_eq!(
            saman::lock(&calls).islands.last(),
            Some(&Some("0-5,12-17".to_string()))
        );
        // killed: nothing of it runs on, and the job went with it
        drop(s);
        saman::lock(&up).clear();
        let (_s2, _, calls2, _) = serve_island(b, d.path(), "0-5,12-17");
        assert_eq!(saman::lock(&calls2).islands, vec![None]);
    })
    .unwrap();
}

/// [D] A `serve` that stops lets no freeze go (the records and marks say them), and a `serve` that starts lets go on what
/// an earlier one left paused (its attempt's `disturbed` mark says `paused`) with no record of a controller's freeze and no
/// mark of the user's: such a job never waits for nothing.
#[test]
fn serve_start_resumes_what_was_paused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        offer(b, &mut s);
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        // still running: no result yet, its unit up; it was paused with no record, then this serve was killed
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::fs::remove_file(b, dir.join(crate::jobs::result::RESULT)).unwrap();
        crate::linux::jobexec::disturbed(b, &dir, "paused").unwrap();
        s.end(b);
        assert!(
            saman::lock(&calls).unpaused.is_empty(),
            "a stop lets nothing go"
        );
        let (_s2, _, calls2, _) = serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        assert_eq!(
            saman::lock(&calls2).unpaused,
            ["j1_1"],
            "a start lets the left one go, by its run id"
        );
    })
    .unwrap();
}

/// Item REL of KIND, last used at LAST_USED (epoch seconds), made under the runner folder of D and registered.
fn put(b: &saman::Blocking, d: &Path, rel: &str, kind: ItemKind, last_used: u64) {
    put_of(b, d, rel, kind, last_used, GB);
}

/// [`put`], of BYTES.
fn put_of(b: &saman::Blocking, d: &Path, rel: &str, kind: ItemKind, last_used: u64, bytes: u64) {
    let root = d.join("root");
    eitri::fs::create_dir_all(b, root.join(rel)).unwrap();
    eitri::replace_file(b, std::path::Path::new(&root.join(rel).join("f")), b"bytes").unwrap();
    let item = DiskItem {
        id: rel.into(),
        kind,
        owner: "p".into(),
        machine: String::new(),
        bytes,
        last_used,
        created: last_used,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: forseti::JobTrust::Private,
    };
    Register::open(b, &root)
        .unwrap()
        .add(b, item, Path::new(rel))
        .unwrap();
}

fn hello(b: &saman::Blocking, s: &mut Serve<Out>) {
    s.handle(
        b,
        Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        },
    );
}

/// REG's policy with an event that reads one size in one go, and at most QUOTA bytes.
fn one_size_a_read(b: &saman::Blocking, reg: &mut Register, quota: Option<u64>) {
    let role = forseti::MachineRole::Dedicated;
    let own = Default::default();
    let mut p = forseti::disk::policy::resolve(1000 * GB, role, &own, Default::default()).0;
    p.measure_budget_s = 0;
    p.quota = quota;
    reg.set_policy(b, &p).unwrap();
}

/// [D] §4.8, batch 4: below the stop floor an offer is refused with the numbers (a pass holds no job) and that event
/// starts the pass (the old artifact goes); the next offer, with the space back, is admitted. The loop has no tick of its
/// own for the disk: the check's timer runs only while an offer waits for disk; the admitted job's folder is in use and stays.
#[test]
fn serve_runs_the_guard_before_admission_and_every_ten_minutes() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let root = d.path().join("root");
        put(b, d.path(), "artifacts/old", ItemKind::Artifact, 0);
        // below the stop floor (20 GB of 1 TB): step 1 takes items whatever drgnx's reserve (step 3 keeps it)
        saman::lock(&calls).disk_free = [10 * GB, 10 * GB, 10 * GB, 10 * GB, 90 * GB].into();
        offer(b, &mut s);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::DiskFloorStop { .. }),
                    ..
                }
            )),
            "the offer is refused for the floor, with its numbers: {frames:?}"
        );
        assert!(
            !eitri::fs::present(b, root.join("artifacts/old")),
            "the event's pass ran"
        );
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Evicted { order: None, done }
            if done.iter().any(|e| e.id == "artifacts/old" && e.refused.is_none()))),
            "{frames:?}"
        );
        offer(b, &mut s);
        let frames = out.take();
        assert!(
            matches!(frames.last(), Some(Frame::Admit { .. })),
            "{frames:?}"
        );
        // the timer: not before ten minutes, then a pass
        put(b, d.path(), "artifacts/older", ItemKind::Artifact, 0);
        assert!(s.tick(b) == Next::Go);
        assert!(
            eitri::fs::present(b, root.join("artifacts/older")),
            "not before ten minutes"
        );
        let base = s.disk.last_pass;
        saman::lock(&calls).disk_free = [10 * GB, 10 * GB, 10 * GB, 10 * GB, 90 * GB].into();
        s.disk.last_pass = base - Duration::from_secs(600);
        s.link.refused("w1", true, false); // a job waits for disk: only then has the check a timer
        assert!(s.tick(b) == Next::Go);
        assert!(
            !eitri::fs::present(b, root.join("artifacts/older")),
            "the timer's pass"
        );
        // the admitted attempt's folder is the hub's until it is collected
        assert!(eitri::fs::present(b, attempts::dir(&root, "j1", 1)));
        let reg = Register::open(b, &root).unwrap();
        assert!(reg.get("jobs/j1.1").is_some(), "registered at admission");
    })
    .unwrap();
}

/// [D] RF2: a `serve` the hub hasn't spoken to keeps the pins the hub sent last (written down), and its pass stops
/// once the floor is met: the oldest unpinned item goes, the pinned one and the rest stay.
#[test]
fn without_the_hub_the_guard_keeps_the_last_pins_and_meets_the_floor() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let (mut a, _, _, _) = serve(b2, d.path());
        hello(b2, &mut a);
        a.handle(
            b2,
            Frame::Pins {
                pins: forseti::disk::Pins {
                    active: Default::default(),
                    pinned: ["artifacts/keep".to_string()].into(),
                    ..Default::default()
                },
            },
        );
        drop(a);
        put(b2, d.path(), "artifacts/keep", ItemKind::Artifact, 0);
        put(b2, d.path(), "artifacts/a", ItemKind::Artifact, 1);
        put(b2, d.path(), "artifacts/b", ItemKind::Artifact, 2);
        let (mut b, _, calls, _) = serve(b2, d.path());
        assert!(b.disk.pins.pinned.contains("artifacts/keep"));
        assert!(b.disk.pins.learned_at.is_some());
        // the plan's reading, the first eviction's, then the stop floor (20 GB of 1 TB) is met
        saman::lock(&calls).disk_free = [10 * GB, 10 * GB, 90 * GB].into();
        assert!(b.guard_pass_now() == Next::Go);
        let root = d.path().join("root");
        assert!(!eitri::fs::present(b2, root.join("artifacts/a")));
        assert!(
            eitri::fs::present(b2, root.join("artifacts/b")),
            "the floor was met"
        );
        assert!(
            eitri::fs::present(b2, root.join("artifacts/keep")),
            "pinned"
        );
    })
    .unwrap();
}

/// [D] runner disk spec §12: a pass reads each job folder's own attempt record: a finished folder its hub has not
/// collected is held (a queued job's pin, for `keep-uncollected`) past its kind's `keep`; a collected one goes by `keep`.
#[test]
fn a_pass_keeps_an_uncollected_job_folder_and_drops_a_collected_one() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        for (job, collected) in [("u1", false), ("c1", true)] {
            let rel = format!("jobs/{job}.1");
            // last used at the epoch: past the job folder's `keep` (1 day)
            put(b, d.path(), &rel, ItemKind::JobFolder, 0);
            let dir = root.join(&rel);
            let mut meta = attempts::Meta {
                hub_id: "hubB".into(),
                r: hofr::JobRef {
                    job: job.into(),
                    attempt: 1,
                    nonce: hofr::Nonce([1; 16]),
                },
                spec: crate::serve::tests_spec(),
                priority: forseti::Priority::P3,
                grant: forseti::Grant {
                    cores: 1,
                    mem_cap_mib: 256,
                    reserve_mib: 128,
                },
                jobs: 1,
                expected: None,
                est: Default::default(),
                bundle: "v1".into(),
                unit: None,
                record: forseti::attempt::Attempt::restored("j", 1, 0, 0, Some(0)),
                input_key: String::new(),
                slot: None,
                no_trace: None,
                test_job: false,
            };
            // the record says whether the hub took the result: closed, or kept for it
            meta.record.phase = if collected {
                forseti::attempt::Phase::Closed {
                    why: forseti::attempt::Release::Collected,
                }
            } else {
                forseti::attempt::Phase::Kept {
                    cause: forseti::attempt::Cause::Finished,
                }
            };
            attempts::write_meta(b, &dir, &meta).unwrap();
            eitri::replace_file(b, &dir.join(crate::jobs::result::RESULT), b"{}").unwrap();
        }
        // plenty of free space: only `keep` (step 6, an idle pass) may take a folder
        s.guard_pass_now();
        assert!(
            eitri::fs::present(b, root.join("jobs/u1.1")),
            "not collected: held"
        );
        assert!(
            !eitri::fs::present(b, root.join("jobs/c1.1")),
            "collected, past keep: removed"
        );
    })
    .unwrap();
}

/// In the runner folder of D: the image artifact of key `d…` (project `p`, gate) whose record names podman's image
/// `36ed…`, and that image's item of 10 GB. The artifact's register id and the image's.
fn image_artifact(b: &saman::Blocking, d: &Path) -> (String, String) {
    use crate::artifact::image::{RECORD, Recorded};
    use crate::artifact::store::Store;
    use forseti::ArtifactKey;
    use forseti::artifact::Variant;
    let root = d.join("root");
    let k = ArtifactKey("d".repeat(64));
    let image_id = format!("36ed{}", "1".repeat(60));
    let mut reg = Register::open(b, &root).unwrap();
    let part = Store::at(&root)
        .begin(b, "p", Variant::Gate, "image", &k)
        .unwrap()
        .part()
        .unwrap();
    let rec = Recorded {
        id: image_id.clone(),
        source: "built".into(),
        reference: None,
    };
    eitri::replace_file(
        b,
        Path::new(&part.path().join(RECORD)),
        AsRef::<[u8]>::as_ref(&serde_json::to_vec(&rec).unwrap()),
    )
    .unwrap();
    part.commit(b, &mut reg, 0).unwrap();
    reg.add(
        b,
        DiskItem {
            bytes: 10 * GB,
            ..crate::sync::guard::image_item(&image_id, "localhost/p-image", "p", 0)
        },
        Path::new(""),
    )
    .unwrap();
    (
        forseti::artifact::item_id(Variant::Gate, "p", &k),
        format!("image:{image_id}"),
    )
}

/// [D] placement spec §7.2, §7.3: the hub pins an image artifact; its podman image (10 GB, the only other item) is
/// over the owner's 1 GB quota, yet the timer's pass plans nothing and removes nothing: the pass reads the pins with
/// the artifact's image.
#[test]
fn a_pass_keeps_the_image_of_a_pinned_image_artifact() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).quota_gb = Some(1);
        hello(b, &mut s);
        out.take();
        let (art, image) = image_artifact(b, d.path());
        s.handle(
            b,
            Frame::Pins {
                pins: forseti::disk::Pins {
                    pinned: [art].into(),
                    ..Default::default()
                },
            },
        );
        assert!(s.guard_pass_now() == Next::Go);
        let named: Vec<String> = out
            .take()
            .into_iter()
            .filter_map(|f| match f {
                Frame::Evicted { done, .. } => Some(done),
                _ => None,
            })
            .flatten()
            .map(|e| e.id)
            .collect();
        assert!(
            !named.contains(&image),
            "the pass took the image: {named:?}"
        );
        assert!(
            Register::open(b, &d.path().join("root"))
                .unwrap()
                .get(&image)
                .is_some()
        );
    })
    .unwrap();
}

/// [D] placement spec §7.2: when the hub says an image artifact is in use, its podman image is in use too: `live_ids`
/// (what `apply` re-checks before each removal) names it.
#[test]
fn an_active_image_artifacts_image_is_live() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _) = serve(b, d.path());
        hello(b, &mut s);
        let (art, image) = image_artifact(b, d.path());
        let live =
            |s: &Serve<Out>| super::disk::live_ids(b, &s.cfg.root, &s.disk.pins, s.live_held());
        assert!(!live(&s).contains(&image));
        s.handle(
            b,
            Frame::Pins {
                pins: forseti::disk::Pins {
                    active: [art].into(),
                    ..Default::default()
                },
            },
        );
        assert!(live(&s).contains(&image), "{:?}", live(&s));
    })
    .unwrap();
}

/// [D] The `disk` frame at hello carries the disk (free, total, the quota, btrfs's unallocated, which is the figure of the
/// runner folder's own reading), the use per kind and every item; the next is the whole set again (the hub replaces its
/// list; the runner keeps no list of what it sent).
#[test]
fn the_disk_report_carries_classes_and_the_whole_item_set() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).quota_gb = Some(100);
        // the runner folder's file system is the first reading, the image store's comes after it
        let btrfs = |unallocated| forseti::disk::FsReading {
            fstype: "btrfs".into(),
            btrfs: Some(forseti::disk::Btrfs {
                unallocated,
                ..Default::default()
            }),
            ..Default::default()
        };
        saman::lock(&calls).fs = vec![btrfs(7 * GB), btrfs(9 * GB)];
        put(b, d.path(), "artifacts/x", ItemKind::Artifact, 0);
        put(b, d.path(), "outputs/y", ItemKind::Output, 0);
        hello(b, &mut s);
        let report = |frames: Vec<Frame>| {
            frames
                .into_iter()
                .find_map(|f| match f {
                    Frame::Disk(r) => Some(r),
                    _ => None,
                })
                .expect("a disk frame")
        };
        let r = report(out.take());
        assert_eq!((r.free, r.total), (500 * GB, 1000 * GB));
        assert_eq!(r.quota, Some(100 * GB));
        assert_eq!(r.btrfs_unallocated, Some(7 * GB));
        assert_eq!(r.ours, 2 * GB);
        let kinds: Vec<(ItemKind, u32, u64)> = r
            .classes
            .iter()
            .map(|c| (c.kind, c.items, c.evictable_bytes))
            .collect();
        assert_eq!(
            kinds,
            [(ItemKind::Output, 1, GB), (ItemKind::Artifact, 1, GB)]
        );
        let mut ids: Vec<&str> = r.items.iter().map(|i| i.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["artifacts/x", "outputs/y"]);
        // one gone, one new: the next report is the whole set again
        let root = d.path().join("root");
        Register::open(b, &root)
            .unwrap()
            .remove(b, "artifacts/x")
            .unwrap();
        put(b, d.path(), "artifacts/z", ItemKind::Artifact, 0);
        assert!(s.disk_report() == Next::Go);
        let r = report(out.take());
        let mut ids: Vec<&str> = r.items.iter().map(|i| i.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["artifacts/z", "outputs/y"]);
    })
    .unwrap();
}

/// [D] The owner's cap: `runner.conf`'s `[disk] quota_gb`, which the hub's value can lower and never raise.
#[test]
fn the_runner_conf_quota_caps_the_hubs() {
    saman::entry(|b| {
        use forseti::disk::owners_quota;
        let conf = "[features]\nkvm = [\"p\"]\n\n[disk]\nquota_gb = 200\n";
        assert_eq!(super::platform::disk_quota_gb(conf), Some(200));
        assert_eq!(
            super::platform::disk_quota_gb("[features]\nquota_gb = 5\n"),
            None
        );
        assert_eq!(
            super::platform::disk_quota_gb("[disk]\nquota_gb = lots\n"),
            None
        );
        assert_eq!(owners_quota(Some(200), Some(500)), Some(200));
        assert_eq!(owners_quota(Some(200), Some(100)), Some(100));
        assert_eq!(owners_quota(None, Some(100)), Some(100));
        assert_eq!(owners_quota(Some(200), None), Some(200));
        assert_eq!(owners_quota(None, None), None);
        // the runner's own passes keep its cap
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).quota_gb = Some(200);
        let gb = crate::sync::guard::GB;
        let q = s.ctx().disk_policy(b).quota;
        assert!(q.is_some_and(|q| q <= 200 * gb), "{q:?}");
        saman::lock(&calls).quota_gb = Some(1);
        assert_eq!(
            s.ctx().disk_policy(b).quota,
            Some(gb),
            "the owner's cap lowers the policy's"
        );
    })
    .unwrap();
}

/// [D] (C22, the user, 2026-12-12: "quota: Not supported" on btrfs, and the guard acted on a guess) The owner's cap is a
/// number of GB, no line, or a line that is no number. A line that is no number leaves the cap unknown: the policy has
/// no quota (step 2 takes nothing), and a notice says the quota is unknown and why. It is never read as "no quota"
/// in silence, and never as a guess.
#[test]
fn a_quota_line_that_is_no_number_is_unknown_and_says_so() {
    use super::platform::{QuotaReading, disk_quota_reading};
    saman::entry(|b| {
        assert_eq!(
            disk_quota_reading("[disk]\nquota_gb = 200\n"),
            QuotaReading::Gb(200)
        );
        assert_eq!(
            disk_quota_reading("[features]\nkvm = [\"p\"]\n"),
            QuotaReading::Unset
        );
        assert_eq!(
            disk_quota_reading("[features]\nquota_gb = lots\n"),
            QuotaReading::Unset,
            "another table's key is none of its business"
        );
        assert_eq!(
            disk_quota_reading("[disk]\nquota_gb = lots\n"),
            QuotaReading::Unreadable("lots".into())
        );
        assert_eq!(
            disk_quota_reading("[disk]\nquota_gb = -5\n"),
            QuotaReading::Unreadable("-5".into())
        );
        // the policy of a runner whose cap is unknown: no quota, and one notice that names the line
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).quota_unreadable = Some("lots".into());
        let p = s.ctx().disk_policy(b);
        assert_eq!(p.quota, None);
        let n = p
            .notices
            .iter()
            .find(|n| n.key == "disk.quota")
            .unwrap_or_else(|| panic!("no notice for an unknown quota: {:?}", p.notices));
        assert!(
            n.text.contains("unknown") && n.text.contains("lots"),
            "{}",
            n.text
        );
        // a cap that reads fine has no notice
        saman::lock(&calls).quota_unreadable = None;
        saman::lock(&calls).quota_gb = Some(5);
        assert!(
            s.ctx()
                .disk_policy(b)
                .notices
                .iter()
                .all(|n| n.key != "disk.quota")
        );
    })
    .unwrap();
}

/// [D] (Task 9) `runner.conf` sets the slot family's most instances (`[slots] max_slots`, 16 without): it reads the
/// same table subset as the quota, and nothing else counts.
#[test]
fn the_runner_conf_sets_slots() {
    use super::platform::max_slots;
    let conf = "[slots]\nmax_slots = 6\n\n[io]\ndevice_mbps = 450\n";
    assert_eq!(max_slots(conf), 6);
    assert_eq!(max_slots(""), crate::sync::slot::DEFAULT_MAX_SLOTS);
    assert_eq!(
        max_slots("[slots]\nmax_slots = 0\n"),
        crate::sync::slot::DEFAULT_MAX_SLOTS
    );
    assert_eq!(
        max_slots("[disk]\nmax_slots = 6\n"),
        crate::sync::slot::DEFAULT_MAX_SLOTS
    );
}

/// [D] (spec §6.2) A report carries its round, which grows, the runner's profile, and the hash of the policy the runner
/// keeps: none before the hub sent one, the hub's after its `disk-policy`, which the register keeps.
#[test]
fn a_report_names_its_round_and_the_policy_it_keeps() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let report = |frames: Vec<Frame>| {
            frames
                .into_iter()
                .find_map(|f| match f {
                    Frame::Disk(r) => Some(r),
                    _ => None,
                })
                .expect("a disk frame")
        };
        let first = report(out.take());
        assert!(first.round > 0, "{}", first.round);
        assert_eq!(first.role, Some(MachineRole::Dedicated));
        assert_eq!(first.policy_hash, "");
        let policy = forseti::disk::policy::DiskPolicy {
            stop_floor: 33 * GB,
            total: 1000 * GB,
            hash: "feed".into(),
            ..Default::default()
        };
        s.handle(
            b,
            Frame::DiskPolicy {
                hash: "feed".into(),
                policy: Box::new(policy.clone()),
            },
        );
        out.take();
        assert!(s.disk_report() == Next::Go);
        let second = report(out.take());
        assert!(second.round > first.round);
        assert_eq!(second.policy_hash, "feed");
        assert_eq!(
            Register::open(b, &d.path().join("root")).unwrap().policy(),
            Some(policy)
        );
        // a policy whose hash is not its own is not kept
        s.handle(
            b,
            Frame::DiskPolicy {
                hash: "other".into(),
                policy: Box::new(forseti::disk::policy::DiskPolicy {
                    hash: "feed".into(),
                    stop_floor: 1,
                    ..Default::default()
                }),
            },
        );
        assert_eq!(
            Register::open(b, &d.path().join("root"))
                .unwrap()
                .policy()
                .map(|p| p.stop_floor),
            Some(33 * GB)
        );
    })
    .unwrap();
}

/// [D] (spec §6.2) The hub's `reclaim`: the runner plans it from its register and answers `reclaimed` with the plan; a
/// dry one removes nothing, a real one carries it out as the order's pass.
#[test]
fn a_reclaim_is_planned_by_the_runner_and_answered() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        // a kind with a max-age (recordings: 30 days), unused since the epoch
        put(b, d.path(), "recordings/a", ItemKind::Recording, 1);
        let plan_of = |frames: Vec<Frame>| {
            frames
                .into_iter()
                .find_map(|f| match f {
                    Frame::Reclaimed { order, plan } => Some((order, plan)),
                    _ => None,
                })
                .expect("a reclaimed frame")
        };
        s.handle(
            b,
            Frame::Reclaim {
                order: 3,
                dry_run: true,
            },
        );
        let (order, plan) = plan_of(out.take());
        assert_eq!(order, 3);
        assert_eq!(
            plan.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["recordings/a"]
        );
        assert!(
            Register::open(b, &d.path().join("root"))
                .unwrap()
                .get("recordings/a")
                .is_some()
        );
        s.handle(
            b,
            Frame::Reclaim {
                order: 4,
                dry_run: false,
            },
        );
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Evicted { order: Some(4), .. })),
            "{frames:?}"
        );
        let (order, plan) = plan_of(frames);
        assert_eq!((order, plan.len()), (4, 1));
    })
    .unwrap();
}

/// [D] The hub's order: each item re-checked before it goes; a live attempt's folder and an item the register doesn't
/// hold are kept, and the answer names the order and every refusal.
#[test]
fn an_order_from_the_hub_is_rechecked_and_answered() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        offer(b, &mut s);
        out.take();
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 0);
        s.handle(
            b,
            Frame::Evict {
                order: 7,
                ids: vec!["artifacts/a".into(), "jobs/j1.1".into(), "nope".into()],
                why: "reclaim".into(),
            },
        );
        let frames = out.take();
        let Some(Frame::Evicted { order, done }) =
            frames.iter().find(|f| matches!(f, Frame::Evicted { .. }))
        else {
            panic!("no answer: {frames:?}");
        };
        assert_eq!(*order, Some(7));
        let got: Vec<(&str, Option<&str>)> = done
            .iter()
            .map(|e| (e.id.as_str(), e.refused.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("artifacts/a", None),
                ("jobs/j1.1", Some("in use")),
                ("nope", Some("not in the disk register")),
            ]
        );
        assert!(done.iter().all(|e| e.why == Why::Ordered("reclaim".into())));
        let root = d.path().join("root");
        assert!(!eitri::fs::present(b, root.join("artifacts/a")));
        assert!(eitri::fs::present(b, attempts::dir(&root, "j1", 1)));
    })
    .unwrap();
}

/// [D] pure (runner disk spec §7): the setting `disk.share-copy-cap` moves the most bytes that a build copies where files are
/// neither cloned nor overlaid; the built-in is 2 GiB.
#[test]
fn a_setting_moves_the_copy_cap() {
    use forseti::disk::policy::{RawPolicy, Size, resolve};
    const GB: u64 = 1_000_000_000;
    let cap = |raw: &RawPolicy| {
        let role = forseti::MachineRole::Dedicated;
        resolve(1000 * GB, role, raw, Default::default())
            .0
            .share_copy_cap
    };
    assert_eq!(cap(&RawPolicy::default()), 2 << 30);
    let set = RawPolicy {
        share_copy_cap: Some(Size::Bytes(GB)),
        ..RawPolicy::default()
    };
    assert_eq!(cap(&set), GB);
}

/// [D] A guard pass registers what slots left under `slots-target/` as idle build dirs and removes them: build output
/// is a stage's declared outputs now, never a slot's folder.
#[test]
fn a_guard_pass_removes_a_legacy_slot_target() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        eitri::fs::create_dir_all(b, root.join("slots-target/abc-0")).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&root.join("slots-target/abc-0/f")),
            "built".as_bytes(),
        )
        .unwrap();
        s.guard_pass_now();
        assert!(!eitri::fs::present(b, root.join("slots-target/abc-0")));
    })
    .unwrap();
}

/// [D] `runner.conf` names the storage: `ephemeral = true` (an instance store or a hosted runner's work disk) and
/// `hosted = true` under `[disk]`; neither by default, and another table counts for nothing.
#[test]
fn the_runner_conf_sets_the_storage_kind() {
    use super::platform::{Storage, storage};
    assert_eq!(storage(""), Storage::default());
    assert_eq!(
        storage("[disk]\nephemeral = true\n"),
        Storage {
            ephemeral: true,
            hosted: false
        }
    );
    assert_eq!(
        storage("[disk]\nquota_gb = 50\nhosted = true\nephemeral = true\n"),
        Storage {
            ephemeral: true,
            hosted: true
        }
    );
    assert_eq!(storage("[disk]\nephemeral = false\n"), Storage::default());
    assert_eq!(storage("[slots]\nephemeral = true\n"), Storage::default());
}

/// [D] (placement spec, decision 2): `build-net = "off"` under `[features]` of `runner.conf` keeps image builds here off
/// the network: the grant the hub sends for every project (`*`, a `mine` runner's) and one for the project are both
/// dropped; another value or another table counts for nothing.
#[test]
fn build_net_off_in_runner_conf_drops_the_grant() {
    use super::platform::build_net_off;
    use jord::linux::podman::{Feature, allowed_for};
    let off = "[features]\nkvm = [\"a\"]\nbuild-net = \"off\"\n";
    assert!(build_net_off(off));
    for on in [
        "",
        "[features]\nbuild-net = \"on\"\n",
        "[disk]\nbuild-net = \"off\"\n",
    ] {
        assert!(!build_net_off(on), "{on:?}");
    }
    let rows = vec![
        ("*".to_string(), Feature::BuildNet),
        ("p".to_string(), Feature::BuildNet),
        ("p".to_string(), Feature::Render),
    ];
    assert_eq!(
        allowed_for("p", &rows, &[], false, false),
        vec![Feature::BuildNet, Feature::Render]
    );
    assert_eq!(
        allowed_for("p", &rows, &[], true, false),
        vec![Feature::Render]
    );
}

/// [D] The `disk` frame carries every filesystem the adapters read and the storage kind.
#[test]
fn the_disk_report_carries_the_filesystems_and_the_storage_kind() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).fs = vec![forseti::disk::FsReading {
            mount: "/srv".into(),
            fstype: "xfs".into(),
            free: 5 * GB,
            total: 9 * GB,
            adapter: true,
            ..Default::default()
        }];
        saman::lock(&calls).storage = super::platform::Storage {
            ephemeral: true,
            hosted: true,
        };
        hello(b, &mut s);
        let r = out
            .take()
            .into_iter()
            .find_map(|f| match f {
                Frame::Disk(r) => Some(r),
                _ => None,
            })
            .expect("a disk frame");
        assert_eq!(r.fs.len(), 1);
        assert_eq!(r.btrfs_unallocated, None, "no btrfs, no figure");
        assert_eq!(
            (r.fs[0].mount.as_str(), r.fs[0].fstype.as_str()),
            ("/srv", "xfs")
        );
        assert!(r.ephemeral && r.hosted);
    })
    .unwrap();
}

/// How the last `hello-ok` among FRAMES lists attempt j1.1.
fn listed_j1(frames: &[Frame]) -> Option<AttemptState> {
    frames.iter().rev().find_map(|f| match f {
        Frame::HelloOk { attempts, .. } => attempts.iter().find(|a| a.r == jr()).map(|a| a.state),
        _ => None,
    })
}

/// [D] (the health-check fault, 2026-12-08: a second `hello` before the launch ended the canary as lost) An attempt this
/// `serve` admitted and holds, not launched yet, is running in the list a second `hello` gets.
#[test]
fn an_admitted_attempt_is_alive_at_a_second_hello() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        offer(b, &mut s);
        assert!(
            matches!(out.take().last(), Some(Frame::Admit { .. })),
            "admitted"
        );
        hello(b, &mut s);
        assert_eq!(listed_j1(&out.take()), Some(AttemptState::Running));
    })
    .unwrap();
}

/// [D] (the same fault) A `serve` started again before the launch holds no such attempt: it can never launch, so it is
/// lost in the new `serve`'s list.
#[test]
fn an_admitted_attempt_is_lost_after_a_serve_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        {
            let (mut s, out, _, _) = serve(b, d.path());
            hello(b, &mut s);
            offer(b, &mut s);
            out.take();
        }
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        assert_eq!(listed_j1(&out.take()), Some(AttemptState::Lost));
    })
    .unwrap();
}

/// [D] (ipf10: does the build follow the jobserver?) A job that takes part in the jobserver returns, in its result, the
/// parallelism it had: the tokens the pool held at each look (a change only), the most `rustc` processes its cgroup ran at
/// a look, and the `{jobs}` it was sized with, so a proof shows whether cargo followed the pool or `-j` overrode it.
#[test]
fn a_job_in_the_jobserver_returns_its_parallelism_in_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut spec = super::tests_spec();
        spec.derived.jobserver = true;
        offer_and_start(b, &mut s, &out, &spec);
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        // a running attempt has no result yet
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        out.take();
        // the build runs 3 compilers at one look and 5 at the next
        for n in [3, 5, 2] {
            saman::lock(&calls).rustc = n;
            s.ready(b);
        }
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            br#"{"verdict":"Pass"}"#,
        )
        .unwrap();
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        s.cleanup(b);
        let result = out
            .take()
            .into_iter()
            .find_map(|f| match f {
                Frame::Finished { result, .. } => Some(result),
                _ => None,
            })
            .expect("a finished frame");
        let par = &result["parallel"];
        assert_eq!(par["peak_rustc"], 5, "{result}");
        assert!(par["samples"].as_u64().unwrap_or(0) >= 3, "{par}");
        let tokens = par["tokens"].as_array().expect("the tokens over time");
        assert!(!tokens.is_empty(), "{par}");
        assert!(tokens[0][1].as_u64().unwrap_or(0) >= 1, "{par}");
        assert!(par.get("jobs").is_some(), "{par}");
    })
    .unwrap();
}

/// A serve with attempt j1.1 admitted, started and running (its unit up, no result yet), its output taken.
fn running_j1(b: &saman::Blocking, d: &Path) -> Started {
    let (mut s, out, calls, up) = serve(b, d);
    hello(b, &mut s);
    offer(b, &mut s);
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    // the fake's job-exec wrote its result at launch; a running attempt has none yet
    eitri::fs::remove_file(b, attempts::dir(&d.join("root"), "j1", 1).join(RESULT)).unwrap();
    out.take();
    (s, out, calls, up)
}

/// [D] (proof 9: a flood of resent logs after a redial was the link loss) An attempt's log is sent only while what was
/// sent past the hub's ack is under the credit window; a ping and a `ready` pass meanwhile at once, and the hub's `logged`
/// frame opens the window by the bytes it acknowledges.
#[test]
fn the_credit_window_stops_log_frames_while_pings_and_events_pass() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = running_j1(b, d.path());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(attempts::LOG)),
            &vec![b'x'; 6 << 20],
        )
        .unwrap();
        s.handle(
            b,
            Frame::Attach {
                r: jr(),
                log_offset: 0,
            },
        );
        let logged = |frames: &[Frame]| -> u64 {
            frames
                .iter()
                .map(|f| match f {
                    Frame::Log { bytes, .. } => bytes.len() as u64,
                    _ => 0,
                })
                .sum()
        };
        let mut sent = 0;
        for _ in 0..40 {
            s.pump(b, false);
            sent += logged(&out.take());
        }
        assert_eq!(
            sent,
            outbox::CREDIT_WINDOW,
            "the window ends the log until the hub acknowledges"
        );
        // a ping and a look pass while the log waits (the memory moved, so the look has a `state` to say)
        saman::lock(&calls).psi_trigger = true;
        saman::lock(&calls).used_mib = Some(500);
        s.handle(b, Frame::Ping { at: 1, ms: 1000 });
        s.ready(b);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Pong { .. })),
            "{frames:?}"
        );
        assert!(
            frames.iter().any(|f| matches!(f, Frame::State { .. })),
            "{frames:?}"
        );
        s.handle(
            b,
            Frame::Logged {
                r: jr(),
                upto: 1 << 20,
            },
        );
        for _ in 0..40 {
            s.pump(b, false);
            sent += logged(&out.take());
        }
        assert_eq!(
            sent,
            outbox::CREDIT_WINDOW + (1 << 20),
            "the ack opens the window by what it acknowledges"
        );
    })
    .unwrap();
}

/// The disk reports among FRAMES.
fn reports(frames: Vec<Frame>) -> Vec<forseti::disk::DiskReport> {
    frames
        .into_iter()
        .filter_map(|f| match f {
            Frame::Disk(r) => Some(*r),
            _ => None,
        })
        .collect()
}

/// [D] (spec §6.3) A job's end reads the new sizes and the hub hears them, also when a class is over its budget and the
/// pass that starts for it may remove nothing: the pass ends with a report too.
#[test]
fn a_pass_that_frees_nothing_still_reports_the_disk() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let mut policy = forseti::disk::policy::builtin(1000 * GB, MachineRole::Dedicated);
        policy.stop_floor = 1;
        policy.clean_below = 1;
        policy.quota = None;
        policy.hash = "feed".into();
        // a budget of 1000 bytes: any job folder is over it
        policy.kinds.get_mut(&ItemKind::JobFolder).unwrap().share = 1e-9;
        s.handle(
            b,
            Frame::DiskPolicy {
                hash: "feed".into(),
                policy: Box::new(policy),
            },
        );
        // the folder is in use: no pass may remove it
        s.handle(
            b,
            Frame::Pins {
                pins: forseti::disk::Pins {
                    active: ["jobs/x.1".to_string()].into(),
                    ..Default::default()
                },
            },
        );
        put_of(b, d.path(), "jobs/x.1", ItemKind::JobFolder, 0, 0);
        out.take();
        assert!(s.disk_event() == Next::Go);
        let sent = reports(out.take());
        assert_eq!(sent.len(), 1, "a job's end reports once");
        let last = sent.last().expect("a disk frame");
        assert!(
            last.items.iter().any(|i| i.id == "jobs/x.1" && i.bytes > 0),
            "{:?}",
            last.items
        );
        // a pass that starts all the same and plans nothing ends with a report too
        assert!(s.guard_pass_now() == Next::Go);
        assert_eq!(reports(out.take()).len(), 1, "the end of a pass");
        assert!(
            eitri::fs::is_dir(b, d.path().join("root/jobs/x.1")),
            "nothing went"
        );
    })
    .unwrap();
}

/// [D] A job folder's size is read again when its scratch goes: it was read at the job's end, with the scratch there,
/// and the hub hears the size that stays.
#[test]
fn a_job_folder_is_sized_again_when_its_scratch_goes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let folder = d.path().join("root/jobs/y.1");
        put_of(b, d.path(), "jobs/y.1", ItemKind::JobFolder, 0, 0);
        eitri::fs::create_dir_all(b, folder.join("tmp")).unwrap();
        let big = vec![7u8; 4 << 20];
        eitri::replace_file(b, &folder.join("tmp/big"), &big).unwrap();
        assert!(s.disk_event() == Next::Go);
        let size = |sent: Vec<forseti::disk::DiskReport>| {
            sent.last()
                .and_then(|r| r.items.iter().find(|i| i.id == "jobs/y.1"))
                .map(|i| i.bytes)
        };
        let before = size(reports(out.take())).expect("the folder is reported");
        assert!(before >= 4 << 20, "{before}");
        s.scratch_owed.insert(folder, vec!["tmp".into()]);
        assert!(s.remove_gone() == Next::Go);
        let after = size(reports(out.take())).expect("the folder is reported again");
        assert!(after < 1 << 20, "{after}");
    })
    .unwrap();
}

/// [D] What no job's event takes is taken at `serve`'s start: an old runner bundle and a build folder from before the
/// output pool.
#[test]
fn a_start_takes_what_no_event_of_a_job_does() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let legacy = d.path().join("root/slots-target/from-before");
        eitri::fs::create_dir_all(b, &legacy).unwrap();
        eitri::replace_file(b, &legacy.join("f"), b"bytes").unwrap();
        // the running bundle and two older ones: the newest older one stays
        s.bundle = "v3".into();
        let bundle = |name: &str| d.path().join("root/bin").join(name);
        for (name, mtime) in [("v1", Some(1)), ("v2", Some(2)), ("v3", None)] {
            eitri::fs::create_dir_all(b, bundle(name)).unwrap();
            eitri::replace_file(b, &bundle(name).join("sleipnir"), b"bytes").unwrap();
            let Some(secs) = mtime else { continue };
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            let dir = eitri::fs::open(b, bundle(name)).unwrap();
            dir.set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        }
        hello(b, &mut s);
        assert!(!eitri::fs::present(b, bundle("v1")), "the old bundle goes");
        assert!(eitri::fs::present(b, bundle("v2")), "the one before stays");
        assert!(!eitri::fs::present(b, &legacy), "the start's pass");
        assert!(!reports(out.take()).is_empty());
    })
    .unwrap();
}

/// [D] A new telemetry day takes the days past `max-age`, also while a job runs.
#[test]
fn a_new_telemetry_day_takes_the_old_days() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        offer(b, &mut s);
        assert!(!s.live.is_empty(), "a job runs: {:?}", out.take());
        let old = d.path().join("root/telemetry/2020-01-01.bin");
        eitri::fs::create_dir_all(b, old.parent().unwrap()).unwrap();
        eitri::replace_file(b, &old, b"records").unwrap();
        assert!(s.telemetry_day() == Next::Go);
        assert!(!eitri::fs::present(b, &old), "the old day is gone");
    })
    .unwrap();
}

/// [D] A disk event that reads while an upkeep pass starts is not lost: that pass does not enforce the quota.
#[test]
fn a_disk_event_that_meets_an_upkeep_pass_runs_again_after_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        put_of(b, d.path(), "artifacts/a", ItemKind::Artifact, 0, 4 << 30);
        put_of(b, d.path(), "artifacts/b", ItemKind::Artifact, 1, 4 << 30);
        let (mut s, out, calls, _) = serve(b, d.path());
        {
            let mut calls = saman::lock(&calls);
            (calls.quota_gb, calls.disk_used) = (Some(5), Some(7 << 30));
        }
        hello(b, &mut s);
        out.take();
        s.calls.defer();
        let pending = |s: &Serve<Out>, label: &str| {
            s.calls
                .pending()
                .into_iter()
                .find_map(|(id, l, _)| (l == label).then_some(id))
        };
        assert!(s.disk_event() == Next::Go);
        assert!(s.telemetry_day() == Next::Go);
        let run = |s: &mut Serve<Out>, label: &str| {
            let id = pending(s, label).expect("the call");
            let (_, work) = s.calls.take_deferred(id, true).unwrap();
            let done = work(b);
            assert!(s.call_done(b, id, Ok(done)) == Next::Go);
        };
        run(&mut s, "disk-event");
        run(&mut s, "guard");
        assert!(
            pending(&s, "disk-event").is_some(),
            "the quota's event runs"
        );
    })
    .unwrap();
}

/// [D] A disk event that the guard's class refuses is not lost: the end of the guard's next call serves it.
#[test]
fn a_refused_disk_event_is_served_by_the_guards_next_turn() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        s.calls.defer();
        let pending = |s: &Serve<Out>, label: &str| {
            s.calls
                .pending()
                .into_iter()
                .find_map(|(id, l, _)| (l == label).then_some(id))
        };
        assert!(s.disk_event() == Next::Go);
        let refused = pending(&s, "disk-event").expect("the event's call");
        drop(s.calls.take_deferred(refused, false).unwrap());
        let full = villa::Error::refused("the class is full");
        assert!(s.call_done(b, refused, Err(full)) == Next::Go);
        assert_eq!(pending(&s, "disk-event"), None, "no spin while it is full");
        assert!(s.guard_timer() == Next::Go);
        let timer = pending(&s, "guard-timer").expect("the check's call");
        let (_, work) = s.calls.take_deferred(timer, true).unwrap();
        let done = work(b);
        assert!(s.call_done(b, timer, Ok(done)) == Next::Go);
        assert!(pending(&s, "disk-event").is_some(), "the owed event runs");
    })
    .unwrap();
}
