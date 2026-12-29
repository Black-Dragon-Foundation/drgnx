//! `<state>/hub/runtime.db`: the hub's own recovery state (design 3.3), through urdr (0600, WAL, `synchronous=NORMAL`:
//! the store's sync thread flushes).
//!
//! One schema, no migrations (the user, 2026-11-29: "wipe all data, reimport till this system becomes stable"): the schema
//! changes in place, and a file of any other schema, older or newer (left by a newer binary before an `update --back`),
//! is deleted with its `-wal` and `-shm` and a new one made, never opened and never kept aside (`urdr`'s `open_store`, the
//! one place that decides it). It loses what the file held (sessions, queued jobs): installs are disposable.
//!
//! - `proc`, `msession`, `registration`, `kv`: the hub's own children (`purpose = 'child'`; a job's process is jobs.db's
//!   alone, store batch 6d), the sessions whose `mcp.sock` it minted
//!   ([`crate::sessions`]), the gateway's registrations by the SHA-256 of their token (never the token), and
//!   `gateway_port` and `providers` ([`crate::gateway`]).
//! - `asession`, `wake`, `delegation`: the agent sessions the hub holds, one row each with its life, turn, holds, queue,
//!   relaunches and `rev` (`einherjar::session::store`; a write lands only over an older `rev`; an ended session's row is
//!   its tombstone, out of the list after `agents.ended-days`), the job ends that must reach the session that started them, and
//!   the cells a manager handed a worker ([`crate::agents`], [`crate::manager`]).
//! - `agent_session`: the agent workbench's sessions, one row per agent process (`hefill::session`, from step 13).
//! - `seen_state`, `seen`, `seen_blob`: what the hub sent to each agent, its state, the ranges and their text by hash
//!   (`hefill::seen`, from step 14).
//! - `op`: the touched-folder ledger (`kind = 'touched'`), so plain git never runs in a sandboxed agent's folder.
//! - the plugins: `plugin` (the hash of each plugin's files on disk) and `plugin_kv`. The approvals are the user's
//!   decisions, so they are in `decisions.db` ([`crate::decisions_db`]), not here (the `approved_*` columns of `plugin`
//!   are the older hub's, read once by the carry-over). The project registry is norn's (the `project` entities of work.db): runtime.db has no table of it.
//! - the general outbox (data-flow design §8.1), the `version` counters (one row per store of the file, §8.5) and `req`,
//!   the kept outcomes of `(actor, req)` commands for the stores that have no table of their own (§8.2).
//!
//! The runners' tables (the job store, the artifacts, the queue's history, the disk register and the resource graph's
//! events) were here until step 12; they are in `jobs.db` ([`crate::jobs_db`]) since, with the rows of the general tables
//! whose store is `jobs`.

use runstav::stores::{Kind, Stores};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;

/// The number runtime.db's chain starts at: the tables below, then the general ones (outbox, version, req), made as one
/// schema. A file of a lower number is rebuilt by the schema manager (a live store: a backup first); forward steps go
/// in [`SCHEMA`]'s `steps`. It was 7 until step 12 moved the runners' tables to `jobs.db`: that step needed `jobs.db`'s
/// schema, which is the runners' (`leidangr`), so the chain starts after it (the user, 2026-12-16: the installed file
/// is at 14).
pub const BASE: u32 = 12;

/// The tables of runtime.db, as data (the general ones follow in [`create`]).
const TABLES: &str = "\
create table proc(id integer primary key, purpose text not null, pid integer, start_time integer, \
 pgid integer, boot_id text, at real); \
create table msession(sid text primary key, agent text not null, job text, task text, cwd text, \
 owner integer not null, owner_start integer not null, at real not null, profile text, tools text); \
create table registration(hash text primary key, class text not null default 'agent', listener text not null, \
 job text, task text, agent text, chain text not null, budget real, openrouter text, owner integer, \
 owner_start integer, at real not null); \
create table kv(key text primary key, value text not null); \
create table asession(sid text primary key, name text not null, profile text not null, role text, \
 cwd text, task text, job text, acp text, enforced integer not null default 0, parent text, \
 at real not null, life text, since integer, turn text, holds text, queue text, meta text, \
 relaunches text, rev integer, ended_at integer, machine text); \
create index asession_ended on asession(ended_at); \
create table op(folder text not null, kind text not null, at real not null, primary key(folder, kind)); \
create table wake(job text primary key, session text not null, at real not null); \
create table delegation(sid text primary key, cells text not null, at real not null); \
create table plugin(name text primary key, hash text not null, approved_hash text, approved_at real, \
 enabled integer not null default 1, approved_reach text); \
create table plugin_kv(plugin text not null, key text not null, value blob not null, \
 primary key(plugin, key));";

