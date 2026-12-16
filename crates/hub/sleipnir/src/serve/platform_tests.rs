//! `serve` against a fake [`Platform`]: the protocol loop reaches the machine only through it (the platform split,
//! `docs/develop/sleipnir.md`, "Platforms").

use super::platform::fake::{Calls, Fake, Shared, Up};
use super::*;
use crate::linux::result::RESULT;
use crate::proto::FrameReader;
use crate::sync::guard::{GB, Why};
use crate::sync::register::Register;
use forseti::disk::{DiskItem, ItemKind};
use forseti::safety::Level;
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
    serve_with(b, d, Profile::Dedicated, Shared::default())
}

/// [`serve`] as PROFILE, with the fake's memory-pressure level shared with the test.
fn serve_with(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_reserving(b, d, profile, pressure, None)
}

/// [`serve_with`], with `--reserve-mib`.
fn serve_reserving(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_full(b, d, profile, pressure, reserve_mib, None)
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
        Profile::Dedicated,
        Shared::default(),
        None,
        Some(island),
    )
}

/// [`serve_reserving`], with `--island`.
fn serve_full(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    serve_up(b, d, profile, pressure, reserve_mib, island, Up::default())
}

/// [`serve_full`] over the attempt units UP says are running: a `serve` started again beside what an earlier one left.
fn serve_up(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> (Serve<Out>, Out, Shared<Calls>, Up) {
    try_serve_up(b, d, profile, pressure, reserve_mib, island, up).unwrap()
}

/// The file whose presence in a test's folder makes the fake commit builds for real ([`start_on`]).
const COMMITS: &str = "fake-commits";

/// A started `serve`, its output, the fake platform's calls and the fake's state.
type Started = (Serve<Out>, Out, Shared<Calls>, Up);

/// [`serve_up`], as the `Result` of starting.
fn try_serve_up(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> villa::Result<Started> {
    let island = island.map(str::to_string);
    let tweak = move |c: &mut Config| {
        c.reserve_mib = reserve_mib;
        c.island = island;
    };
    try_serve_as(b, d, profile, pressure, up, tweak)
}

/// A `serve` as PROFILE over the units UP, with TWEAK applied to the config before it starts (its reserve and island,
/// a light runner, its binary, its scheduler).
fn try_serve_as(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    up: Up,
    tweak: impl FnOnce(&mut Config),
) -> villa::Result<Started> {
    let out = Out::default();
    let (s, calls) = start_on(b, d, profile, pressure, up.clone(), tweak, out.clone())?;
    Ok((s, out, calls, up))
}

/// A `serve` as PROFILE on the fake (its pressure level and its units UP shared with the test), with TWEAK applied to
/// the config, writing to OUT.
fn start_on<W: Write>(
    b: &saman::Blocking,
    d: &Path,
    profile: Profile,
    pressure: Shared<Option<Level>>,
    up: Up,
    tweak: impl FnOnce(&mut Config),
    out: W,
) -> villa::Result<(Serve<W>, Shared<Calls>)> {
    let calls = Shared::<Calls>::default();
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
    let mut cfg = Config {
        root: d.join("root"),
        prefix: "t".into(),
        hub_id: "hubA".into(),
        profile,
        name: "fake".into(),
        watchdog: None,
        allow: Default::default(),
        reserve_mib: None,
        io_pct: None,
        island: None,
        features: vec![],
        exe: None,
        scheduler: None,
        light: false,
    };
    tweak(&mut cfg);
    let s = Serve::with_platform(b, cfg, out, Box::new(fake))?;
    Ok((s, calls))
}

/// [D] (serve frame loop design: a `ready` may be one read old) a `ready` says when the machine was read for it, on the
/// runner's clock.
#[test]
fn a_ready_says_when_its_values_were_read() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let before = now_ms();
        assert!(s.ready(b) == Next::Go);
        let after = now_ms();
        let sampled_ms = wire::ready_sampled(&out.take()).expect("no ready");
        assert!(
            (before..=after).contains(&sampled_ms),
            "{before} <= {sampled_ms} <= {after}"
        );
    })
    .unwrap();
}

