//! `serve`: the start order (review I2), the accept loop and the stop.
//!
//! 1. the SQLite floor (3.51.3);
//! 2. the socket's directory made private (`private_dir`), and `<state>/hub` and its `log/`, then logging;
//! 3. the lock ([`crate::lock`]); signals are caught from here on; the process made not dumpable ([`harden`]: no core
//!    file, no `ptrace` or `/proc/PID/mem` of it by another process of the user), before a key can reach it;
//! 4. only while holding it: a stale socket removed, the cap written (0600, temp + rename), the socket bound and made
//!    0600, and the agent sockets (test-hooks) bound as `s/SID/hub.sock`, each session's dir private;
//! 5. `runtime.db`, then the read-only `work.db` reader, whose schema is read now and at each 2 s tick, and the
//!    store (`open_store`): the graph writer with `norn::schema`'s opening rule (a missing file made whole, a file of
//!    another schema deleted first), waited for, so the file is made before the first request; the
//!    coordination writer (`norn::store::CoordDb`) on the same file, and the graph store the tools use
//!    ([`crate::coord`]);
//! 6. the process groups `runtime.db` recorded reaped (a crashed hub's children, an old hub's Lisp backend), the
//!    sessions' `mcp.sock` of live owners bound again ([`crate::sessions`]; their owners watched each second), the
//!    gateway listening on 127.0.0.1 and its registrations of live owners kept ([`crate::gateway`]; pruned each
//!    second), and the `events` broadcaster.  Every method is the front's.
//!
//! Every socket is close-on-exec (Rust's default, tested), so no child (an agent, a job) inherits a listener.
//!
//! It serves until SIGTERM, SIGINT, `shutdown` or the `--parent-pid` process is gone (checked each second), then
//! stops accepting and removes the sockets (the sessions' too; their rows stay) and the cap while the lock is still
//! held.

use crate::cli::{AgentSocket, ServeArgs, Supervisor};
use crate::conn;
use crate::coord;
use crate::front::Front;
use crate::front::index::linked;
use crate::gateway;
use crate::hello::Socket;
use crate::idle;
use crate::lock::{self, LockError};
use crate::runtime_db;
use crate::store::WorkDb;
use runstav::paths::{self, Env};
use runstav::proof::Cap;
use runstav::service::Service;
use runstav::stores::{Kind as StoreKind, Numbers, Stores};
use saman::tree::{End, Kind, Mode, Spec, Tree};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use stofn::exit::Exit;
use tokio::net::UnixListener;
use tokio::signal::unix::{Signal, SignalKind, signal};

/// `sqlite3_libversion_number()` Ratatoskr needs: 3.51.3.
pub const SQLITE_FLOOR: i32 = 3_051_003;

/// The hub's runtime has this many workers (`ratatoskr serve`): the watchdog runs one canary on each.
const RUNTIME_WORKERS: usize = 2;

/// What the test probe declares.
#[cfg(feature = "test-hooks")]
const PROBE: crate::services::Needs = crate::services::Needs {
    env: &["DRGNX_TEST_PROBE"],
    env_prefixes: &[],
    settings: &["search.base"],
    secrets: &["HTTPS_PROXY"],
};

/// The service that the test probe runs as, in that service's place: `DRGNX_TEST_PROBE` (test-hooks).
fn probed() -> Option<Service> {
    #[cfg(feature = "test-hooks")]
    if let Some(name) = stig::var("DRGNX_TEST_PROBE") {
        let service = serde_json::from_value(serde_json::Value::String(name.clone()));
        if service.is_err() {
            tracing::warn!("DRGNX_TEST_PROBE: no service {name}");
        }
        return service.ok();
    }
    None
}

/// Starts the services of the hub and keeps them. The search is one when the hub has a graph store: the user's deny-list
/// comes with it.
fn keep_services(
    front: &Arc<Front>,
    socket: &Path,
    hub_dir: &Path,
    stores: &Numbers,
    groups: &crate::services::Groups,
) {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(e) => {
            tracing::error!("no path for the hub's binary, so no service runs: {e}");
            return;
        }
    };
    // a service as each of them is, with nothing of its own yet
    let spec = |service: Service, needs: crate::services::Needs| {
        let settings = front.settings.clone();
        let name = service.name();
        crate::services::Spec {
            service,
            policy: saman::supervise::Policy::on_hello(
                saman::supervise::Restart::Permanent,
                Duration::from_secs(30),
            ),
            launch: Arc::new(crate::services::Exe {
                program: program.clone(),
                args: vec![
                    "service".into(),
                    name.into(),
                    hub_dir.join("service").join(name).into(),
                    runstav::paths::service_socket(socket, name).into(),
                    stores.to_string().into(),
                ],
                needs,
            }),
            feeds: vec![
                (
                    runstav::service::SETTINGS,
                    crate::services::Feed {
                        moved: settings.view_changes(),
                        data: Arc::new(move || settings.view_data(needs.settings)),
                    },
                ),
                crate::services::secrets_feed(needs.secrets),
            ],
            hub: Arc::new(crate::service_child::NoCalls),
            groups: groups.clone(),
            first: Arc::new(Vec::new),
        }
    };
    let probed = probed();
    #[cfg(feature = "test-hooks")]
    if let Some(service) = probed {
        front.services.keep(&front.tree, spec(service, PROBE));
    }
    if probed != Some(Service::Runners) {
        let mut runners = spec(Service::Runners, crate::runners_service::NEEDS);
        runners.hub = crate::runners_port::handler(front.clone(), Default::default());
        // the queue of the service opens only with the names of the keys: they follow the settings
        runners.feeds.push(crate::runners_port::keys::feed(front));
        // and with the environment of its jobs
        runners.feeds.push(crate::runners_port::shell::feed(front));
        front.services.keep(&front.tree, runners);
    }
    if probed != Some(Service::Index)
        && let Some(graph) = front.tools.graph()
    {
        let base = spec(Service::Index, linked::NEEDS);
        let search = linked::service(front, graph.deny.clone(), base);
        front.services.keep(&front.tree, search);
    }
}

/// The hub's run. Its stop tree (docs/develop/hub.md, "The stop") is made here, and ended here whatever way `serve`
/// returns: a start that fails halfway ends the owners it began, the same way a stop does.
pub async fn run(args: ServeArgs) -> Exit {
    let tree = Tree::strict("hub", Mode::InOrder);
    let exit = serve(args, tree.clone()).await;
    // the tree's stop is idempotent: after the stop `serve` made, this answers the same list
    tree.stop(&saman::Cancel::new()).await;
    exit
}