/// 12 to 13 (the agent workbench, plan Task 1): `agent_session`, the agent sessions that join an agent CLI's hook sessions
/// to its bridge (`hefill::session`, its one writer).
const STEP_13: &str = hefill::session::CREATE;

/// 13 to 14 (the agent workbench, plan Task 7): the seen ledger, what the hub sent to each agent (`hefill::seen`, its one
/// writer): `seen_state`, `seen` and `seen_blob`.
const STEP_14: &str = hefill::seen::CREATE;

/// 14 to 15 (store batch 6d): a job's process is jobs.db's alone (`Job.proc`); the `proc` rows the hub kept of its
/// jobs' groups (`purpose = 'job'`) go, and only the hub's own children have rows from here.
const STEP_15: &str = "delete from proc where purpose = 'job';";

/// The whole of runtime.db: its tables, then the general outbox (data-flow design §8.1: the effects the changes of its
/// stores cause), the version counters (one row per store of the file, §8.5) and the kept outcomes of `(actor, req)`
/// commands (§8.2). One chain for the file; each step names its store in a comment.
fn create() -> String {
    format!(
        "{TABLES}\n{}\n{}\n{}\n{}\n{}",
        urdr::outbox::SCHEMA,
        urdr::version::SCHEMA,
        urdr::req::SCHEMA,
        hefill::session::CREATE,
        hefill::seen::CREATE
    )
}