mod backlog;
mod cleanup_pass;
mod copies;
mod disk_owners;
mod disk_pass;
mod idle;
mod net_watch;
mod offers;
mod parallel_record;
mod pool_sizing;
mod psi;
mod ready;
mod record;
mod returned;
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
/// reads nothing, pongs are queued and the loop goes on; a full queue ends the link at once (a fault, never a wait);
/// once the hub reads, what was queued goes out in order.
#[test]
fn a_pong_is_queued_while_the_pipe_is_full() {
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
            Profile::Dedicated,
            Shared::default(),
            Up::default(),
            |_| {},
            outbox,
        )
        .unwrap();
        let ping = |at| Frame::Ping { at, ms: at * 1000 };
        // the writer takes the first pong and waits on the link
        assert!(s.handle(b, ping(1)) == Next::Go);
        saman::recv(b, &entered).unwrap();
        // two more fill the queue: the loop answers them and goes on
        assert!(s.handle(b, ping(2)) == Next::Go, "a pong is queued");
        assert!(s.handle(b, ping(3)) == Next::Go, "a pong is queued");
        // the queue is full: the link ends now, rather than the loop waiting for it
        assert!(
            s.handle(b, ping(4)) == Next::Stop,
            "a full queue is a link fault"
        );
        drop(open);
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let mut pongs = vec![];
        while let Some(f) = r.read().unwrap() {
            if let Frame::Pong { at, .. } = f {
                pongs.push(at);
            }
        }
        assert_eq!(pongs, vec![1, 2, 3], "what was queued went out, in order");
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
            Profile::Dedicated,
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
                Profile::Dedicated,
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
        nonce: crate::proto::Nonce([1; 16]),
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
            probe: false,
            follow: Default::default(),
            expected: None,
            bundle: String::new(),
            unit: None,
            record: forseti::attempt::Attempt::restored("j", 1, 0, 0, None),
            input_key: String::new(),
            slot: None,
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

/// [D] (proof 10e) a running probe holds its ceiling until its job-exec tells a peak; then its reservation is the peak
/// times the margin (never under the peak, never over the ceiling). A job that is no probe holds its grant whatever its
/// peak. A restart reads the same file, so the reservation comes back.
#[test]
fn a_running_probes_reservation_follows_the_peak_its_job_exec_told() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let meta = |probe: bool| attempts::Meta {
            hub_id: "hubA".into(),
            r: jr(),
            spec: tests_spec(),
            priority: forseti::Priority::P3,
            grant: forseti::Grant {
                cores: 1,
                mem_cap_mib: 22_528,
                reserve_mib: 22_528,
            },
            jobs: 1,
            probe,
            follow: forseti::sizing::ProbeFollow {
                margin: 2.0,
                floor_mib: 2048,
            },
            expected: None,
            bundle: String::new(),
            unit: None,
            record: forseti::attempt::Attempt::restored("j", 1, 0, 0, Some(5)),
            input_key: String::new(),
            slot: None,
        };
        let dir = attempts::dir(&root, "j1", 1);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        let reserve = |m: &attempts::Meta| {
            work::running_of(
                std::slice::from_ref(m),
                |_| Some(0),
                |m| work::peak_told(b, &root, m),
            )[0]
            .reserve_mib
        };
        assert_eq!(reserve(&meta(true)), 22_528, "no peak told: the ceiling");
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(crate::linux::jobexec::MEM_PEAK)),
            b"4000",
        )
        .unwrap();
        assert_eq!(
            reserve(&meta(true)),
            8000,
            "the peak 4000 at the hub's margin 2.0, not the runner's own 1.25"
        );
        assert_eq!(reserve(&meta(false)), 22_528, "no probe: its grant");
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(crate::linux::jobexec::MEM_PEAK)),
            b"30000",
        )
        .unwrap();
        assert_eq!(reserve(&meta(true)), 30_000, "never under the peak it told");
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
/// reserve leave no room for jobs; a workstation's `--reserve-mib` is the reserve the budget takes.
#[test]
fn the_available_memory_and_the_set_reserve_reach_the_hub() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve_reserving(
            b,
            d.path(),
            Profile::Workstation,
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
        // the read at the hello says the room
        let hello_frames = out.take();
        assert_eq!(
            wire::room_free(&hello_frames),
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
        assert!(s.ready(b) == Next::Go);
        let frames = out.take();
        let Some(Frame::Ready {
            mem_available_mib, ..
        }) = frames.first()
        else {
            panic!("no ready: {frames:?}");
        };
        assert_eq!(*mem_available_mib, 16_384);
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
        try_serve_as(b, d, Profile::Workstation, Shared::default(), up, tweak).unwrap();
    (s, out)
}

/// A heavy job's offer, as the hub's `offer` frame.
fn heavy_offer() -> Frame {
    let mut spec = super::tests_spec();
    spec.weight = forseti::Weight::Heavy;
    Frame::Offer {
        r: jr(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
        sizing: None,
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
        let free = wire::room_free(&out.take());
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
/// heavy offer in, and the battery switch and the per-job ceiling reach its limits; another runner ignores them.
#[test]
fn rules_change_a_light_serves_admission_and_no_others() {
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
                    max_job_mib: Some(8192),
                }
            ) == Next::Go
        );
        assert_eq!(
            (
                s.limits.no_jobs_on_battery,
                s.limits.max_job_mib,
                s.limits.light_only
            ),
            (false, Some(8192), true)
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
                    max_job_mib: None,
                }
            ) == Next::Go
        );
        assert_eq!(
            (s.limits.no_jobs_on_battery, s.limits.max_job_mib),
            (true, None)
        );

        let other = tempfile::tempdir().unwrap();
        let (mut s, _) = serve_tweaked(b, other.path(), |_| {});
        hello(b, &mut s);
        let before = s.limits;
        s.handle(
            b,
            Frame::Rules {
                battery_ok: true,
                heavy_until: Some(now_s() + 3600),
                max_job_mib: Some(8192),
            },
        );
        assert_eq!(s.limits, before);
    })
    .unwrap();
}