async fn serve(args: ServeArgs, tree: Tree) -> Exit {
    // `--test-clock`: every timer of the hub's reads the virtual clock, so it is in place before any task starts
    #[cfg(feature = "test-hooks")]
    if args.test_clock {
        crate::clock::install_virtual();
    }
    // the stall watchdog (`DRGNX_RATATOSKR_STALL_MS` sets its budget; on by default, off on the virtual clock): tasks are
    // named from here on, and its thread starts once the log does
    let stall = crate::stall::threshold(stig::var("DRGNX_RATATOSKR_STALL_MS").as_deref(), {
        #[cfg(feature = "test-hooks")]
        let v = crate::clock::is_virtual();
        #[cfg(not(feature = "test-hooks"))]
        let v = false;
        v
    });
    if stall.is_some() {
        crate::stall::enable();
    }
    // `--test-sequencer`: before any connection, so every one is known to it
    #[cfg(feature = "test-hooks")]
    if args.test_sequencer {
        crate::sequencer::install();
    }
    // the executable's path, once, while it still names the file on disk (restart-when-idle, re-exec)
    let resolved = crate::clock::blocking(|b| idle::resolve_exe(b).map(|_| ()))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    if let Err(e) = resolved {
        annall::err_line(&format!(
            "drgnx: cannot resolve its own path ({e}): restart-when-idle is off"
        ));
    }
    let exe_watch = idle::start_watch().await;
    if let Err(e) = urdr::check_floor(SQLITE_FLOOR) {
        let have = urdr::sqlite_version_number();
        annall::err_line(&format!(
            "drgnx: cannot start: SQLite {}.{}.{} is below 3.51.3 ({e})",
            have / 1_000_000,
            have / 1000 % 1000,
            have % 1000
        ));
        return Exit::CannotStart;
    }
    let env = Env::process();
    let mut phases = Phases::begin();
    phases.starting("the stores");
    let socket = {
        let at = env.clone();
        match crate::clock::blocking(move |b| paths::socket_path(b, &at)).await {
            Ok(s) => s,
            Err(e) => {
                annall::err_line(&format!("drgnx: cannot start: the socket path: {e}"));
                return Exit::CannotStart;
            }
        }
    };
    let hub_dir = paths::state_dir(&env).join("hub");
    let log_dir = hub_dir.join("log");
    let private = [
        socket.parent().unwrap_or(Path::new("/")).to_path_buf(),
        hub_dir.clone(),
        log_dir.clone(),
    ];
    let made = crate::clock::blocking(move |b| {
        private
            .iter()
            .try_for_each(|dir| paths::private_dir(b, dir))
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))
    .and_then(|r| r);
    if let Err(e) = made {
        annall::err_line(&format!("drgnx: cannot start: {e}"));
        return Exit::CannotStart;
    }
    // no hub before this one answers its hooks' questions now
    let state = paths::state_dir(&env);
    match crate::clock::blocking(move |b| kvedja::agents_kit::late::clear_all(b, &state)).await {
        Ok(cleared) => {
            annall::done(cleared, "the hooks' late marks");
        }
        Err(e) => annall::err_line(&format!("drgnx: the hooks' late marks: {e}")),
    }
    // the hub's folder by its true name, found once: what it makes under it (forks' trees, plugins) is then named
    // without a link, as the sandbox and the no-link file layer require (a link above it: macOS's /var, a moved home)
    let true_hub_dir = hub_dir.clone();
    let hub_dir =
        match crate::clock::blocking(move |b| eitri::fs::canonicalize(b, true_hub_dir)).await {
            Ok(Ok(real)) => real,
            _ => hub_dir,
        };
    let log_at = log_dir.clone();
    let started = crate::clock::blocking(move |b| annall::daily::init(b, &log_at)).await;
    let _log = match started
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()))
    {
        Ok(g) => g,
        Err(e) => {
            annall::err_line(&format!(
                "drgnx: cannot start: the log in {}: {e}",
                log_dir.display()
            ));
            return Exit::CannotStart;
        }
    };
    // every long-lived owner the hub starts below is started through the tree, and the stop ends them all in the reverse of
    // their start order. An owner that has no place in it is named as kept, with its reason. The stores' threads are one
    // sub-tree, started first and so ended last, all at once.
    // the watchdog is the first owner, so it ends last: it watches the stop itself (`stall::Watchdog`: its thread and its
    // canary tasks end with its `stop`, in the stop's thread)
    // the stall ring (`stalls/list`): the watchdog is its one writer; it ends a stall still going when the watchdog ends
    let stalls = Arc::<crate::stalls::Stalls>::default();
    if let Some(t) = stall {
        let watchdog = crate::stall::start(t, RUNTIME_WORKERS, Some(stalls.sink()));
        let ring = stalls.clone();
        tree.blocking(Spec::new("stall-watchdog", Kind::Thread), move |_b| {
            watchdog.stop();
            ring.stop();
        });
    }
    let lock_path = paths::lock_path(&socket);
    // a hub a restart re-executed waits up to a second for the lock its predecessor's exec let go of
    let tries = if stig::var_os(lock::RESTARTED).is_some() {
        20
    } else {
        0
    };
    let held_at = lock_path.clone();
    let acquired = crate::clock::blocking(move |b| {
        lock::acquire_retrying(b, &held_at, tries, || {
            stund::real::sleep_blocking(Duration::from_millis(50));
        })
    })
    .await;
    let lock = match acquired
        .unwrap_or_else(|e| Err(LockError::Io(std::io::Error::other(e.to_string()))))
    {
        Ok(l) => l,
        Err(LockError::Held) => {
            tracing::error!("another hub serves here ({})", socket.display());
            return Exit::AnotherHub;
        }
        Err(LockError::Io(e)) => {
            tracing::error!("cannot start: the lock {}: {e}", lock_path.display());
            return Exit::CannotStart;
        }
    };
    let stores = tree.sub("stores", Mode::Together);
    tree.kept(
        "hub-control",
        "the control thread runs the forced end and ends the process: it ends last, with the process",
    );
    tree.kept(
        "hub-control-log",
        "the control thread's log and record threads end with the control thread, with the process",
    );
    tree.kept(
        "hub-stacks",
        "a thread of the SIGUSR2 handler that holds no state: it ends with the process, and a dump while the hub ends is wanted",
    );
    tree.kept(
        "terminals",
        "terminal workers outlive the hub on purpose: the next hub connects to them again (`term::start`)",
    );
    tree.kept(
        "read-connections",
        "the graph's read pool holds no write and no lease: it ends with the process",
    );
    // the control plane: its own thread and socket, started right after the lock so a hub that stalls while it starts is
    // watched too (docs/develop/hub.md, "The control plane")
    let stop = Arc::new(vaka::control::Stop::new());
    let published = vaka::control::Published::new(crate::version::commit());
    let launchd = args.supervisor == Supervisor::Launchd;
    let control = {
        let (at, dir, st, p) = (
            socket.clone(),
            hub_dir.clone(),
            stop.clone(),
            published.clone(),
        );
        match step(move |b| vaka::control::start(b, &at, &dir, st, p, launchd)).await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("cannot start: the control socket: {e}");
                return Exit::CannotStart;
            }
        }
    };
    #[cfg(feature = "test-hooks")]
    {
        if args.test_control_panic {
            control.test_panic();
        }
        if args.ignore_shutdown {
            stop.ignore_control_stop();
        }
    }
    // a recorded or replayed run: the recorder, or the replayer the providers are pointed at, before any setting is read
    if let Err(e) = crate::recording::start(&env, crate::version::commit()).await {
        tracing::error!("cannot start: {e}");
        return Exit::CannotStart;
    }
    // registered early, so it ends late: the lines the other owners send in their stop are written first
    tree.blocking(
        saman::tree::Spec::new("recording", saman::tree::Kind::Thread),
        crate::recording::stop,
    );
    let (mut term, mut int) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(t), Ok(i)) => (t, i),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!("cannot start: no signal handler: {e}");
            return Exit::CannotStart;
        }
    };
    let hardened = harden();
    if let Err(why) = &hardened {
        tracing::warn!("{why}: provider keys are refused");
    }
    // `ratatoskr debug stacks`: the hub dumps its own state on SIGUSR2, from a thread that needs neither the runtime nor
    // the socket (a hub that stops answering is why it exists); a hub without it still serves
    match saman::Handle::current() {
        Ok(handle) => {
            let commit = crate::version::commit();
            if let Err(e) = vaka::stacks::install(log_dir.clone(), handle, commit) {
                tracing::warn!("`debug stacks` is off: {e}");
            }
        }
        Err(e) => tracing::warn!("`debug stacks` is off: {e}"),
    }
    let cap_path = paths::cap_path(&socket);
    let bound = {
        let (at, cp) = (socket.clone(), cap_path.clone());
        step(move |b| bind(b, &at, &cp)).await
    };
    let (listener, cap) = match bound {
        Ok(x) => x,
        Err(e) => {
            tracing::error!("cannot start: {e}");
            sweep(&[], &socket, &cap_path).await;
            return Exit::CannotStart;
        }
    };
    // the main socket listens: the service manager is told the hub is ready
    control.ready();
    // the agent sockets (test-hooks: `--agent-socket SID[:JOB]`), bound under the lock too
    let (mut agents, mut agent_paths) = (Vec::new(), Vec::new());
    for spec in args.agent_sockets.clone() {
        let (agent_env, at) = (env.clone(), socket.clone());
        match step(move |b| bind_agent(b, &agent_env, &at, &spec)).await {
            Ok((dir, l, s)) => {
                agent_paths.push(dir);
                agents.push((l, s));
            }
            Err(e) => {
                tracing::error!("cannot start: {e}");
                sweep(&agent_paths, &socket, &cap_path).await;
                return Exit::CannotStart;
            }
        }
    }
    // every store file is opened through the schema manager (`urdr::schema`): this install's commit names the snapshots it
    // makes (`<data>/backup/pre-<commit>/`), and the hub's own start never empties a source store
    urdr::schema::set_install(urdr::schema::Install {
        commit: crate::version::commit(),
        backup_root: paths::data_dir(&env).join("backup"),
        log: urdr::schema::Log::default(),
        by: urdr::schema::By::HubStart,
    });
    // where the stores are, read once here, under the hub's lock: every open of the hub uses it, and the hub's processes get
    // it in their start arguments
    let kept = {
        let (env, hub_dir) = (env.clone(), hub_dir.clone());
        step(move |b| served_stores(b, &env, hub_dir)).await
    };
    let kept = match kept {
        Ok(kept) => kept,
        Err(e) => {
            tracing::error!("cannot start: {e}");
            drop(listener);
            sweep(&agent_paths, &socket, &cap_path).await;
            return Exit::CannotStart;
        }
    };
    // the hub's disks: every store of the hub joins them, so the pressure of a disk is one state for all (`urdr::disk`)
    let disks = urdr::disk::Disks::default();
    let opened = {
        let (kept, disks) = (kept.clone(), disks.clone());
        step(move |b| {
            // a hub ran here before: read before the open makes the file
            let ran_before = eitri::fs::present(b, kept.file(StoreKind::Runtime));
            runtime_db::open_at(b, &kept, &disks).map(|(store, handle)| (store, handle, ran_before))
        })
        .await
    };
    let (store, runtime, ran_before) = match opened {
        Ok(x) => x,
        Err(e) => {
            tracing::error!("cannot start: {e}");
            drop(listener);
            sweep(&agent_paths, &socket, &cap_path).await;
            return Exit::CannotStart;
        }
    };
    // the runners' own file, made (or its tables moved in from runtime.db, whose step 12 ran just now) before the queue
    // opens, and closed again: the queue's job store is the one connection that writes it afterwards
    let made = {
        let kept = kept.clone();
        step(move |b| leidangr::jobs_db::make_at(b, &kept)).await
    };
    let jobs_missing = match made {
        Ok(was_there) => ran_before && !was_there,
        Err(e) => {
            tracing::error!("cannot start: {e}");
            drop(listener);
            sweep(&agent_paths, &socket, &cap_path).await;
            return Exit::CannotStart;
        }
    };
    // what the user decided in the hub (the settings overrides, the budgets, the plugin approvals): a source store beside
    // runtime.db, which an update that changes its schema makes again; each owner takes over the rows runtime.db held
    let opened = {
        let (kept, disks) = (kept.clone(), disks.clone());
        step(move |b| vitni::decisions_db::open_at(b, &kept, &disks)).await
    };
    let (decisions_store, decisions) = match opened {
        Ok(x) => x,
        Err(e) => {
            tracing::error!("cannot start: {e}");
            drop(listener);
            sweep(&agent_paths, &socket, &cap_path).await;
            return Exit::CannotStart;
        }
    };
    // Hrafn's kept decisions (the consents, the install rows, the server pins) are in a store of the search's process; the
    // rows that an older hub kept in runtime.db go there before that process starts
    if let Err(e) = crate::front::index::take_over_kept(&kept, &runtime, &disks).await {
        tracing::error!("cannot start: {e}");
        drop(listener);
        sweep(&agent_paths, &socket, &cap_path).await;
        return Exit::CannotStart;
    }
    // work.db's one read lane: the front's reads, the coordination store's, the tools' pool and the backup's all read on it
    let work_lane = Arc::new(urdr::Reopen::new(
        kept.file(StoreKind::Work),
        norn::store::READ_LANE,
        disks.clone(),
    ));
    let work_db = WorkDb::on(Arc::clone(&work_lane));
    // the graph writer: work.db made at schema 7, or a schema-6 file migrated, before anything is served
    // the hub's one change bus: work.db's writer publishes on it from its first commit, the front serves it
    let bus = straumr::Bus::new(straumr::Limits::default());
    // the names of the hub's memory report (`sqlite` is the control plane's own)
    let _bus_bytes = published.memory.owner("bus", {
        let bus = bus.clone();
        move || bus.held_bytes()
    });
    let _stream_bytes = published
        .memory
        .owner("edit streams", || Some(spor::held_bytes()));
    // work.db's group limit is a setting of the store's open (`store.work-db-group-limit`): the settings files read once
    // now, before the hub's settings open (a later change takes effect at the next start)
    let group = {
        let dir = paths::config_dir(&env);
        crate::clock::blocking(move |b| {
            crate::settings::Settings::load(b, &dir, &crate::settings::Kv::default())
                .values
                .store_work_db_group_limit
        })
        .await
        .map_or(urdr::graph::writer::GROUP, |n| {
            usize::try_from(n).unwrap_or(urdr::graph::writer::GROUP)
        })
    };
    let (graph_writer, graph, coord_db, home) =
        match open_store(&env, bus.clone(), &work_lane, &kept, &disks, group).await {
            Ok(x) => x,
            Err(e) => {
                tracing::error!("cannot start: no work.db writer: {e}");
                sweep(&agent_paths, &socket, &cap_path).await;
                return Exit::CannotStart;
            }
        };
    // the reader's thread is an owner of the hub's tree: the stop ends it, after every task that reads through it
    work_db.register(&tree);
    // what a crashed run left, or an older hub's Lisp backend: killed before anything is served
    if let Err(e) = crate::proc_record::reap_recorded(&runtime).await {
        tracing::warn!("{e}");
    }
    // before the process rows, so it holds the store after their last write (each stop has one: the search's process is gone)
    #[cfg(feature = "test-hooks")]
    if args.test_hold_store {
        let db = runtime.clone();
        tree.add(Spec::new("test-hold-store", Kind::Task), move || {
            Box::pin(async move {
                hold_store(&db).await;
                End::Stopped
            })
        });
    }
    // from here on `runtime.db`'s `proc` rows follow the hub's children (the next start reaps what a killed hub left); the
    // writer is taken before the first child of this hub is spawned, and reads the groups once at its start. The stop
    // path ends it (its last diff) before runtime.db's thread closes; a start that ends early drops it, which ends it
    let proc_rows = crate::proc_record::start(runtime.clone());
    let service_groups = proc_rows.groups.clone();
    tree.add(
        Spec::new("proc-rows", Kind::Task).within(Duration::from_secs(30)),
        move || {
            Box::pin(async move {
                proc_rows.stop().await;
                End::Stopped
            })
        },
    );
    // the test's child, spawned after the writer is taken (as every child of the hub is)
    #[cfg(feature = "test-hooks")]
    if args.test_owned_child
        && let Some(mut c) = draugr::spawn(draugr::Spec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 300".into()],
            env: draugr::env::build(&["PATH"], &[], &[]),
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        })
        .await
        .ok()
    {
        // ended with the tree, before the process rows: they follow it to its end
        tree.add(Spec::new("test-owned-child", Kind::Child), move || {
            Box::pin(async move {
                // SAFETY: SIGKILL to the group of a child this hub started.
                unsafe { libc::kill(-c.id(), libc::SIGKILL) };
                annall::done(c.wait().await, "the test's owned child");
                End::Stopped
            })
        });
    }
    // the three stores' threads: owners of the stores sub-tree, which writes what each has queued before it ends, with no
    // bound (a note says every 5 s which still ends; a second SIGTERM or SIGINT abandons the wait). jobs.db has no thread
    // of its own: the runners' queue owner holds its one connection, and is an owner of the tree below.
    let (queue, now) = (runtime.clone(), runtime.clone());
    store_owner(
        &stores,
        "runtime.db's thread",
        store.stopper(),
        Some(Box::new(move || now.running())),
        move || queue.queued(),
        move |_b| store.shutdown(),
    );
    let (decisions_queue, decisions_now) = (decisions.clone(), decisions.clone());
    store_owner(
        &stores,
        "decisions.db's thread",
        decisions_store.stopper(),
        Some(Box::new(move || decisions_now.running())),
        move || decisions_queue.queued(),
        move |_b| decisions_store.shutdown(),
    );
    let graph_queue = graph.writer.clone();
    store_owner(
        &stores,
        "work.db's writer thread",
        graph_writer.stopper(),
        None,
        move || graph_queue.queued(),
        move |_b| graph_writer.shutdown(),
    );
    // the forced end drains the same threads: its one list is the tree's
    for (name, stopper) in tree.take_forced() {
        control.add_drain(vaka::control::Drain { name, stopper });
    }
    let front = Arc::new(
        Front::with_graph(
            cap,
            socket.clone(),
            work_db,
            coord_db,
            Some(graph),
            bus,
            tree.clone(),
        )
        .with_stop(stop.clone())
        .with_stalls(stalls),
    );
    if jobs_missing {
        front.core.exec.store_was_missing();
    }
    // the past sessions' index (history.db): its store thread, if a scan opened it, ends in the same sub-tree
    let past = front.core.past.clone();
    stores.blocking(Spec::new("history.db's thread", Kind::Store), move |b| {
        past.close(b)
    });
    // the watchdog's notices reach the clients as `notice` events; the queue's depth and the session count are
    // published for `status` once a second (real time: `status` is about the real hub)
    if let Some(mut notices) = control.take_notices() {
        let f = front.clone();
        crate::clock::spawn_in(&tree, "control:notices", async move {
            while let Some(n) = notices.recv().await {
                f.broadcast("notice", n);
            }
        });
    }
    install_child_notice_sink(&front);
    {
        let (f, p) = (front.clone(), published.clone());
        crate::clock::spawn_in(&tree, "control:publish", async move {
            let mut every = crate::clock::real_interval(Duration::from_secs(1));
            let mut sessions = 0;
            loop {
                every.tick().await;
                publish_once(&f, &p, &mut sessions);
            }
        });
    }
    front.tool_hub.bind(&front);
    // `debug stacks` names the reads that hold their snapshot too long, from the front's facts
    {
        let weak = Arc::downgrade(&front);
        vaka::stacks::set_readers(Arc::new(move || {
            weak.upgrade()
                .map(|f| f.held_readers_status())
                .unwrap_or_default()
        }));
    }
    // what the browser sessions' web proxies never reach: the host's addresses and the hub's loopback ports, kept
    // live from now on (the gateway's port is added once it listens)
    {
        let (nevers, t) = (front.browser_nevers.clone(), tree.clone());
        annall::done(
            crate::clock::blocking(move |b| nevers.start(b, &t)).await,
            "server",
        );
    }
    let checkpoints = crate::private::checkpoints(&front, hub_dir.join("checkpoints"));
    // before the schema task's first look, which applies the deny-list: its search reads the hub's older store folders
    front.writer.db.set_hub_folder(hub_dir.clone());
    annall::done(
        front.dirs.set(crate::graph::StoreDirs {
            home,
            config: paths::config_dir(&env),
            hub: hub_dir.clone(),
            checkpoints,
        }),
        "server",
    );
    annall::done(front.stores.set(kept.clone()), "server");
    front.extensions.configure(&env);
    // before the debug sessions are made: they take the hub's parser set holder from here
    if let Some(g) = front.tools.graph() {
        // the hub's one parser set: the lock's grammars and the fetched packs' workers, loaded now (from disk)
        let parsers = {
            let at = env.clone();
            crate::clock::blocking(move |b| crate::parse_worker::load(b, &at, None))
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("the parsers did not load, text only: {e}");
                    hrafn::chunk::ParserSet::text_only()
                })
        };
        front.search.open(
            &env,
            // the hub's one deny-list: the graph's, which the watch of the config folder keeps
            g.deny.clone(),
            Arc::new(hrafn::chunk::Parsers::new(parsers)),
            disks.clone(),
        );
    }
    // no session runs yet, so a private view that is still mounted is of a hub that ended without its sessions
    {
        let env = env.clone();
        annall::done(
            crate::clock::blocking(move |b| {
                let socket = paths::socket_path(b, &env);
                if let Some(sockets) = socket.parent() {
                    let views = einherjar::view_server::views_in(sockets);
                    einherjar::view_server::clear(b, &views, stig::var_os("PATH"));
                }
            })
            .await,
            "the private views of an earlier hub",
        );
    }
    front.debug.bind(front.clone());
    front
        .core
        .git
        .bind(std::sync::Arc::<Front>::downgrade(&front));
    // before anything is served: a hub that could not be hardened takes no key
    front.gate.set_hardened(hardened);
    #[cfg(feature = "test-hooks")]
    front
        .ignore_shutdown
        .store(args.ignore_shutdown, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "test-hooks")]
    let gateway_port = args.gateway_port;
    #[cfg(not(feature = "test-hooks"))]
    let gateway_port = None;
    // the parts' owners of turns (the gateway's registrations, the settings' and records' reads), before anything calls
    // them; the hub's stop ends them after the tasks that call them
    front.start_owners();
    // the review's operation list: made at the start, as each other store is, so that an update and a way back find it,
    // a run that the last hub left is stopped, and the Agents panel has its numbers of files to review
    if let Err(e) = crate::review::operations(&front).await {
        tracing::warn!("the operation list is not open: {}", e.message());
    }
    // before the owners below: the process of the search ends after them
    keep_services(&front, &socket, &hub_dir, kept.numbers(), &service_groups);
    // the programs of the user's login shell, for a hub that no editor tells; nothing waits for the read
    front.core.login_env.turn_on(&front.tree, &front.shell_env);
    front.read_login_env();
    front.core.agents.open_store(runtime.clone());
    // before a socket of a session takes a call: the gate knows what each recorded start knew of its lock
    crate::manager::restore_locks(&*front).await;
    // the sessions' sockets: those of live owners bound again (a bridge redials the same path), before serving
    front
        .mcp
        .open_store(env.clone(), socket.clone(), runtime.clone());
    front.mcp.bind_search(&front);
    front.mcp.restore().await;
    // the owners that end after every task below (the tree ends the last started first): the search's open projects,
    // then the process rows below
    {
        let weak = Arc::downgrade(&front);
        tree.add(
            Spec::new("search-projects", Kind::Store).state(|| {
                "the open projects' code stores close, then the vector caches".to_string()
            }),
            move || {
                Box::pin(async move {
                    if let Some(f) = weak.upgrade() {
                        f.close_projects().await;
                    }
                    End::Stopped
                })
            },
        );
    }
    // the hub's long-lived tasks (the ones that write to a store): ended before the stores' threads stop, so none
    // queues a write behind a stop
    let long = Long(tree.clone());
    // a job's end wakes the session that started it
    long.spawn(
        "wake:run",
        crate::agents::wake::run(front.clone(), front.job_ends()),
    );
    // the job store's commits tell the cells of the sessions whose jobs they moved
    long.spawn(
        "wake:watch",
        crate::agents::wake::watch(front.clone(), front.services.live().changes()),
    );
    // a task's session's job is that task's evidence once it ends; the service keeps it busy until the watcher has
    // taken the end
    long.spawn(
        "orch:evidence",
        crate::orch::evidence::run(front.clone(), front.job_ends()),
    );
    // `RATATOSKR_SEED_SCENE=1` (test-hooks): one plan run for the look scenes, once, into a fresh store
    #[cfg(feature = "test-hooks")]
    if stig::var_os("RATATOSKR_SEED_SCENE").is_some_and(|v| v == "1") {
        let f = front.clone();
        crate::clock::spawn_in(&tree, "orch:scene", async move {
            if let Err(e) = crate::orch::scene::seed(&f).await {
                tracing::warn!("the scene's plan run was not seeded: {e}");
            }
        });
    }
    // a queued message reaches its session once that is free
    long.spawn("deliver:run", crate::agents::deliver::run(front.clone()));
    // reported machines expire; the local slots follow the job pool
    long.spawn("machines:run", crate::work::machines::run(front.clone()));
    // the sessions' writes and starts link to the asks behind them; the shell's mark is taken before the hub serves, so
    // no conclusion an agent records is behind it (on a loaded machine its task once looked seconds late)
    if let Some(started) = crate::work::asks::start(&front).await {
        long.spawn("asks:run", crate::work::asks::run(front.clone(), started));
    }
    // a planning session's turn ends, the user's revisions and ends, through each session's order
    long.spawn("say:run", crate::say::run(front.clone()));
    // finished tasks, including part 1's history, become forecast samples
    {
        let f = front.clone();
        crate::clock::spawn_in(&tree, "forecast:backfill", async move {
            crate::forecast::sweep(&f).await;
        });
    }
    // an earlier hub's what-if forks, traces and bisect slots (none outlives the hub that made it)
    {
        let root = crate::debug::fork_seal::forks_root(&front.shell_env.paths_env());
        annall::done(
            crate::clock::blocking(move |b| crate::debug::fork_seal::sweep(b, &root)).await,
            "the earlier hub's debug forks swept",
        );
    }
    // the editors' buffer views follow the presence model from now on
    front.core.buffers.bind(&front);
    // an edit step's file is checked against the other worktrees' from now on
    front.core.predict.bind(&front.host());
    // the settings files and the shipped defaults, as data, before anything is served (its last good values in runtime.db)
    let config_dir = paths::config_dir(&env);
    front.settings.open(config_dir, runtime.clone());
    phases.done("the stores opened");
    phases.starting("the settings");
    front.settings.keep_overrides(decisions.clone());
    let parsers = front.search.parsers().clone();
    front.settings.agents_of_extensions(move || {
        let current = parsers.current();
        let installed = current.kinds().languages().manifests();
        installed
            .iter()
            .filter_map(crate::extension_agents::profile_of)
            .collect()
    });
    front.refresh_settings().await;
    phases.done("the settings read");
    phases.starting("the disk sources and the streams");
    crate::settings::watch(&front, &tree);
    // the matrix cards an earlier hub's sessions waited on: nobody waits any more (before any session resumes, so a
    // card a resumed session raises is never taken for one of them)
    {
        let at = crate::clock::wall_secs();
        let caller = crate::dispatch::Caller {
            class: runstav::registry::Class::Service,
            sid: None,
            job: None,
            conn_id: 0,
        };
        // only when there is something to withdraw: a start with nothing left over writes nothing
        let any = front
            .writer
            .db
            .read(|c| Ok(norn::write::cards::has_orphaned_matrix_cards(c).unwrap_or(false)))
            .await
            .unwrap_or(false);
        match if any {
            front
                .writer
                .write(&caller, "cards/withdraw", move |tx| {
                    norn::write::cards::withdraw_orphaned_matrix_cards(tx, at)
                })
                .await
        } else {
            Ok(0)
        } {
            Ok(n) if n > 0 => {
                tracing::info!("{n} matrix cards of an earlier hub's sessions withdrawn")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("matrix cards of an earlier hub not withdrawn: {e:?}"),
        }
    }
    // the commands that a card shows and its row does not keep go as soon as their card is no longer open
    let (of, mut commits) = (Arc::downgrade(&front), front.writer.signals.watch_commits());
    crate::clock::spawn("server:held-commands", async move {
        while commits.changed().await.is_ok() {
            let Some(front) = of.upgrade() else {
                break;
            };
            front.core.matrix.held_commands(&front.writer).await;
        }
    });
    // a settings card settled before a crash cut its follow-up short is finished now (its proposal, or its failure)
    let finished =
        stjorn::graph::follow_ups::on_start(&front.writer, Some(front.tools.as_ref())).await;
    if finished > 0 {
        tracing::info!("{finished} settled cards' follow-ups finished");
    }
    // the lifecycles' bounds (task leases and waits, merges, fixed flakes, grants): fired now, from the store, and
    // again on the hub's timer
    lifecycle_bounds(&front).await;
    {
        let weak = Arc::downgrade(&front);
        long.spawn("lifecycle:bounds", async move {
            // a lease or a wait that ends by time raises no event: the bounds are a schedule by their nature
            let mut due = stund::Schedule::every(
                "the lifecycles' time bounds (task leases and waits, grants)",
                std::time::Duration::from_secs(norn::lifecycle::TICK_SECS),
            );
            loop {
                due.next().await;
                let Some(front) = weak.upgrade() else { return };
                beat(&front).await;
            }
        });
    }
    // the sessions recorded before this start: resumed (their profiles are in the settings now), queues delivered
    // (in the background: a slow agent never delays serving)
    // The jobs a hub before this one left running are watched again first (a session resumed then knows it waits),
    // and a job end that reached no session is delivered once they are back.
    // the records' backups and the recordings join the disk sources; the streams: the editors' journals taken into the
    // store, the edit tools, the worktrees, and their bytes among the sources
    {
        let (f, data, t) = (front.clone(), paths::data_dir(&env), tree.clone());
        annall::done(
            crate::clock::blocking(move |b| {
                crate::records::disk::add_sources(&f, &data);
                crate::hub_disk::start(&f);
                laekr::streams::start(b, &f, &kept, &t);
            })
            .await,
            "the disk sources and the streams opened",
        );
    }
    // before the sessions are back and before the hub serves: whoever opens a project finds it followed
    front.start_followers();
    phases.done("the disk sources and the streams opened");
    phases.starting("the plugins");
    // the terminals a hub before this one left running are connected to again (in the background)
    crate::term::start(&front);
    crate::work::machines::seed(&front).await;
    // the plugins installed in <data>/plugins: read now, their approval cards raised (nothing runs yet)
    front.core.plugins.open(
        paths::data_dir(&env).join("plugins"),
        runtime.clone(),
        decisions.clone(),
        front.settings.clone(),
    );
    crate::plugins::start(&front).await;
    // a pack's operation that the last stop ended, and version folders that no record names
    front.packs.open(env.clone()).await;
    phases.done("the plugins read");
    phases.starting("the gateway");
    front.core.runs.set_recovering(true);
    {
        let f = front.clone();
        crate::clock::spawn_in(&tree, "server:recover", async move {
            // who was in which file, from the recorded sessions' steps, before they run again
            f.core.presence.rebuild_from_store(&f).await;
            // a session that is resumed should know that it waits on a job: the service's first whole set, within a bound
            let live = f.services.live();
            if let Err(e) =
                crate::clock::timeout(crate::runners_port::CALL_WITHIN, live.reached(0)).await
            {
                tracing::warn!("the jobs service has not said which jobs run: {e}");
            }
            f.core.agents.resume_all(&f).await;
            f.core.runs.set_recovering(false);
            crate::agents::wake::recover(&f).await;
            crate::agents::deliver::recover(&f).await;
        });
    }
    // the gateway: listening, then the registrations of live owners (and their sessions' sockets) kept
    front
        .core
        .budgets
        .open_store(runtime.clone(), decisions.clone(), &tree)
        .await;
    if let Some(notes) = front.core.budgets.take_notes() {
        long.spawn("budget:run", crate::budget::run(front.clone(), notes));
        long.spawn(
            "budget:events",
            crate::budget::broadcast_changes(front.clone()),
        );
    }
    front.gate.open_store(runtime.clone());
    match front.gate.listen(gateway_port, &tree).await {
        Ok(events) => {
            if let Some(port) = front.gate.port() {
                front.browser_nevers.never.hold(port);
            }
            front.gate.restore(&*front).await;
            long.spawn("gateway:events", gateway::run_events(events, front.clone()));
            long.spawn("gateway:watch", gateway::watch(front.clone()));
        }
        Err(e) => tracing::error!("the gateway does not listen: {e}"),
    }
    phases.done("the gateway listens");
    // read-only at start and at each tick while work.db is newer than this hub
    front.set_schema(front.work_db.schema().await.unwrap_or(0));
    note_store_marks(&front).await;
    // what the schema manager did to a store file at this start: a notice for each file made again or refused
    for notice in crate::doctor::store_notices(&crate::doctor::store_outcomes()) {
        front.broadcast("notice", notice);
    }
    if let (Some(g), Some(d)) = (front.tools.graph(), front.dirs.get()) {
        long.spawn(
            "server:watch-deny-list",
            watch_deny_list(g.deny.clone(), d.config.clone()),
        );
    }
    long.spawn(
        "server:watch-schema",
        watch_schema(
            front.clone(),
            crate::clock::Shots::new(&tree, "server:backup-copy"),
        ),
    );
    long.spawn(
        "coord:broadcast-events",
        coord::broadcast_events(front.clone()),
    );
    crate::records::install_tool(&front.host());
    // the mirrors' one task: their restart, the follower's passes and the OS watch on their folders, in order
    long.spawn("records:mirrors", crate::records::watch::run(front.clone()));
    long.spawn("past:follow", crate::agents::past::follow(front.clone()));
    // a matrix change that makes a paired chat's chat.project-edit never closes its pair door at once
    long.spawn(
        "pair:follow-matrix",
        crate::pair::door::follow_matrix(front.clone()),
    );
    let mut git = crate::runner::git::HubGit::new(
        crate::sandbox::runs_root(&env),
        crate::runner::TreeMode::Snapshot,
        Box::new(crate::runner::git::HubPolicy(Arc::downgrade(&front.host()))),
        Some(runtime.clone()),
    )
    .with_shell_env(front.shell_env.clone());
    // each tree the hub makes records where it branched from (work.db's worktree_base)
    if let Some(dirs) = front.dirs.get() {
        let writer = front.writer.clone();
        // one owner for every base written, so none is queued behind the store's stop
        let shots = crate::clock::Shots::new(&tree, "bases:put");
        git = git.with_bases(
            dirs.checkpoints.clone(),
            Arc::new(move |row| {
                let w = writer.clone();
                shots.spawn("bases:put", async move {
                    crate::work::bases::put(&w, row).await;
                });
            }),
        );
    }
    // its owners of the run stores' and the trees' turns run in the hub's stop tree, before any run asks for a tree
    git.start(&tree);
    front.core.runs.set_git(Arc::new(git));
    front
        .core
        .runs
        .set_hooks(Arc::new(crate::runner::review::PlanHooks::default()));
    long.spawn("runner:tick", crate::runner::tick::run(front.clone()));
    long.spawn("supervisor:run", crate::supervisor::run(front.clone()));
    long.spawn("manager:run", crate::manager::run(front.clone()));
    #[cfg(feature = "test-hooks")]
    front.search.entities().idle_ms.store(
        args.embed_idle_ms.unwrap_or(0),
        std::sync::atomic::Ordering::SeqCst,
    );
    // after the test hub's quiet time is set: the task reads it once
    long.spawn("server:embed-step", embed_step(front.clone()));
    if let Some(watch) = exe_watch {
        long.spawn("idle:run", idle::run(front.clone(), watch));
    }
    // the stores that grow are bounded by settings: pruned once the start is done (the stores are open), then each day
    long.spawn("retention:run", crate::retention::run(front.clone()));
    for (l, s) in agents {
        tree.task("agent-accept", accept(l, front.clone(), s));
    }
    tracing::info!(
        pid = front.pid,
        commit = crate::version::commit(),
        "serving on {}",
        socket.display()
    );

    // `--parent-pid`, else `DRGNX_HUB_PARENT_PID` (the harness sets it): tests end a hub with their process
    let parent_pid = args.parent_pid.or_else(|| {
        env.vars
            .get("DRGNX_HUB_PARENT_PID")
            .and_then(|p| p.parse().ok())
            .filter(|p| *p > 0)
    });
    // the parent's end is an event (its pidfd): no look at it on an interval, on any clock
    let mut parent_gone = std::pin::pin!(async {
        match parent_pid.map(|p| (p, i32::try_from(p))) {
            Some((pid, Ok(raw))) => match draugr::exit::ended(raw, None).await {
                Ok(()) => pid,
                Err(e) => {
                    tracing::warn!(pid, "the parent process cannot be watched: {e}");
                    std::future::pending().await
                }
            },
            _ => std::future::pending().await,
        }
    });
    // a recording's `minutes` cap: the hub ends itself when they are over, on the hub's clock
    let record_minutes = crate::recording::caps().and_then(|c| c.minutes);
    let mut out_of_minutes = std::pin::pin!(async {
        match record_minutes {
            Some(m) => crate::clock::sleep(Duration::from_secs(m * 60)).await,
            None => std::future::pending().await,
        }
    });
    // the accept loop's beat (`Process`): its interval ticks inside the loop's `select!`, so a runtime that stops
    // running this task stops the beat
    let accept_beat = saman::beat::Beat::new(
        "accept",
        &["serve"],
        Duration::from_secs(1),
        saman::beat::Health::Process,
    );
    accept_beat.busy(0);
    // a task on the runtime: when it is late, the stall judge says whether the hub's code made it late
    accept_beat.set_runtime_bound(true);
    let mut accept_tick = crate::clock::real_interval(Duration::from_millis(250));
    let exit = loop {
        tokio::select! {
            a = listener.accept() => match a {
                Ok((stream, _)) => {
                    crate::stall::spawn(
                        "conn",
                        vaka::stacks::counted(conn::serve(stream, front.clone(), Socket::Main)),
                    );
                }
                Err(e) => {
                    // out of descriptors, for example: never a hot loop
                    tracing::warn!("accept failed: {e}");
                    // timer: deadline — one wait on an error path only (out of descriptors: no event says one is free), never an idle wake
                    crate::clock::sleep(Duration::from_millis(50)).await;
                }
            },
            // timer: peer-may-vanish — the accept loop's beat is how a runtime that stopped running this task is seen
            _ = accept_tick.tick() => accept_beat.tick(),
            how = front.stopped() => {
                tracing::info!(exit = how as u8, "shutdown or restart asked: stopping");
                break how;
            }
            () = &mut out_of_minutes => {
                tracing::info!(minutes = record_minutes, "the recording's minutes are over: stopping");
                break Exit::Stopped;
            }
            _ = term.recv() => {
                tracing::info!("SIGTERM: stopping");
                break Exit::Stopped;
            }
            _ = int.recv() => {
                tracing::info!("SIGINT: stopping");
                break Exit::Stopped;
            }
            pid = &mut parent_gone => {
                tracing::info!(parent = pid, "the parent process is gone: stopping");
                break Exit::Stopped;
            }
        }
    };
    drop(listener);
    // the stop began, whatever asked for it (a signal, the parent's end): the control thread starts its clock, tells the
    // service manager, and forces the end if it does not come in time
    stop.ask(exit == Exit::Restart);
    accept_beat.idle();
    // each stage of the end is logged with the time since the stop began, so a slow stop names its stage
    let began = crate::clock::real_now();
    let stage = |what: &str| {
        tracing::info!(ms = began.elapsed().as_millis() as u64, "stopping: {what}");
    };
    // a nightly copy running (or checked) is interrupted, its partial file removed: the stop never waits for one
    if let Some(g) = front.tools.graph() {
        g.pool.copies().interrupt_all();
    }
    // the hub's own sessions end with it (their rows, transcripts and queues stay for the next start)
    front.core.agents.shutdown().await;
    stage("the sessions ended");
    // the debug sessions stop (children first) and their adapters are reaped
    front.debug.shutdown().await;
    stage("the debug sessions ended");
    // `--test-sequencer`: what it still holds is written before the connections close
    #[cfg(feature = "test-hooks")]
    if let Some(seq) = crate::sequencer::current() {
        seq.end().await;
    }
    // the lock is still held: these are ours (the sessions' rows stay for the next start)
    front.mcp.unbind_all().await;
    sweep(&agent_paths, &socket, &cap_path).await;
    // nothing more is served: the clients hear the end now, before any wait below that can hang
    front.end_connections().await;
    stage("the connections closed");
    #[cfg(feature = "test-hooks")]
    if args.test_hold_stop {
        // the end waits here until SIGUSR2: an event the test sends once it has seen the hub wait, never a delay
        match signal(SignalKind::user_defined2()) {
            Ok(mut usr2) => {
                tracing::info!("stopping: held before the mark");
                usr2.recv().await;
            }
            Err(e) => {
                tracing::error!("--test-hold-stop: no SIGUSR2 handler, so nothing is held: {e}")
            }
        }
    }
    // the hub has stopped: `stop` is answered by this mark, while the lock stays held until the store's queue is
    // written (`ensure` waits for its release, so no second hub opens the store meanwhile)
    if let Err(e) = lock.mark_stopping() {
        tracing::warn!("cannot mark the lock {} stopping: {e}", lock.path.display());
    }
    #[cfg(feature = "test-hooks")]
    if args.test_hold_store {
        // the end is held on purpose until SIGUSR1: the stop's 10 s clock must not end it first (under load a test's
        // steps took longer, the hub was forced to end, released its lock and `ensure` started a second hub)
        stop.hold_the_clock();
    }
    // nothing serves and nothing is asked: the tree ends every owner, last started first: the tasks that write to a store
    // (their futures are dropped, and each is gone when it ends), so no write is queued behind a thread's stop and lost
    // with `Closed`; then the open projects with their code stores; the runners' queue with the local runner (a child
    // process) under it and its jobs.db connection; the process rows (they follow the children to their end and are made
    // equal to the live groups one last time, while runtime.db's thread is still open: a forced end leaves them, the next
    // start reaps them); last the four store threads, each after the write queued to it. The wait for a store has no
    // limit; a SIGTERM or SIGINT during it abandons it. One that came before the wait began (tokio holds it for the next
    // look) does not.
    let abandon = saman::Cancel::new();
    let ends = stop_tree(front.end(&abandon), &abandon, &mut term, &mut int).await;
    stage("the tree stopped");
    // each owner's end is in the log (one line each); a thread of the saman standard that still runs is named, so a leak
    // shows in the hub's own end
    tracing::info!(
        owners = ends.len(),
        threads = saman::live_threads().join(", "),
        "stop: the tree ended; the threads still running are named"
    );
    annall::done(
        crate::clock::blocking(move |b| control.remove_socket(b)).await,
        "server",
    );
    if exit == Exit::Restart && args.supervisor == Supervisor::SelfDetached {
        // nothing supervises this hub, so `main` executes the binary again: the lock stays held until the exec
        // closes it (every descriptor is close-on-exec), and the new image takes it
        tracing::info!(
            "restart: executing {} again",
            idle::start_exe().map_or_else(String::new, |p| p.display().to_string())
        );
        std::mem::forget(lock);
    } else {
        drop(lock);
    }
    // the log's last lines are in its file before the process can end: its worker thread does not keep the process
    // alive, and the appender's own guard waits 100 ms at most (the wait here is for the worker's writes)
    annall::done(crate::clock::blocking(annall::daily::flush).await, "server");
    exit
}