/// runtime.db's schema chain: live (backed up, then rebuilt), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "runtime.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/runtime.db"),
    class: urdr::schema::Class::Live,
    base: BASE,
    create,
    steps: &[
        urdr::schema::Step {
            to: 13,
            up: urdr::schema::Up::Sql(STEP_13),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 14,
            up: urdr::schema::Up::Sql(STEP_14),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 15,
            up: urdr::schema::Up::Sql(STEP_15),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::None,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// Open (or make) `runtime.db` in HUB_DIR on its own store thread.
#[cfg(any(test, feature = "test-support"))]
pub fn open(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    open_on(b, hub_dir, &urdr::disk::Disks::default())
}

/// [`open`] with the store on DISKS (the hub's: one pressure for each disk of its stores).
#[cfg(any(test, feature = "test-support"))]
pub fn open_on(
    b: &saman::Blocking,
    hub_dir: &Path,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    open_at(b, &Stores::under(hub_dir), disks)
}

/// Open `runtime.db` where STORES has it ([`Stores::to_open`]), on its own store thread, with the store on DISKS
/// (the hub's: one pressure for each disk of its stores).
pub fn open_at(
    b: &saman::Blocking,
    stores: &Stores,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = stores.to_open(b, Kind::Runtime)?;
    let spec = || urdr::StoreSpec {
        path: path.clone(),
        mode: urdr::Mode::ReadWrite {
            file_mode: 0o600,
            // WAL with NORMAL: a commit makes no flush; the store's sync thread flushes (`urdr::thread`). A power cut may
            // end the last commits of a state that the hub rebuilds; an application crash loses nothing.
        },
        must_exist: stores.must_exist(Kind::Runtime),
        schema: Some(&SCHEMA),
    };
    let fail = |e: urdr::Error| match e {
        // typed: a start that ends on a held file says so (`Unavailable`), apart from a file that cannot be read at all
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    };
    // a file another connection holds past the open's own wait (`stund`'s clock) is `urdr::Error::Busy` (the store and the
    // wait): the hub lock lets one hub run and an ended process holds no lock, so it is a real fault and the start ends
    // with it
    // a request of runtime.db (its open too) that stands still stops the hub's work: the watchdog says `degraded`, it
    // holds no ping
    let (store, handle) =
        urdr::Store::spawn_on(b, spec(), disks, saman::beat::Health::Service).map_err(fail)?;
    Ok((store, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// [D] pure (a file): a live store below its base (6, and 11: the base is 12 since the runners' tables left for
    /// `jobs.db`) or newer than the binary (99) is backed up, dropped and made again at the newest, with the session
    /// row's columns.
    #[test]
    fn a_runtime_db_below_its_base_or_newer_is_rebuilt_with_a_backup() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            for found in ["6", "11", "99"] {
                check_reset(b, found);
            }
        })
        .unwrap();
    }

    fn check_reset(b: &saman::Blocking, found: &str) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime.db");
        {
            let c = rusqlite_like(&file);
            c.execute_batch(&format!(
                "create table meta(key text primary key, value text not null);
                 insert into meta values ('schema', '{found}');
                 create table asession(sid text primary key);
                 create table gone(x);"
            ))
            .unwrap();
        }
        let (store, _h) = open(b, dir.path()).unwrap();
        store.shutdown();
        let names: Vec<String> = eitri::fs::read_dir(b, dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        // the lease's lock file (`<db>.writer`) stays: a lock file is never removed, so its lock is never split
        assert!(
            names.iter().all(|n| [
                "runtime.db",
                "runtime.db-wal",
                "runtime.db-shm",
                "runtime.db.writer",
                "backup"
            ]
            .contains(&n.as_str())),
            "schema {found}: only the file and its backup folder: {names:?}"
        );
        // the file that is replaced is kept where no clean-up removes it
        let backup = dir.path().join("backup/replaced/runtime.db.1");
        let old = urdr::open_readonly(&backup).unwrap();
        old.prepare("select x from gone").unwrap();
        assert_eq!(
            urdr::meta(&old, "schema").unwrap().as_deref(),
            Some(found),
            "the backup is the file as it was"
        );
        let fresh = urdr::open_readonly(&file).unwrap();
        assert!(
            fresh.prepare("select x from gone").is_err(),
            "schema {found}: the old file is gone"
        );
        fresh
            .prepare("select life, since, turn, holds, queue, meta, relaunches, rev, ended_at from asession")
            .unwrap();
        fresh.prepare("select job, session, at from wake").unwrap();
        assert!(
            fresh.prepare("select state from wake").is_err(),
            "a wake row has no state"
        );
        let newest = SCHEMA.target().to_string();
        assert_eq!(
            urdr::meta(&fresh, "schema").unwrap().as_deref(),
            Some(newest.as_str())
        );
        assert_eq!(
            eitri::fs::metadata(b, &file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // the proc, msession, registration and kv tables are there
        // and the general ones: the outbox, the version counters and the kept commands
        for table in [
            "proc",
            "msession",
            "registration",
            "kv",
            "outbox",
            "version",
            "req",
        ] {
            fresh
                .query_row(&format!("select count(*) from {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap();
        }
        // a session keeps its profile and tool sets (4)
        fresh
            .prepare("select profile, tools from msession")
            .unwrap();
        // an agent session keeps the machine its next jobs go to (11)
        fresh.prepare("select machine from asession").unwrap();
        // the project registry is norn's: runtime.db holds none of it
        assert!(fresh.prepare("select id from projects").is_err());
        assert!(
            fresh
                .prepare("select common_dir from project_clones")
                .is_err()
        );
    }

    // [D] pure (a file): runtime.db has the design's columns, exactly, and none of the runners' tables (they are in
    // `jobs.db`, `leidangr::jobs_db`, whose committed dump holds their columns)
    #[test]
    fn the_schema_has_the_designs_columns() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, _h) = open(b, dir.path()).unwrap();
            store.shutdown();
            let runtime = urdr::open_readonly(&dir.path().join("runtime.db")).unwrap();
            for moved in [
                "job",
                "job_event",
                "job_input",
                "job_units",
                "attempt",
                "artifact",
                "artifact_copy",
                "rq_history",
                "rq_rows",
                "disk_items",
                "disk_evictions",
                "disk_fs",
                "job_unit_pass",
                "job_listing",
                "job_check",
                "graph_event",
                "runner_health",
                "runner_allow",
                "local_feature",
                "job_artifact",
                "job_presence",
                "rq_wait",
            ] {
                assert!(
                    runtime
                        .prepare(&format!("select count(*) from {moved}"))
                        .is_err(),
                    "{moved} is in jobs.db, not in runtime.db"
                );
            }
            let want: &[(&str, &[&str])] = &[
                (
                    "plugin",
                    &[
                        "name",
                        "hash",
                        "approved_hash",
                        "approved_at",
                        "enabled",
                        "approved_reach",
                    ],
                ),
                ("plugin_kv", &["plugin", "key", "value"]),
                // the effects a change causes (24)
                (
                    "outbox",
                    &[
                        "effect_id",
                        "store",
                        "kind",
                        "payload",
                        "delivery",
                        "state",
                        "at",
                    ],
                ),
            ];
            for (table, cols) in want {
                let mut st = runtime
                    .prepare(&format!("select name from pragma_table_info('{table}')"))
                    .unwrap();
                let got: Vec<String> = st
                    .query_map([], |r| r.get::<_, String>(0))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                assert_eq!(got, *cols, "{table}");
            }
        })
        .unwrap();
    }

    // [D] pure (a file; store batch 6d): a runtime.db at 14 with the rows of a job's group and of a hub's child steps to
    // 15: the job's row goes (its process is jobs.db's alone), the child's stays
    #[test]
    fn runtime_db_step_deletes_job_rows() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, _h) = open(b, dir.path()).unwrap();
            store.shutdown();
            {
                let c = rusqlite_like(&dir.path().join("runtime.db"));
                c.execute_batch(
                    "insert into proc (purpose, pid, start_time, pgid, boot_id, at) values ('job', 11, 1, 11, 'b', 1.0);
                     insert into proc (purpose, pid, start_time, pgid, boot_id, at) values ('child', 12, 1, 12, 'b', 1.0);
                     update meta set value = '14' where key = 'schema';",
                )
                .unwrap();
            }
            let (store, _h) = open(b, dir.path()).unwrap();
            store.shutdown();
            let c = urdr::open_readonly(&dir.path().join("runtime.db")).unwrap();
            assert_eq!(urdr::meta(&c, "schema").unwrap().as_deref(), Some("15"));
            let mut st = c
                .prepare("select purpose from proc order by pid")
                .unwrap();
            let left: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(left, ["child"], "only the hub's child keeps its row");
        })
        .unwrap();
    }

    fn rusqlite_like(path: &Path) -> urdr::Connection {
        urdr::open_fixture(path).unwrap()
    }

    /// The open of a runtime.db that a second connection holds ends with the typed busy fault at the bound `stund`'s clock
    /// gives: a test moves the clock, so no real wait passes. The start of the hub maps it to its exit with the store named.
    #[test]
    fn the_start_on_a_held_runtime_db_ends_typed_busy_on_the_virtual_clock() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            // another connection holds a write on the (still empty) file: the open that has to make the schema cannot
            let holder = rusqlite_like(&dir.path().join("runtime.db"));
            holder
                .execute_batch("pragma journal_mode=wal; begin immediate; create table held(x);")
                .unwrap();
            let clock = stund::Manual::default();
            let path = dir.path().to_path_buf();
            let opener = {
                let clock = clock.clone();
                saman::spawn_thread("busy-open", move |b| {
                    stund::set_thread_clock(Some(std::sync::Arc::new(clock)));
                    open(b, &path).err()
                })
                .unwrap()
            };
            // the open met the lock and waits on the clock; the clock moves past its 5 s, and no real time passes
            skuld::wait_until("the open waits on the clock", 10, || {
                (clock.sleepers() == 1).then_some(())
            });
            clock.advance(std::time::Duration::from_secs(5));
            let ended = saman::join(b2, opener)
                .unwrap()
                .expect("the open ended with an error");
            assert_eq!(ended.kind(), villa::Kind::Unavailable, "{ended:?}");
            assert!(
                ended
                    .message()
                    .contains("runtime.db is held by another connection"),
                "{ended:?}"
            );
            drop(holder);
        })
        .unwrap();
    }
}