/// [D] The hub's own machine runs two schedulers on one disk, the in-place jobs' and this `serve`'s: a named one keeps its
/// own reservations apart from the default's; the binary it runs from (the installed bundle, not the hub) names its bundle.
#[test]
fn a_serve_with_its_own_scheduler_and_binary_keeps_them() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("root/bin/b1/sleipnir");
        let (s, _) = serve_tweaked(b, d.path(), |c| {
            c.scheduler = Some("drgnx-hub-runner".into());
            c.exe = Some(exe.clone());
        });
        assert_eq!(s.scheduler, "drgnx-hub-runner");
        assert_ne!(s.scheduler, "drgnx-hub");
        assert_eq!(s.bundle, "b1");
        let plain = tempfile::tempdir().unwrap();
        let (s, _) = serve_tweaked(b, plain.path(), |_| {});
        assert_eq!(s.scheduler, "drgnx-hubA");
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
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
                image: Some("img".into()),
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
        assert_eq!(saman::lock(&calls).killed, vec!["j1".to_string()]);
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
    s.handle(
        b,
        Frame::Offer {
            r: jr(),
            spec: Box::new(spec.clone()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
            sizing: None,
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
            image: Some("img".into()),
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

/// [D] (the proof run of 2026-12-13: nothing said which folder a cold build got) An attempt's outputs are lent, the
/// runner keeps what it did in the attempt's folder (`lend.json`), and its result returns it as `lend`: each folder, warm or
/// cold, and the rule that chose it.
#[test]
fn an_attempt_records_the_folders_it_was_lent_and_returns_them_in_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        offer_and_start(b, &mut s, &out, &spec_with_target());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let kept = eitri::read_string(
            b,
            std::path::Path::new(&dir.join(crate::sync::outputs::LEND_FILE)),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let fact: crate::sync::outputs::Lend = serde_json::from_str(&kept).unwrap();
        let crate::sync::outputs::Lend::Lent { folders } = fact else {
            panic!("a pooled stage is lent a folder: {kept}");
        };
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].folder, "o1");
        assert!(!folders[0].warm, "the first folder is new");
        assert_eq!(folders[0].pick, crate::sync::outputs::Pick::New);
        let lend = ended_lend(b, &mut s, &out, &up, &dir);
        assert_eq!(lend["outcome"], "lent", "{lend}");
        assert_eq!(lend["folders"][0]["folder"], "o1");
    })
    .unwrap();
}