/// The process made not dumpable, before it holds a key (design §6.2): no core file, and no other process of the user
/// may `ptrace` it or read its memory.  Linux and Android: `PR_SET_DUMPABLE 0`; macOS: `PT_DENY_ATTACH` (it fails
/// when the process was started under a debugger or tracer); elsewhere nothing can be done.  An `Err` says why: the hub
/// then serves, but refuses every key (`Gate::set_hardened`, fail closed), and `status`/`doctor` say so; a service
/// does not start (`service_child::run`).
///
/// The runtime's workers run already: the kernel's files about them that the stall judge reads cannot be opened after this,
/// so they are opened here, just before (`saman::stall::keep_kernel_files`).
pub fn harden() -> villa::Result<()> {
    saman::stall::keep_kernel_files();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .map_err(|e| {
                villa::Error::invalid(format!("cannot make the process not dumpable: {e}"))
            })
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: PT_DENY_ATTACH takes no address or data
        let denied = unsafe { libc::ptrace(libc::PT_DENY_ATTACH, 0, std::ptr::null_mut(), 0) };
        if denied != 0 {
            Err(villa::Error::invalid(format!(
                "cannot deny debuggers the process: {}",
                std::io::Error::last_os_error()
            )))
        } else {
            Ok(())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    {
        Err(villa::Error::io(
            "this platform cannot keep other processes out of the process's memory",
        ))
    }
}

/// One round of `control:publish`: the session count goes to `status`. A locked session table keeps the last count in
/// SESSIONS: this runtime worker never waits for the lock's holder.
pub(crate) fn publish_once(f: &Front, p: &vaka::control::Published, sessions: &mut usize) {
    *sessions = f.mcp.sessions_now().unwrap_or(*sessions);
    p.publish(*sessions);
}

/// A child process the supervisor put down (its restarts in the window are used) reaches the clients as a `notice`
/// event too, once.
pub(crate) fn install_child_notice_sink(front: &Arc<Front>) {
    let front = Arc::downgrade(front);
    saman::supervise::set_notice_sink(Arc::new(move |child, text| {
        if let Some(f) = front.upgrade() {
            f.broadcast(
                "notice",
                serde_json::json!({
                    "source": "hub",
                    "level": "warn",
                    "key": format!("child-down:{child}"),
                    "life": "condition",
                    "text": crate::services::down_notice(child, text),
                }),
            );
        }
    }));
}

/// One beat of the hub's timer: the lifecycles' bounds, then the weekly memory check (it runs only when a week has
/// passed since its last run).
pub(crate) async fn beat(front: &Arc<Front>) {
    lifecycle_bounds(front).await;
    crate::memory::weekly(front).await;
}

/// The lifecycles' bounds that passed fire (`norn::lifecycle::on_start`), read from the store; a pass with nothing due
/// writes nothing.
async fn lifecycle_bounds(front: &Front) {
    let at = crate::clock::wall_secs();
    let due = front
        .writer
        .db
        .read(move |c| Ok(norn::lifecycle::due(c, at)?))
        .await;
    match due {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!("the lifecycles' bounds were not read: {e:?}");
            return;
        }
    }
    let caller = crate::dispatch::Caller {
        class: runstav::registry::Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    match front
        .writer
        .write(&caller, "lifecycle/bounds", move |tx| {
            Ok(norn::lifecycle::on_start(tx, at).map_err(urdr::graph::WriteError::from)?)
        })
        .await
    {
        Ok(n) if n > 0 => tracing::info!("{n} lifecycle bounds fired"),
        Ok(_) => {}
        Err(e) => tracing::warn!("the lifecycles' bounds did not fire: {e:?}"),
    }
}

/// The hub's stop STOPPING (the front's end, or a tree's stop, both given ABANDON): every owner ended, last started first.
/// A SIGTERM or SIGINT (TERM, INT) during the stop cuts ABANDON: what it still waits for (a store's queue, which has no
/// limit) ends `Abandoned`, logged at the user's request, and the process ends without it. One that came before the stop
/// began (tokio holds it for the next look) does not.
async fn stop_tree(
    stopping: impl std::future::Future<Output = std::sync::Arc<saman::tree::Ends>>,
    abandon: &saman::Cancel,
    term: &mut Signal,
    int: &mut Signal,
) -> std::sync::Arc<saman::tree::Ends> {
    for s in [&mut *term, &mut *int] {
        std::future::poll_fn(|cx| {
            while let std::task::Poll::Ready(Some(())) = s.poll_recv(cx) {}
            std::task::Poll::Ready(())
        })
        .await;
    }
    let mut stopping = std::pin::pin!(stopping);
    tokio::select! {
        ends = &mut stopping => ends,
        _ = term.recv() => {
            tracing::error!("SIGTERM: what the stop still waits for is abandoned at the user's request");
            abandon.cancel();
            stopping.await
        }
        _ = int.recv() => {
            tracing::error!("SIGINT: what the stop still waits for is abandoned at the user's request");
            abandon.cancel();
            stopping.await
        }
    }
}

/// The start's phases, each in the log with the time it took and the time since the start began (`start: WHAT`): a start
/// that is slow names its step, and the update's check and a client that waits for the hub can be set against it.
struct Phases {
    begun: stund::real::Instant,
    last: stund::real::Instant,
}

impl Phases {
    fn begin() -> Phases {
        let now = crate::clock::real_now();
        Phases {
            begun: now,
            last: now,
        }
    }

    /// The phase WHAT begins now: one log line (`start: begin WHAT`), so a client that waits for the hub sees its progress
    /// before the phase ends (`kvedja::start_wait` counts the `start:` lines).
    fn starting(&self, what: &str) {
        let since = crate::clock::real_now().saturating_duration_since(self.begun);
        tracing::info!(
            total_ms = u64::try_from(since.as_millis()).unwrap_or(u64::MAX),
            "start: begin {what}"
        );
    }

    /// The phase WHAT ended now.
    fn done(&mut self, what: &str) {
        let now = crate::clock::real_now();
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            ms = ms(now.saturating_duration_since(self.last)),
            total_ms = ms(now.saturating_duration_since(self.begun)),
            "start: {what}"
        );
        self.last = now;
    }
}