/// [D] An attempt that finds every folder held at its start (another job took the last one after its offer) builds in
/// folders of its own, and its result says so with the typed reason, not only the runner's log.
#[test]
fn a_busy_pool_at_the_start_is_a_private_outputs_fact_in_the_result() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        let root = d.path().join("root");
        let mut reg = crate::sync::register::Register::open(b, &root).unwrap();
        let mut one = reg.policy_or_builtin(1000 * GB, forseti::Profile::Dedicated);
        one.max_folders = 1;
        reg.set_policy(b, &one).unwrap();
        drop(reg);
        let spec = spec_with_target();
        let decl = spec.derived.outputs[0].clone();
        hello(b, &mut s);
        out.take();
        // admitted: the folder is free at the offer ...
        let mut pool = Pool::open(b, &root, 1, 80 * GB).unwrap();
        let first = pool
            .borrow(b, &key_of(&spec, &decl, &[]), &decl, d.path(), "w", &[])
            .unwrap();
        drop(first);
        s.handle(
            b,
            Frame::Offer {
                r: jr(),
                spec: Box::new(spec.clone()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            },
        );
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        // ... and taken by another job before the start
        // (another job of the same stage: a stage holds at most `max-folders` folders, and takes no other stage's)
        let held = pool
            .borrow_all(
                b,
                &[(key_of(&spec, &decl, &[]), decl.clone())],
                d.path(),
                ("w2", &spec.name, ""),
                &[],
            )
            .unwrap();
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let dir = attempts::dir(&root, "j1", 1);
        let lend = ended_lend(b, &mut s, &out, &up, &dir);
        assert_eq!(
            lend,
            serde_json::json!({"outcome": "private", "reason": "busy"})
        );
        drop(held);
    })
    .unwrap();
}

/// [D] (the proof run of 2026-12-13: the guard took the warm gate folder under the quota) The guard's plan names the rule
/// that chose each pool folder (`Why::Folder`), and the newest folder of each stage is a queued pin of the plan.
#[test]
fn a_planned_pool_folder_names_its_rule_and_each_stages_newest_is_pinned() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let spec = spec_with_target();
        let decl = spec.derived.outputs[0].clone();
        let k = key_of(&spec, &decl, &[]);
        let mut pool = Pool::open(b, &root, 4, 80 * GB).unwrap();
        let tree: Vec<(String, String)> = vec![];
        let mut lend = |stage: &str| {
            let l = pool
                .borrow_all(
                    b,
                    &[(k.clone(), decl.clone())],
                    d.path(),
                    ("w", stage, ""),
                    &tree,
                )
                .unwrap()
                .remove(0);
            eitri::replace_file(b, std::path::Path::new(&l.path.join("f")), b"built").unwrap();
            l
        };
        let (old, new) = (lend("build"), lend("build"));
        let (old_id, new_id) = (old.id.clone(), new.id.clone());
        pool.release(b, old, "w", &tree).unwrap();
        pool.release(b, new, "w", &tree).unwrap();
        use forseti::disk::plan::{Evict, Why as PlanWhy};
        let mut plan = vec![
            Evict {
                id: old_id.clone(),
                step: 2,
                why: PlanWhy::Quota,
                score: None,
                rule: "disk.quota".into(),
            },
            Evict {
                id: "image:abc".into(),
                step: 2,
                why: PlanWhy::Quota,
                score: None,
                rule: "disk.quota".into(),
            },
        ];
        super::disk::name_folder_rules(b, &root, &mut plan);
        assert_eq!(
            plan[0].why,
            PlanWhy::Folder(
                forseti::disk::FolderRule::NotNewest,
                Box::new(PlanWhy::Quota)
            )
        );
        assert_eq!(plan[1].why, PlanWhy::Quota, "no pool folder: as it was");
        let reg = crate::sync::register::Register::open(b, &root).unwrap();
        let items = reg.items();
        // a job of no toolchain (a host stage) has none to be dead
        let kept = crate::sync::outputs::best_per_stage(
            b,
            &root,
            items.iter().map(|i| i.id.as_str()),
            &BTreeSet::new(),
        );
        assert_eq!(kept, BTreeSet::from([new_id]), "only the stage's newest");
        assert!(!kept.contains(&old_id));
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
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
            Profile::Dedicated,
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
        assert_eq!(saman::lock(&calls2).killed, vec!["j1".to_string()]);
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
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
        Frame::Offer {
            r: jr(),
            spec: Box::new(super::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
            sizing: None,
        },
    );
    out.take();
    if let Some(argv) = argv {
        s.handle(b, Frame::UnitsAsk { r: jr(), argv });
    }
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some("img".into()),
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
        argv: Some(vec!["only".into(), "a".into()]),
        skip: false,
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
        saman::lock(&calls).units = Some(String::new());
        offered_with_units(b, &mut s, &out, Some(vec!["list".into()]));
        out.take();
        s.handle(
            b,
            Frame::UnitsPlan {
                r: jr(),
                argv: None,
                skip: true,
            },
        );
        assert!(saman::lock(&calls).launched.is_empty());
        let result = crate::linux::result::ResultJson::read(
            b,
            &attempts::dir(&d.path().join("root"), "j1", 1),
        )
        .unwrap();
        assert_eq!(result.verdict, Verdict::Pass);
    })
    .unwrap();
}