/// The hub's long-lived tasks: each is an owner of the hub's tree (it has no stop of its own, and none that a drop could
/// run), ended with the hub's stop before the stores' threads, so none queues a write behind a stop.
struct Long(Tree);

impl Long {
    /// F as a task named NAME.
    fn spawn<F>(&self, name: &'static str, f: F)
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        crate::clock::spawn_in(&self.0, name, f);
    }
}

/// What a store thread runs now: the place its request was asked from and for how long (none: nothing, or unknown).
type RunningNow = Box<dyn Fn() -> Option<(String, Duration)> + Send + Sync>;

/// The store thread NAME as an owner of STORES (`Kind::Store`: it writes what is queued to it first, so no write is
/// dropped, and the wait has no limit but a note every 5 s). QUEUED reads how much it still has queued and RUNNING what
/// it runs now: the note and a stuck end name them. STOPPER is what the forced end of the control thread runs, and STOP
/// asks the thread to end and joins it (it blocks: the tree runs it off the runtime).
fn store_owner(
    stores: &Tree,
    name: &'static str,
    stopper: urdr::Stopper,
    running: Option<RunningNow>,
    queued: impl Fn() -> usize + Send + Sync + 'static,
    stop: impl FnOnce(&saman::Blocking) + Send + 'static,
) {
    let spec = Spec::new(name, Kind::Store).forced(stopper).state(move || {
        let now = running
            .as_ref()
            .and_then(|r| r())
            .map_or_else(String::new, |(at, age)| {
                format!(", running the request from {at} for {} ms", age.as_millis())
            });
        format!("{} more queued{now}", queued())
    });
    stores.blocking(spec, stop);
}