/// [D] A listing that fails says so (`err`), and a plan of none runs the job as it is; an attempt with no units
/// command starts at once; an empty command is answered with empty text and no platform call.
#[test]
fn a_failed_listing_or_no_plan_runs_the_job_whole() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        offered_with_units(b, &mut s, &out, Some(vec!["list".into()]));
        let frames = out.take();
        assert!(
            matches!(frames.as_slice(), [Frame::Units { err: Some(_), .. }]),
            "{frames:?}"
        );
        s.handle(
            b,
            Frame::UnitsPlan {
                r: jr(),
                argv: None,
                skip: false,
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

/// [D] The hello runs a cleanup pass after it took the running attempts on (next to the reservation sweep): a runner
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

fn offer(b: &saman::Blocking, s: &mut Serve<Out>) {
    s.handle(
        b,
        Frame::Offer {
            r: jr(),
            spec: Box::new(super::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
            sizing: None,
        },
    );
}

/// [D] A platform with its own memory-pressure event (a Mac's) sets the ladder: at warn no offer is admitted; at
/// critical a workstation's running attempt is evicted (requeued, no strike), never killed as the runner's fault.
#[test]
fn the_platforms_pressure_event_sets_the_ladder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, calls, _) =
            serve_with(b, d.path(), Profile::Workstation, pressure.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        *saman::lock(&pressure) = Some(Level::Tight);
        s.ready(b);
        out.take();
        offer(b, &mut s);
        let frames = out.take();
        assert!(
            matches!(frames.first(), Some(Frame::Refuse { .. })),
            "{frames:?}"
        );
        *saman::lock(&pressure) = Some(Level::Normal);
        s.ready(b);
        out.take();
        offer(b, &mut s);
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        saman::lock(&calls).used_mib = Some(30_000); // above its reserve: only such a job is a victim
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).killed, vec!["j1".to_string()]);
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        assert_eq!(
            crate::linux::jobexec::read_kill_reason(b, &dir).as_deref(),
            Some(crate::linux::jobexec::EVICTED)
        );
    })
    .unwrap();
}

/// [D] The ladder stops an attempt once (the switch proof of 2026-12-12: three "evicted" lines of one build in 4 s, and
/// every pick a `podman kill` on the control class, where the calls of a loaded machine piled up to its bound of 64): an
/// attempt whose kill reason is written is on its way out, so the next tick of the ladder at danger does not pick it again.
#[test]
fn the_ladder_picks_an_attempt_once_while_it_is_on_its_way_out() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, calls, _) =
            serve_with(b, d.path(), Profile::Workstation, pressure.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        s.ready(b);
        out.take();
        offer(b, &mut s);
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        saman::lock(&calls).used_mib = Some(30_000);
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).killed, vec!["j1".to_string()]);
        // the settle is over: the ladder may act again, and the attempt has not ended yet
        s.ladder_state = Default::default();
        s.ready(b);
        assert_eq!(
            saman::lock(&calls).killed,
            vec!["j1".to_string()],
            "the attempt is stopping: no second kill of it"
        );
    })
    .unwrap();
}

/// [D] The memory ladder never weighs the hub's health canary (the fault of 2026-12-08: "the canary `true` ended
/// evicted" on the desktop, under pressure from other load): at danger a running canary, this hub's only attempt, is
/// neither evicted nor killed. It frees nothing, and its end would fail the runner's health check.
#[test]
fn the_ladder_never_evicts_a_health_canary() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, calls, _) = serve_with(b, d.path(), Profile::Dedicated, pressure.clone());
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(spec),
                priority: forseti::Priority::P1,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            },
        );
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).killed, Vec::<String>::new());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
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
        Frame::Offer {
            r: r.clone(),
            spec: Box::new(spec),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
            sizing: None,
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
                image: Some("img".into()),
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
                image: Some("img".into()),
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

/// [D] (mem-guard.sh's resume) The ladder lets paused jobs go on one per tick, the oldest paused first (not the first
/// by name), after three calm ticks; while the pressure holds nothing resumes.
#[test]
fn the_ladder_resumes_one_paused_job_per_tick_oldest_first() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Pressure)));
        let (mut s, _, calls, _) = serve_with(b, d.path(), Profile::Dedicated, pressure.clone());
        s.paused = vec!["zed".into(), "amy".into()];
        s.ready(b);
        s.ready(b);
        s.ready(b);
        assert!(saman::lock(&calls).unpaused.is_empty(), "under pressure");
        *saman::lock(&pressure) = Some(Level::Normal);
        s.ready(b);
        s.ready(b);
        assert!(saman::lock(&calls).unpaused.is_empty(), "two calm ticks");
        s.ready(b);
        assert_eq!(saman::lock(&calls).unpaused, ["zed"]);
        s.ready(b);
        assert_eq!(saman::lock(&calls).unpaused, ["zed", "amy"]);
        assert!(s.paused.is_empty());
    })
    .unwrap();
}

/// [D] A `serve` that stops lets what it paused go on, and a `serve` that starts lets go on what an earlier one left
/// paused (its attempt's `disturbed` mark says `paused`): a frozen job never waits for a ladder that is gone.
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
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        // still running: no result yet, its unit up; the ladder had paused it, then this serve was killed
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::fs::remove_file(b, dir.join(crate::linux::result::RESULT)).unwrap();
        crate::linux::jobexec::disturbed(b, &dir, "paused").unwrap();
        s.paused = vec!["j9".into()];
        s.end(b);
        assert_eq!(
            saman::lock(&calls).unpaused,
            ["j9"],
            "a stop lets its pauses go"
        );
        let (_s2, _, calls2, _) = serve_up(
            b,
            d.path(),
            Profile::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        assert_eq!(
            saman::lock(&calls2).unpaused,
            ["j1"],
            "a start lets the left one go"
        );
    })
    .unwrap();
}

/// Item REL of KIND, last used at LAST_USED (epoch seconds), made under the runner folder of D and registered.
fn put(b: &saman::Blocking, d: &Path, rel: &str, kind: ItemKind, last_used: u64) {
    let root = d.join("root");
    eitri::fs::create_dir_all(b, root.join(rel)).unwrap();
    eitri::replace_file(b, std::path::Path::new(&root.join(rel).join("f")), b"bytes").unwrap();
    let item = DiskItem {
        id: rel.into(),
        kind,
        owner: "p".into(),
        machine: String::new(),
        bytes: GB,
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
        s.room.refused_disk("w1", 0, Default::default()); // a job waits for disk: only then has the check a timer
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
                r: crate::proto::JobRef {
                    job: job.into(),
                    attempt: 1,
                    nonce: crate::proto::Nonce([1; 16]),
                },
                spec: crate::serve::tests_spec(),
                priority: forseti::Priority::P3,
                grant: forseti::Grant {
                    cores: 1,
                    mem_cap_mib: 256,
                    reserve_mib: 128,
                },
                jobs: 1,
                probe: false,
                follow: Default::default(),
                expected: None,
                bundle: "v1".into(),
                unit: None,
                record: forseti::attempt::Attempt::restored("j", 1, 0, 0, Some(0)),
                input_key: String::new(),
                slot: None,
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
            eitri::replace_file(b, &dir.join(crate::linux::result::RESULT), b"{}").unwrap();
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

/// [D] The `disk` frame at hello carries the disk (free, total, the quota, btrfs's unallocated), the use per kind and
/// every item; the next is the whole set again (the hub replaces its list; the runner keeps no list of what it sent).
#[test]
fn the_disk_report_carries_classes_and_the_whole_item_set() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).quota_gb = Some(100);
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
        assert_eq!(r.btrfs_unallocated, Some(3 * GB));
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

/// [D] (Tasks 9, 10b) `runner.conf` sets the slot family's most instances (`[slots] max_slots`, 16 without) and what the
/// disk moves (`[io] device_mbps`, none without): both read the same table subset as the quota, nothing else counts, and
/// a runner that does not know its disk counts no IO.
#[test]
fn the_runner_conf_sets_slots_and_io() {
    saman::entry(|b| {
        use super::platform::{io_device_mbps, max_slots};
        let conf = "[slots]\nmax_slots = 6\n\n[io]\ndevice_mbps = 450\n";
        assert_eq!(max_slots(conf), 6);
        assert_eq!(io_device_mbps(conf), Some(450.0));
        assert_eq!(max_slots(""), crate::sync::slot::DEFAULT_MAX_SLOTS);
        assert_eq!(
            max_slots("[slots]\nmax_slots = 0\n"),
            crate::sync::slot::DEFAULT_MAX_SLOTS
        );
        assert_eq!(
            max_slots("[disk]\nmax_slots = 6\n"),
            crate::sync::slot::DEFAULT_MAX_SLOTS
        );
        assert_eq!(io_device_mbps(""), None);
        assert_eq!(io_device_mbps("[io]\ndevice_mbps = 0\n"), None);
        // a platform that does not know the disk leaves admission's limits without a figure
        let d = tempfile::tempdir().unwrap();
        let (s, _, _, _) = serve(b, d.path());
        assert_eq!(s.limits.io_device_mbps, None);
    })
    .unwrap();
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
        assert_eq!(first.profile, Some(Profile::Dedicated));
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
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 1);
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
            ["artifacts/a"]
        );
        assert!(
            Register::open(b, &d.path().join("root"))
                .unwrap()
                .get("artifacts/a")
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

/// [D] btrfs's unallocated bytes from sysfs: the devices' sizes (512-byte sectors) less each class's `disk_total`, for
/// the file system the runner folder's mount names (the longest mount point that holds it).
#[cfg(target_os = "linux")]
#[test]
fn btrfs_unallocated_is_read_from_sysfs() {
    saman::entry(|b| {
        use super::platform::{mount_of, unallocated};
        let mountinfo = "22 1 0:21 / / rw - ext4 /dev/sda1 rw\n\
                     40 22 0:35 / /srv rw,relatime shared:1 - btrfs /dev/mapper/luks-1 rw\n";
        assert_eq!(
            mount_of(mountinfo, Path::new("/srv/runner")),
            Some(("btrfs".into(), "/dev/mapper/luks-1".into()))
        );
        assert_eq!(
            mount_of(mountinfo, Path::new("/var/x")),
            Some(("ext4".into(), "/dev/sda1".into()))
        );
        let t = tempfile::tempdir().unwrap();
        let fsd = t.path().join("0f1e-uuid");
        eitri::fs::create_dir_all(b, fsd.join("devices/dm-0")).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&fsd.join("devices/dm-0/size")),
            "2000\n".as_bytes(),
        )
        .unwrap();
        for (class, n) in [("data", 500_000), ("metadata", 20_000), ("system", 4000)] {
            eitri::fs::create_dir_all(b, fsd.join("allocation").join(class)).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&fsd.join("allocation").join(class).join("disk_total")),
                format!("{n}\n").as_bytes(),
            )
            .unwrap();
        }
        assert_eq!(unallocated(b, t.path(), "dm-0"), Some(2000 * 512 - 524_000));
        assert_eq!(unallocated(b, t.path(), "sdb"), None);
    })
    .unwrap();
}