/// `--test-hold-store` (test-hooks): runtime.db's thread runs a job that holds it until the hub gets SIGUSR1, and one
/// write (meta `test-hold-store` = `written`) is queued behind it; returns once both are in place.
#[cfg(feature = "test-hooks")]
async fn hold_store(db: &urdr::Handle) {
    let Ok(mut usr1) = signal(SignalKind::user_defined1()) else {
        tracing::error!("--test-hold-store: no SIGUSR1 handler, so nothing is held");
        return;
    };
    let (held, holding) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    // the hold is the owner thread's own job (a read on a reader thread would hold none)
    let h = db.on_owner();
    crate::clock::spawn("server:hold-store", async move {
        annall::done(
            h.read(move |_| {
                annall::done(held.send(()), "held send");
                // only SIGUSR1 releases it: a runtime that ends (the sender dropped) leaves it held, as a hung job
                // the store's own thread, which no runtime owns: it takes its token here
                if saman::entry(|b| saman::recv(b, &released)).is_ok_and(|r| r.is_err()) {
                    loop {
                        std::thread::park();
                    }
                }
                Ok(())
            })
            .await,
            "held send",
        );
    });
    annall::done(holding.await, "server");
    // queued now, behind the job holding the thread: its first poll sends it on the channel
    let h = db.clone();
    let mut queued = Box::pin(async move {
        annall::done(
            h.write(|c| {
                c.execute(
                    "insert or replace into meta(key, value) values ('test-hold-store', 'written')",
                    [],
                )?;
                Ok(())
            })
            .await,
            "server",
        );
    });
    let done =
        std::future::poll_fn(|cx| std::task::Poll::Ready(queued.as_mut().poll(cx).is_ready()))
            .await;
    if !done {
        crate::clock::spawn("server:hold-store", queued);
    }
    crate::clock::spawn("server:hold-store", async move {
        usr1.recv().await;
        annall::done(release.send(()), "release send");
    });
}