/// [D] pure (runner disk spec §7): the disk policy sets the output pool, not `runner.conf`: `max-folders` folders a
/// partition (6 by default) and `folder-cap` a folder (a share of `total` by default).
#[test]
fn the_runner_conf_sets_the_output_pool() {
    use super::platform::pool_limits;
    use forseti::disk::policy::{RawPolicy, Size, resolve};
    const GB: u64 = 1_000_000_000;
    let raw = RawPolicy {
        max_folders: Some(3),
        folder_cap: Some(Size::Bytes(40 * GB)),
        ..RawPolicy::default()
    };
    let set = resolve(
        1000 * GB,
        forseti::Profile::Dedicated,
        &raw,
        Default::default(),
    )
    .0;
    assert_eq!(pool_limits(&set), (3, 40 * GB));
    let builtin = resolve(
        1000 * GB,
        forseti::Profile::Dedicated,
        &RawPolicy::default(),
        Default::default(),
    )
    .0;
    assert_eq!(pool_limits(&builtin), (6, builtin.folder_cap));
    assert!(builtin.folder_cap > 0);
}

/// [D] A job whose stage declares an output waits, naming it (`OutputBusy`), while every folder of the output's pool
/// is held; once one is free again it is admitted.
#[test]
fn an_offer_waits_with_output_busy_while_every_pool_folder_is_held() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        // one folder a partition: the policy's `max-folders`
        let mut reg = crate::sync::register::Register::open(b, &root).unwrap();
        let mut one = reg.policy_or_builtin(1000 * GB, forseti::Profile::Dedicated);
        one.max_folders = 1;
        reg.set_policy(b, &one).unwrap();
        drop(reg);
        let mut spec = super::tests_spec();
        spec.derived.outputs = vec![forseti::OutputDecl {
            name: "target".into(),
            path: "target".into(),
            point: forseti::Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: forseti::Reuse::Always,
            trim: forseti::TrimDecl::default(),
        }];
        let decl = spec.derived.outputs[0].clone();
        let mut pool = Pool::open(b, &root, 1, 80 * GB).unwrap();
        // (a job of the same stage: a stage holds at most `max-folders` folders, and takes no other stage's)
        let held = pool
            .borrow_all(
                b,
                &[(key_of(&spec, &decl, &[]), decl.clone())],
                d.path(),
                ("other", &spec.name, ""),
                &[],
            )
            .unwrap();
        let send = |s: &mut Serve<Out>, spec: &forseti::JobSpec| {
            s.handle(
                b,
                Frame::Offer {
                    r: jr(),
                    spec: Box::new(spec.clone()),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    grant_hint: None,
                    sizing: None,
                },
            );
        };
        hello(b, &mut s);
        out.take();
        send(&mut s, &spec);
        let frames = out.take();
        assert!(
            matches!(
                frames.first(),
                Some(Frame::Refuse { reason: Some(forseti::WaitReason::OutputBusy { output }), .. })
                    if output == "target"
            ),
            "{frames:?}"
        );
        drop(held);
        send(&mut s, &spec);
        let frames = out.take();
        assert!(
            matches!(frames.first(), Some(Frame::Admit { .. })),
            "{frames:?}"
        );
    })
    .unwrap();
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
#[cfg(target_os = "linux")]
#[test]
fn build_net_off_in_runner_conf_drops_the_grant() {
    use super::platform::build_net_off;
    use crate::linux::podman::{Feature, allowed_for};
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
        allowed_for("p", &rows, &[], false),
        vec![Feature::BuildNet, Feature::Render]
    );
    assert_eq!(allowed_for("p", &rows, &[], true), vec![Feature::Render]);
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

/// [D] (runners batch 2 row, Task 10a: the pool did not survive a `serve` restart) A `serve` started again beside a
/// running job that takes part in the jobserver takes the pool over at its hello, without waiting for a new job that takes
/// part: it drains the fifo, writes its own tokens, and sizes them by the budget. A token the job returns later is taken as
/// the pool's and trimmed, so the pool never grows past its target when the job returns what it held.
#[test]
fn a_restarted_serve_takes_over_the_jobserver_pool_its_running_job_holds() {
    use crate::linux::jobserver::FIFO;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let mut spec = super::tests_spec();
        spec.derived.jobserver = true;
        let (s1, up) = {
            let (mut s, out, _, up) = serve(b, d.path());
            hello(b, &mut s);
            out.take();
            offer_and_start(b, &mut s, &out, &spec);
            // a running attempt has no result yet
            eitri::fs::remove_file(b, attempts::dir(&root, "j1", 1).join(RESULT)).unwrap();
            out.take();
            (s, up)
        };
        // the job's own end of the fifo: it holds the fifo open, as a running cargo does
        let job = rustix::fs::open(
            root.join("jobserver").join(FIFO),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let free = || rustix::io::ioctl_fionread(&job).unwrap();
        let size = free();
        assert!(size >= 1, "the first serve sized its pool");
        // the job holds one token, and tokens beyond the pool's are in the fifo (returned by jobs of a `serve` before)
        assert_eq!(rustix::io::read(&job, &mut [0u8; 1]), Ok(1));
        for _ in 0..16 {
            assert_eq!(rustix::io::write(&job, b"+"), Ok(1));
        }
        let left = free();
        drop(s1);
        // the second `serve`, the job still running
        let (mut s, _out, _, _) = serve_up(
            b,
            d.path(),
            Profile::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        hello(b, &mut s);
        let sized = free();
        assert!(
            sized >= 1 && sized < left,
            "the hello made the pool again: {left} tokens left in the fifo, {sized} after it was drained and sized"
        );
        s.ready(b);
        assert_eq!(free(), sized, "the budget sizes it the same way again");
        // the job returns its token: the pool is over its target by it for one look, and at it after
        assert_eq!(rustix::io::write(&job, b"+"), Ok(1));
        s.ready(b);
        assert_eq!(free(), sized, "the pool never grows past its target");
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
            image: Some("img".into()),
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
        let (mut s, out, _, _) = running_j1(b, d.path());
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
        // a ping and a `ready` pass while the log waits
        s.handle(b, Frame::Ping { at: 1, ms: 1000 });
        s.ready(b);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Pong { .. })),
            "{frames:?}"
        );
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Ready { .. })),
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