/// Accept on an agent socket for as long as the hub serves.
async fn accept(listener: UnixListener, front: Arc<Front>, socket: Socket) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                crate::stall::spawn(
                    "conn",
                    vaka::stacks::counted(conn::serve(stream, front.clone(), socket.clone())),
                );
            }
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                // nothing announces that descriptors are free again: a stated schedule, not an event wait
                stund::Schedule::every(
                    "an accept failed: descriptors may be exhausted",
                    Duration::from_millis(50),
                )
                .next()
                .await;
            }
        }
    }
}

/// The store at start (Urdr Task 11): the data dir made when missing, the graph writer spawned on `<data>/work.db` with
/// the opening rule (`norn::schema`: a missing file made whole; a file of another schema deleted first, no migrations
/// before launch), and its first answer waited for, so the file is made before the first request; then the
/// coordination store on the same file, and the graph store the tools use (a read pool, the deny-list).  A file that
/// could not be made is no reason not to start: writes answer its text, `status.store` and the doctor say why.
async fn open_store(
    env: &Env,
    bus: straumr::Bus,
    lane: &Arc<urdr::Reopen>,
    stores: &Stores,
    disks: &urdr::disk::Disks,
    group: usize,
) -> Result<
    (
        urdr::graph::Writer,
        verk::GraphStore,
        norn::store::CoordDb,
        PathBuf,
    ),
    String,
> {
    let data = paths::data_dir(env);
    // made 0700 when missing; one that is there (perhaps a link the user made) is used as it is
    let made = data.clone();
    crate::clock::blocking(move |_b| {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(made)
    })
    .await
    .map_err(|e| format!("{}: {e}", data.display()))?
    .map_err(|e| format!("{}: {e}", data.display()))?;
    let home = env
        .vars
        .get(stig::HOME_VAR)
        .filter(|h| Path::new(h).is_absolute())
        .map(PathBuf::from)
        .ok_or("HOME is not set to an absolute path: the personal-notes deny-list needs it")?;
    let config = paths::config_dir(env);
    let (backup, at) = (data.join("backup"), stores.clone());
    let path = crate::clock::blocking(move |b| {
        crate::backup_timer::seed(b, &backup);
        at.to_open(b, StoreKind::Work)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let mut guard = urdr::graph::guard::Guard::default();
    norn::grants::register(&mut guard);
    let opts = urdr::graph::WriterOpts {
        guard: Arc::new(guard),
        bus: Some(bus),
        max_batch: group,
        // work.db's store joins the hub's disks: its disk's pressure is one state with the hub's other stores
        disks: Some(disks.clone()),
        // a group of work.db that stands still stops the hub's work: the watchdog says `degraded`, it holds no ping
        health: saman::beat::Health::Service,
        data: Some(data),
        must_exist: stores.must_exist(StoreKind::Work),
    };
    // the open (the lease, the rule, the start's give-back) reads and writes the store's file: on a blocking thread, and
    // whole when `spawn` returns
    let at = path.clone();
    let (writer, handle) = crate::clock::blocking(move |b| {
        let rule = norn::schema::open_rule_of(b, &at, opts.must_exist);
        urdr::graph::Writer::spawn(b, &at, opts, rule)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    match handle.state() {
        urdr::StoreState::Ready => {
            tracing::info!(schema = handle.status().schema, "work.db is open")
        }
        other => tracing::warn!("work.db is not open for writing: {other:?}"),
    }
    // the list reads the personal-notes entries: on a blocking thread
    let at_home = home.clone();
    let deny = crate::clock::blocking(move |b| norn::deny::SharedDeny::load(b, &at_home, &config))
        .await
        .map_err(|e| e.to_string())?;
    let graph = verk::GraphStore {
        writer: handle.clone(),
        pool: urdr::graph::ReadPool::on(Arc::clone(lane)),
        deny,
    };
    let db = norn::store::CoordDb::with_lane(handle, Arc::clone(lane));
    Ok((writer, graph, db, home))
}

/// work.db's `instance` and `rebuilt` into `status.store`; a read that fails keeps the last ones.
async fn note_store_marks(front: &Front) {
    if let (Ok(instance), Ok(rebuilt)) = (
        front.work_db.meta("instance").await,
        front.work_db.meta("rebuilt").await,
    ) {
        front.note_store_marks(crate::front::StoreMarks { instance, rebuilt });
    }
}

/// The user's deny list follows its files with no question asked: a look at the start and at each word of the config folder
/// (the OS's word, [`crate::dirwatch`]). A task of its own, so nothing that waits for a store holds it. No door waits for it:
/// each one makes its own look. A list that it brings in force is an event ([`norn::deny::SharedDeny::changes`]).
async fn watch_deny_list(deny: norn::deny::SharedDeny, config: PathBuf) {
    let mut folder = crate::dirwatch::FolderWatch::new(config);
    loop {
        // the watch before the look, so a save between the two is a word
        folder.aim().await;
        if let Some(why) = deny.look().await.failed() {
            tracing::warn!("the personal-notes files are not read: {why}");
        }
        folder.changed().await;
    }
}

/// work.db's schema, when its folder changed (the OS's word, [`crate::dirwatch`]; a folder that is not there yet is heard of
/// when it is made) or another deny list came in force, and once at the start: read-only while it is newer than this hub's.
/// A read that fails keeps the last state.  The writer looks at the file too (opened when it is there, again when it was replaced), and says whether it has a new version
/// ([`urdr::graph::WriterHandle::moved`]): only then the readers of the graph are woken, and the `events` broadcaster
/// sends what another process wrote meanwhile.  The nightly copy waits for its own time
/// ([`backup_timer::next_wait_secs`]), once.
async fn watch_schema(front: Arc<Front>, shots: crate::clock::Shots) {
    let mut privacy = norn::privacy::Watch::default();
    // told by the nightly copy's task when it ends: the schedule is looked at again
    let copied = Arc::new(tokio::sync::Notify::new());
    let mut files = front
        .writer
        .db
        .graph_writer()
        .and_then(|w| w.path().parent().map(Path::to_path_buf))
        .map(crate::dirwatch::FolderWatch::new);
    let mut listed = front.tools.graph().map(|g| g.deny.words());
    // the first look is the start's, and tells the readers
    let mut graph_changed = true;
    loop {
        // the watch before the look. A folder that is not there or cannot be watched ends nothing: the nightly copy waits
        // for its time, not for a folder
        if let Some(w) = &mut files {
            w.aim().await;
        }
        // before the list is asked for: one that comes from now on is a word
        if let Some(listed) = &mut listed {
            listed.mark_unchanged();
        }
        // the graph writer first: a store that is not open runs its opening rule again (a replaced file is opened again by
        // the store itself, at the start of its next group)
        if let Some(w) = front.writer.db.graph_writer()
            && w.state() != urdr::StoreState::Ready
            && !w.open_again().await
        {
            tracing::debug!("work.db is not open for writing after a change of its folder");
        }
        match front.work_db.schema().await {
            Ok(n) => front.set_schema(n),
            Err(e) => tracing::warn!("cannot read work.db's schema: {e}"),
        }
        note_store_marks(&front).await;
        // the records follow the list in force (norn::privacy). It was in force before this, and never waits for the store
        if let Some(g) = front.tools.graph()
            && let Some(r) = norn::privacy::tick(&mut privacy, &g.deny, |list| {
                let (lane, db) = (front.core.records.lane(), &front.writer.db);
                stjorn::records::mirror::apply_privacy(lane, db, &g.writer, list)
            })
            .await
        {
            tracing::info!(
                added = r.added.len(),
                removed = r.removed.len(),
                excised = r.excised,
                "the personal-notes files changed: {}",
                r.notice.as_deref().unwrap_or_default()
            );
            // said to every editor, whoever changed the files (any process of the user's can: M9b2-11)
            if let Some(text) = r.notice {
                front.broadcast(
                    "notice",
                    serde_json::json!({"source": "hub", "level": "warning", "key": "privacy-opt-ins",
                                       "life": "event", "text": text}),
                );
            }
            front.writer.signals.notify_soon();
        }
        let wait = nightly_backup(&front, &shots, &copied);
        // the folder's word says that something was written there, a checkpoint too; the store says whether the graph has
        // a version that no look has seen (another process's commit, or one of this hub that told nobody). Only then every
        // reader of the graph looks again: a reader that woke for less would wake itself by what it writes
        if graph_changed
            && match front.writer.db.graph_writer() {
                Some(w) => w.moved().await,
                None => true,
            }
        {
            front.writer.signals.outside();
        }
        tokio::select! {
            () = told(&mut files) => graph_changed = true,
            // no row of the graph changed, so no reader of it looks again
            () = another(&mut listed) => graph_changed = false,
            () = copied.notified() => graph_changed = false,
            () = until(wait) => graph_changed = false,
        }
    }
}

/// Waits for a word of W (for ever when there is no folder to watch).
async fn told(w: &mut Option<crate::dirwatch::FolderWatch>) {
    match w {
        Some(w) => w.changed().await,
        None => std::future::pending().await,
    }
}

/// Waits for another list of LISTED (for ever when the hub has none).
async fn another(listed: &mut Option<tokio::sync::watch::Receiver<u64>>) {
    if let Some(listed) = listed
        && listed.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

/// Wait SECS (for ever when none): the one wait of the nightly copy's schedule.
async fn until(secs: Option<u64>) {
    match secs {
        // timer: user-schedule — the nightly copy's time (03:00 local, the settle time, the retry gap); nothing announces it
        Some(s) => crate::clock::sleep(Duration::from_secs(s)).await,
        None => std::future::pending().await,
    }
}

/// The entity embedder (`embed`): the owner of [`muninn::embed::Driver`]. It sleeps until an event or the driver's one
/// deadline ([`muninn::embed::Driver::next_in`]), and runs one step at a time. A text only starts the quiet minute over; a
/// step is for a chain that may have moved, Retry now, a round that is due or a down embedder whose wait is over.
async fn embed_step(front: Arc<Front>) {
    let Some((writer, deny)) = front
        .tools
        .graph()
        .map(|g| (g.writer.clone(), g.deny.clone()))
    else {
        return;
    };
    let shared = front.search.entities().clone();
    let (mut state, mut texts) = (writer.state_watch(), writer.texts_watch());
    let mut lists = deny.words();
    let mut driver = muninn::embed::Driver::new(crate::clock::now());
    match shared.idle_ms.load(std::sync::atomic::Ordering::SeqCst) {
        0 => {}
        ms => driver = driver.with_idle(Duration::from_millis(ms)),
    }
    loop {
        // no step while the store is not ready: its opening is the event
        if state
            .wait_for(|s| *s == urdr::StoreState::Ready)
            .await
            .is_err()
        {
            return;
        }
        let now = crate::clock::now();
        driver.heard(*texts.borrow_and_update(), now);
        // seen before the driver reads the list: one that comes after it wakes the wait below
        lists.mark_unchanged();
        let next = driver.next_in(now, &deny);
        tokio::select! {
            changed = state.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            changed = texts.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            // no round runs while the user's deny file has a problem or a look gives no answer: the list, or the answer, that
            // comes after it is the event
            changed = lists.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            () = shared.told() => {}
            () = embed_due(next) => {}
        }
        let count = *texts.borrow();
        embed_round(&front, &shared, &mut driver, &deny, count).await;
    }
}

/// Waits LEFT (for ever when none): the embedder's one deadline.
async fn embed_due(left: Option<Duration>) {
    match left {
        Some(Duration::ZERO) => {}
        // timer: peer-may-vanish — the end of the quiet minute is the absence of an event, and a server that was down
        // does not say that it is back; a one-shot, set again after each event
        Some(left) => crate::clock::sleep(left).await,
        None => std::future::pending().await,
    }
}

/// The id of the embedder's Notices row.
const EMBED_NOTICE: &str = "embed-chain";

/// One step of DRIVER over the embed role's chain in the user's order ([`muninn::embed::ordered`]), with TEXTS the store's
/// count of texts: it probes the down embedders whose backoff is over and runs a round after a quiet minute while one
/// answers.  Each change of state is one log line, and the Notices row follows the chain.  It never starts a provider;
/// the local engine (MP-17), a process of the hub's own, starts when the chain asks it for vectors, once its download was
/// consented.
async fn embed_round(
    front: &Arc<Front>,
    shared: &muninn::embed::Shared,
    driver: &mut muninn::embed::Driver,
    deny: &norn::deny::SharedDeny,
    texts: u64,
) {
    let retry = shared.take_retry();
    let entries = crate::front::index::embed_entries(front).await;
    let now = crate::clock::now();
    if retry {
        driver.retry_now(now);
    }
    let each: Vec<&dyn muninn::embed::RecordEmbedder> =
        entries.iter().map(|(_, e)| e.as_ref()).collect();
    let labels: Vec<muninn::embed::Label> = entries.iter().map(|(l, _)| l.clone()).collect();
    // the engine counts what this round asks under the entities' name
    let step = muninn::search::engine::as_caller(
        "entities",
        driver.step(&front.writer.db, &each, deny, texts, now),
    )
    .await;
    for c in &step.changes {
        match c {
            muninn::embed::Change::Down { model, why } => {
                tracing::warn!(model, "the embedder is down, backing off: {why}");
            }
            muninn::embed::Change::Up { model } => {
                tracing::info!(model, "the embedder answers again");
            }
        }
    }
    match &step.outcome {
        Some(muninn::embed::Outcome::Filled { embedded, denied }) => {
            tracing::info!(embedded, denied, "entity vectors made");
        }
        Some(muninn::embed::Outcome::Stopped { embedded, why }) => {
            tracing::warn!(embedded, "an entity round stopped: {why}");
        }
        Some(muninn::embed::Outcome::Nothing) | None => {}
    }
    let chain = driver.chain();
    {
        let mut view = saman::lock(&shared.view);
        *view = labels
            .iter()
            .filter_map(|l| {
                let h = chain.entries().iter().find(|(m, _)| *m == l.model)?;
                Some((l.clone(), h.1.clone()))
            })
            .collect();
    }
    if let Some(text) = driver.notice(&labels) {
        let notice = match text {
            Some(text) => serde_json::json!({
                "source": "hub", "level": "warning", "key": EMBED_NOTICE, "life": "condition",
                "text": text, "command": "search-embed-settings", "actions": [{"id": "search-embed-retry"}]}),
            None => serde_json::json!({
                "source": "hub", "level": "info", "key": EMBED_NOTICE, "life": "condition",
                "text": "Embeddings: the chain answers", "clear": true}),
        };
        front.broadcast("notice", notice);
    }
}

/// The nightly backup (`backup_timer`): at 03:00 local time, or at the first look after a missed one, once the store
/// is open and ready and no excise runs.  The copy runs on its own task, which tells DONE when it ends. The seconds to
/// wait before the next look at the schedule, when only the clock can change the answer; none when an event (the
/// store opening, the copy's end, a file change) will bring the next look.
fn nightly_backup(
    front: &Front,
    shots: &crate::clock::Shots,
    done: &Arc<tokio::sync::Notify>,
) -> Option<u64> {
    let g = front.tools.graph()?;
    let ready = g.writer.state() == urdr::StoreState::Ready;
    let now = crate::clock::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if !ready {
        return None;
    }
    if crate::backup_timer::due_at(now) {
        if !crate::backup_timer::begin() {
            // a copy or an excise runs: its end is the next look
            return None;
        }
        let g = g.clone();
        let db = front.writer.db.clone();
        let settings = front.settings.clone();
        let done = done.clone();
        shots.spawn(
            "server:backup",
            crate::backup_timer::guarded(async move {
                crate::graph::run_backup(&g, &settings).await;
                // the copy is kept first; then the stages of old runs go
                if let Err(e) = crate::records::runs::compact_runs(&db, 90).await {
                    tracing::warn!("the nightly run compaction failed: {e}");
                }
                done.notify_one();
            }),
        );
        return None;
    }
    Some(crate::backup_timer::next_wait_secs(now))
}

/// Under the lock: agent socket A at `hub.sock` in its session dir, `<socket dir>/s/SID/` (`paths::make_session_dir`:
/// each level private and checked; a stale socket removed, the socket 0600).  The session dir, which the stop removes.
fn bind_agent(
    b: &saman::Blocking,
    env: &Env,
    socket: &Path,
    a: &AgentSocket,
) -> villa::Result<(PathBuf, UnixListener, Socket)> {
    let dir = paths::make_session_dir(b, env, socket, &a.sid)
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let path = dir.join(paths::SESSION_HUB_SOCKET);
    match eitri::fs::remove_file(b, &path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(villa::Error::io(format!(
                "cannot remove the stale socket {}: {e}",
                path.display()
            )));
        }
        _ => {}
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| villa::Error::invalid(format!("cannot bind {}: {e}", path.display())))?;
    eitri::fs::set_permissions(b, &path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| villa::Error::io(format!("cannot chmod {}: {e}", path.display())))?;
    tracing::info!(sid = a.sid, "agent socket {}", path.display());
    let s = Socket::Agent {
        sid: a.sid.clone(),
        job: a.job.clone(),
    };
    Ok((dir, listener, s))
}

/// The start's end by an error: the session dirs and the socket and cap files this hub made, removed in one run of the
/// files class.
async fn sweep(dirs: &[PathBuf], socket: &Path, cap: &Path) {
    let (dirs, socket, cap) = (dirs.to_vec(), socket.to_path_buf(), cap.to_path_buf());
    annall::done(
        crate::clock::blocking(move |b| {
            remove_all(b, &dirs);
            remove(b, &socket, &cap);
        })
        .await,
        "server",
    );
}

/// The session dirs this hub made, with what is in them (under the lock: they are ours).
fn remove_all(b: &saman::Blocking, dirs: &[PathBuf]) {
    for f in dirs {
        match eitri::fs::remove_dir_all(b, f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("cannot remove {}: {e}", f.display());
            }
            _ => {}
        }
    }
}

/// One blocking step of the start (a store opened, a file written, a socket bound) on a blocking thread; its error as
/// text, for the "cannot start" line.
async fn step<R, E>(
    f: impl FnOnce(&saman::Blocking) -> Result<R, E> + Send + 'static,
) -> Result<R, String>
where
    R: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    match crate::clock::blocking(f).await {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// The stores that this hub serves. A state file that names another version as current is a refusal: this program does
/// not serve those stores, and `drgnx ensure` starts the one that does.
fn served_stores(
    b: &saman::Blocking,
    env: &Env,
    hub_dir: std::path::PathBuf,
) -> villa::Result<Stores> {
    let data = paths::data_dir(env);
    let own = runstav::install::version_id(crate::version::commit(), crate::version::build_id());
    // a test that gives the numbers runs this build over an install whose record names versions it never built
    #[cfg(feature = "test-hooks")]
    let given = env.get(runstav::stores::TEST_NUMBERS).is_some();
    #[cfg(not(feature = "test-hooks"))]
    let given = false;
    if !given && let Some(state) = runstav::install::read(b, &data)? {
        state.serves(&own)?;
    }
    Ok(Stores::at(data, hub_dir, Numbers::of_install(b, env)?))
}

/// Under the lock: the stale socket removed, the cap written, the socket bound and made 0600.
fn bind(b: &saman::Blocking, socket: &Path, cap_path: &Path) -> villa::Result<(UnixListener, Cap)> {
    match eitri::fs::remove_file(b, socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(villa::Error::io(format!(
                "cannot remove the stale socket {}: {e}",
                socket.display()
            )));
        }
        _ => {}
    }
    let cap = Cap::generate().map_err(|e| villa::Error::invalid(format!("no cap: {e}")))?;
    write_private(b, cap_path, cap.expose().as_bytes())
        .map_err(|e| villa::Error::invalid(format!("cannot write {}: {e}", cap_path.display())))?;
    let listener = UnixListener::bind(socket)
        .map_err(|e| villa::Error::invalid(format!("cannot bind {}: {e}", socket.display())))?;
    eitri::fs::set_permissions(b, socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| villa::Error::io(format!("cannot chmod {}: {e}", socket.display())))?;
    Ok((listener, cap))
}

/// FILE replaced by TEXT atomically: a temporary file beside it (0600 from the start, never a link), then a rename.
fn write_private(b: &saman::Blocking, file: &Path, text: &[u8]) -> std::io::Result<()> {
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(name);
    annall::done(eitri::fs::remove_file(b, &tmp), "std::fs::remove_file");
    let written = (|| {
        let mut f = eitri::create_exclusive(b, &tmp, 0o600).map_err(std::io::Error::from)?;
        f.write_all(text)?;
        eitri::sync::file(b, &f)?;
        eitri::fs::rename(b, &tmp, file)
    })();
    if written.is_err() {
        annall::done(eitri::fs::remove_file(b, &tmp), "std::fs::remove_file");
    }
    written
}

fn remove(b: &saman::Blocking, socket: &Path, cap: &Path) {
    for f in [socket, cap] {
        match eitri::fs::remove_file(b, f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("cannot remove {}: {e}", f.display());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether this process has `CAP_SYS_PTRACE` (bit 19 of `CapEff`), which reads a non-dumpable process anyway.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn has_cap_sys_ptrace(b: &saman::Blocking) -> bool {
        eitri::fs::read_to_string(b, "/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("CapEff:"))
                    .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
            })
            .is_some_and(|caps| caps & (1 << 19) != 0)
    }

    /// `harden` runs in a forked child, which reports `PR_GET_DUMPABLE` over a pipe: this test binary stays dumpable
    /// (review S6).  With `CAP_SYS_PTRACE` here, the child's view of itself is still checked; the parent's look at the
    /// child's `/proc/PID/exe` (refused for a non-dumpable process) is skipped, with the reason.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn the_hub_is_not_dumpable() {
        saman::entry(|b| {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        // opened here, so that `harden` in the child has none to open
        saman::stall::keep_kernel_files();
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: a two-int array, as pipe(2) takes
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the child calls only async-signal-safe functions (prctl, write, pause) until it is killed
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            annall::done(harden(), "harden"); // what it did is read back below
            // SAFETY: prctl(PR_GET_DUMPABLE) takes no pointer
            let d = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) } as u8;
            // SAFETY: one byte from a live buffer to the pipe's write end
            unsafe { libc::write(fds[1], (&raw const d).cast(), 1) };
            // wait for the parent to look at us: it kills us after (reading the pipe would take back our own byte)
            loop {
                // SAFETY: pause(2) takes nothing and is async-signal-safe
                unsafe { libc::pause() };
            }
        }
        // the child is killed and reaped however the test ends, a failed assertion below included: a child left in
        // pause() would hold the test's output open, and the run would never end
        struct Reap(libc::pid_t);
        impl Drop for Reap {
            fn drop(&mut self) {
                // SAFETY: SIGKILL to our own child (blocked in pause), then waitpid on it
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    libc::waitpid(self.0, std::ptr::null_mut(), 0);
                }
            }
        }
        let child = Reap(pid);
        // SAFETY: the parent owns its copies of both ends
        let (mut r, w) = unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        };
        let mut d = [9u8; 1];
        r.read_exact(&mut d).unwrap();
        assert_eq!(d[0], 0, "the child is not dumpable after harden");
        if has_cap_sys_ptrace(b) {
            annall::err_line(
                "skipped: CAP_SYS_PTRACE is effective here, so /proc/PID/exe of a non-dumpable process reads",
            );
        } else {
            assert!(
                eitri::fs::read_link(b, format!("/proc/{pid}/exe")).is_err(),
                "another process reads the hub's /proc/PID/exe"
            );
        }
        drop((r, w));
        drop(child);
        // and this test binary is still dumpable
        // SAFETY: prctl(PR_GET_DUMPABLE) takes no pointer
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }, 1);
    }).unwrap();
    }

    /// The stall judge must know the call that a held worker is in, and a hardened process cannot open the kernel's file that
    /// says it: `harden` opens it before. The text of the call has no address and none of its arguments.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hardened_process_still_knows_the_call_a_thread_waits_in() {
        use saman::stall::{Syscall, call_words, pc_present, syscall_of};
        /// This test's process is dumpable again when it ends.
        struct Dumpable;
        impl Drop for Dumpable {
            fn drop(&mut self) {
                let again = rustix::process::set_dumpable_behavior(
                    rustix::process::DumpableBehavior::Dumpable,
                );
                annall::done(again, "dumpable again");
            }
        }
        saman::entry(|b| {
            let (says, said) = std::sync::mpsc::channel();
            let (free, freed) = std::sync::mpsc::channel::<()>();
            let waiter = saman::spawn_thread("test-waits", move |b| {
                let tid = i64::from(rustix::thread::gettid().as_raw_nonzero().get());
                says.send(tid).unwrap();
                annall::done(saman::recv(b, &freed), "the test's end");
            })
            .unwrap();
            let tid = saman::recv(b, &said).unwrap();
            let _dumpable = Dumpable;
            harden().unwrap();
            if has_cap_sys_ptrace(b) {
                annall::err_line("CAP_SYS_PTRACE is effective here: the files can open anyway");
            } else {
                let late = eitri::fs::read_to_string(b, format!("/proc/self/task/{tid}/syscall"));
                assert!(late.is_err(), "the file opens in a hardened process");
            }
            assert!(syscall_of(tid).is_some(), "the call is not known");
            skuld::wait_until("the thread asleep in its call", 30, || {
                matches!(syscall_of(tid), Some(Syscall::In(_))).then_some(())
            });
            let words = call_words(tid);
            assert!(words.parse::<i64>().is_ok(), "more than the call: {words}");
            assert_eq!(pc_present(harden as *const () as usize as u64), Some(true));
            free.send(()).unwrap();
            saman::join(b, waiter).unwrap();
        })
        .unwrap();
    }

    /// The long-lived tasks end before the stores' threads stop: what a task holds (here a clone of an `Arc`) is dropped
    /// when `stop` returns, so a task that waits on a store never queues a write behind the stop.
    #[test]
    fn stopping_the_long_lived_tasks_drops_what_each_holds() {
        saman::block_on_current(async move {
            let held = Arc::new(());
            let tree = Tree::strict("test", Mode::InOrder);
            let long = Long(tree.clone());
            let mine = held.clone();
            long.spawn("test:long", async move {
                let _kept = mine;
                std::future::pending::<()>().await
            });
            // a task that ended on its own before the stop is no error
            long.spawn("test:short", async {});
            assert_eq!(Arc::strong_count(&held), 2, "the task holds its clone");
            let ends = tree.stop(&saman::Cancel::new()).await;
            assert!(ends.iter().all(|(_, e)| e.is_clean()), "{ends:?}");
            assert_eq!(Arc::strong_count(&held), 1, "the task is gone");
        })
    }

    /// The dump knows the runners queue through its port only: what a real queue's owner does, and the frames the queue
    /// was given, are in the dump's file.
    #[test]
    fn the_dump_reads_the_queue_through_its_port() {
        use crate::front::DumpedQueue;
        use leidangr::runners::link::LinkEvent;
        use leidangr::runners::local::{Admission, LocalRunner};
        use leidangr::runners::queue::{Queue, QueueCfg};
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (queue, _events) = Queue::for_test(
                b,
                QueueCfg {
                    hub_id: "hub".into(),
                    exec_root: dir.path().join("exec"),
                    local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                    store: dir.path().join("jobs.db"),
                    store_must_exist: false,
                    disks: urdr::disk::Disks::default(),
                },
            );
            saman::block_on_current(async {
                queue
                    .restore_owned(Default::default(), Default::default())
                    .await
                    .unwrap();
            });
            queue.on_link(
                LinkEvent::Frame {
                    runner: "r1".into(),
                    link: 1,
                    frame: hofr::Frame::ItemFree {
                        item: "import:for-the-dump".into(),
                    },
                },
                100,
            );
            let source = (*queue).clone();
            vaka::stacks::set_queue(Arc::new(move || {
                Some(Arc::new(DumpedQueue(source.clone())))
            }));
            let path = vaka::stacks::dump_to(
                b,
                dir.path(),
                "test-build",
                &vaka::stacks::parts(),
                Duration::from_secs(5),
            )
            .unwrap();
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            // any number: an answer of the store can still be on its way to the owner when the dump reads
            assert!(text.contains("messages waiting: "), "{text}");
            assert!(text.contains("in hand: "), "{text}");
            assert!(text.contains("import:for-the-dump"), "{text}");
        })
        .unwrap();
    }

    #[test]
    fn the_listening_socket_is_cloexec() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (sock, cap) = (dir.path().join("hub-x.sock"), dir.path().join("hub-x.cap"));
            let (listener, _cap) = step(move |b| bind(b, &sock, &cap)).await.unwrap();
            let cloexec = |fd: std::os::fd::BorrowedFd<'_>| {
                rustix::io::fcntl_getfd(fd)
                    .unwrap()
                    .contains(rustix::io::FdFlags::CLOEXEC)
            };
            use std::os::fd::AsFd;
            assert!(cloexec(listener.as_fd()), "the main socket");
            // and the gateway's loopback listener, bound as `Gate::listen` binds it
            let tcp = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            assert!(cloexec(tcp.as_fd()), "the gateway's listener");
        })
    }

    /// A signal tokio buffered before the wait for the store threads began (a second SIGTERM during the hub's first
    /// steps of ending) does not abandon their queues; one that comes during the wait does.  SIGUSR2 stands in for
    /// SIGTERM and SIGINT: this test process handles it, through tokio, from the first `signal` on.
    #[test]
    fn only_a_signal_during_the_wait_abandons_the_store_threads() {
        saman::block_on_current(async move {
            use std::sync::atomic::{AtomicBool, Ordering};
            let kind = SignalKind::user_defined2();
            let (mut term, mut int, mut seen) = (
                signal(kind).unwrap(),
                signal(kind).unwrap(),
                signal(kind).unwrap(),
            );
            // raised, and handed to every listener (SEEN's recv returns once tokio has dispatched it)
            let raise = || {
                // SAFETY: raise(3) of a signal this process handles from the `signal` calls above on.
                assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
            };
            raise();
            seen.recv().await;
            let (release, released) = std::sync::mpsc::channel::<()>();
            let done = Arc::new(AtomicBool::new(false));
            let d = done.clone();
            let tree = Tree::strict("test", Mode::InOrder);
            tree.blocking(Spec::new("a test thread", Kind::Store), move |b| {
                annall::done(saman::recv(b, &released), "server");
                d.store(true, Ordering::SeqCst);
            });
            let abandon = saman::Cancel::new();
            let mut wait = Box::pin(stop_tree(
                tree.stop(&abandon),
                &abandon,
                &mut term,
                &mut int,
            ));
            let ended = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(wait.as_mut().poll(cx).is_ready())
            })
            .await;
            assert!(!ended, "a signal from before the wait abandoned the queue");
            raise();
            seen.recv().await;
            let ends = wait.await;
            assert!(
                !done.load(Ordering::SeqCst),
                "the signal during the wait abandoned it"
            );
            assert_eq!(
                ends.as_slice(),
                [("test/a test thread".to_string(), End::Abandoned)]
            );
            release.send(()).unwrap();
        })
    }
}
