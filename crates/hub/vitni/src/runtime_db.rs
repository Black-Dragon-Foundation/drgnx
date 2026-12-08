//! `<state>/hub/runtime.db`: the hub's own recovery state (design 3.3), through urdr (0600, WAL, `synchronous=FULL`).
//!
//! One schema, no migrations (the user, 2026-11-29: "wipe all data, reimport till this system becomes stable"): the schema
//! changes in place, and a file of any other schema, older or newer (left by a newer binary before an `update --back`),
//! is deleted with its `-wal` and `-shm` and a new one made, never opened and never kept aside (`urdr`'s `open_store`, the
//! one place that decides it). It loses what the file held (sessions, queued jobs): installs are disposable.
//!
//! - `proc`, `msession`, `registration`, `kv`: the processes the hub started, the sessions whose `mcp.sock` it minted
//!   ([`crate::sessions`]), the gateway's registrations by the SHA-256 of their token (never the token), and
//!   `gateway_port` and `providers` ([`crate::gateway`]).
//! - `asession`, `wake`, `delegation`: the agent sessions the hub holds, one row each with its life, turn, holds, queue,
//!   relaunches and `rev` (`einherjar::session::store`; a write lands only over an older `rev`; an ended session's row is
//!   its tombstone, pruned after `agents.ended-days`), the job ends that must reach the session that started them, and
//!   the cells a manager handed a worker ([`crate::agents`], [`crate::manager`]).
//! - `op`: the touched-folder ledger (`kind = 'touched'`), so plain git never runs in a sandboxed agent's folder.
//! - the queue's history: `rq_history` and `rq_rows` ([`crate::runners::queue`]).
//! - the plugins: `plugin` (hashes, the approval and the manifest's reach) and `plugin_kv`; approvals live here and in no
//!   settings file.
//! - the disk register: `disk_items`, `disk_evictions`, `disk_fs` ([`crate::runners::disk`]). The project registry is
//!   norn's (the `project` entities of work.db): runtime.db has no table of it.
//! - the job store (`leidangr::runners::job`): `job` (one row per job: its phase's word, when it ended, and the whole job as
//!   JSON: its only truth), `job_event` (the phase history), `job_input`, `job_units`, `attempt`, `job_unit_pass` and
//!   `job_listing` (views written in the transaction that ends a job), `job_tests`, `job_check`, `runner_health`, `runner_allow`, `local_feature`; `graph_event` (the resource graph's edges,
//!   pruned at 14 days); the runner artifacts (`leidangr::runners::artifact`): `artifact` (one row per project, key and
//!   variant) and `artifact_copy` (one row per copy on a machine, its state as one body); and the general outbox (data-flow design §8.1), the `version` counters (one row per store of the
//!   file, §8.5) and `req`, the kept outcomes of `(actor, req)` commands for the stores that have no table of their own
//!   (§8.2).

use std::path::Path;

/// The number runtime.db's chain starts at: the tables below, then the general ones (outbox, version, req), made as one
/// schema. A file of a lower number is rebuilt (with a backup); forward steps go in [`SCHEMA`]'s `steps`.
pub const BASE: u32 = 7;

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
create table rq_history(key text not null, machine text not null, warm integer not null, \
 wall real not null, cpu real not null, peak_mib integer, verdict text not null, at real not null, \
 io_mib integer not null default 0, censored_mem integer not null default 0, cap_mib integer, \
 reserve_mib integer, cores integer, jobs integer not null default 0, reuse text not null default 'same-epoch', \
 predicted text, warm_figure_mib integer not null default 0, censored_cpu integer not null default 0, \
 units text not null default '[]'); \
create index rq_history_key on rq_history(key, machine, at); \
create table rq_rows(job text not null, attempt integer not null, row text not null, \
 verdict text not null, machine text not null, primary key(job, attempt, row)); \
create table plugin(name text primary key, hash text not null, approved_hash text, approved_at real, \
 enabled integer not null default 1, approved_reach text); \
create table plugin_kv(plugin text not null, key text not null, value blob not null, \
 primary key(plugin, key)); \
create table disk_items(machine text not null, id text not null, kind text not null, owner text not null, \
 bytes integer not null, last_used integer not null, state text not null, pinned_by text, \
 primary key(machine, id)); \
create table disk_evictions(machine text not null, id text not null, kind text not null, \
 owner text not null, bytes integer not null, why text not null, at integer not null, refused text, \
 freed integer); \
create table disk_fs(machine text not null, at integer not null, unallocated integer not null, \
 data_used integer not null, data_total integer not null, meta_used integer not null, \
 meta_total integer not null, reclaim_count integer, reclaim_bytes integer, dynamic_reclaim integer, \
 primary key (machine, at)); \
create table job_unit_pass(stage text not null, unit text not null, key text not null, \
 job text not null, at integer not null, tests integer not null, primary key (stage, unit, key)); \
create index job_unit_pass_job on job_unit_pass(job); \
create table job_listing(job text primary key, stage text not null, tree text not null, \
 body text not null); \
create index job_listing_at on job_listing(stage, tree); \
create table graph_event(id integer primary key, at integer not null, kind text not null, \
 src text not null, dst text not null, edge text not null, note text not null default ''); \
create index graph_event_at on graph_event(at); \
create index graph_event_src on graph_event(src, at); \
create table job(id text primary key, phase text not null, ended_at integer, due_at integer, \
 rev integer not null default 0, body text not null); \
create index job_phase on job(phase, ended_at); \
create index job_due on job(due_at); \
create table artifact(project text not null, key text not null, variant text not null, kind text not null, \
 use text not null, digest text, bytes integer not null default 0, cost_s real not null default 0, \
 trust text not null, pins text not null default '[]', last_used integer not null default 0, \
 primary key(project, key, variant)); \
create table artifact_copy(project text not null, key text not null, variant text not null, \
 machine text not null, body text not null, primary key(project, key, variant, machine)); \
create table job_event(id integer primary key, job text not null, at integer not null, \
 phase text not null); \
create index job_event_job on job_event(job, id); \
create table job_input(job text primary key, body text not null); \
create table attempt(job text not null, n integer not null, body text not null, primary key(job, n)); \
create table job_units(job text primary key, body text not null); \
create table job_tests(job text primary key, ran integer not null, failed integer not null, \
 rows text not null default '[]'); \
create table job_check(id text primary key, seq integer not null, rec text not null, \
 ended text); \
create table runner_health(name text primary key, body text not null); \
create table runner_allow(project text not null, class text not null, body text not null, \
 primary key (project, class)); \
create table local_feature(project text primary key, body text not null);";

/// 7 to 8 (the queue's history, job-sizing design §5.1): the facts a row keeps for the memory estimate. An old row is
/// uncensored, at the same epoch, of no known jobs, and says nothing of a prediction.
const STEP_8: &str = "\
alter table rq_history add column censored_mem integer not null default 0; \
alter table rq_history add column cap_mib integer; \
alter table rq_history add column reserve_mib integer; \
alter table rq_history add column cores integer; \
alter table rq_history add column jobs integer not null default 0; \
alter table rq_history add column reuse text not null default 'same-epoch'; \
alter table rq_history add column predicted text; \
alter table rq_history add column warm_figure_mib integer not null default 0; \
alter table rq_history add column censored_cpu integer not null default 0; \
alter table rq_history add column units text not null default '[]';";

/// 8 to 9 (the runners store; data only, the tables are the same): what an eviction loop and the job store's inputs left
/// behind. An order for an item the runner refused was sent again at each disk report, and each answer wrote a
/// `disk_evictions` row and an `evicts` add and del pair to `graph_event` (9 M and 4.5 M rows on one install; the hub read
/// every `graph_event` row into memory at its start); the frozen inputs of an ended job are dead weight (megabytes a row).
///   - the `evicts` events of `graph_event` go (the edge is an open order's, never a state to replay from);
///   - of the refusals in `disk_evictions`, the first of each `(machine, id, refused)` stays and its repeats go (a row of
///     an eviction that happened has no `refused` and stays);
///   - the `job_input` rows of ended jobs go.
///
/// The file keeps its size in the step itself: `VACUUM` can't run in the schema manager's transaction. `ratatoskr update`
/// (the store step, the hub stopped) compacts every file it migrated, through `urdr::schema::compact`.
const STEP_9: &str = "\
delete from graph_event where edge = 'evicts'; \
delete from disk_evictions where refused is not null and rowid not in \
 (select min(rowid) from disk_evictions where refused is not null group by machine, id, refused); \
delete from job_input where job in (select id from job where phase = 'ended');";

/// 9 to 11 (the runner artifacts, placement spec §5.2, §14; 10 is another plan's): `artifact` and `artifact_copy` take the
/// place of `job_artifact` and `job_presence`.
///   - each `job_artifact` row moves in with its role as the variant; a `fetch` is one artifact per key (`any`): of its
///     two roles' rows the gate's stays;
///   - no copy moves: what a runner holds comes again with its next hello;
///   - `job_artifact` and `job_presence` go.
const STEP_11: &str = "\
create table artifact(project text not null, key text not null, variant text not null, kind text not null, \
 use text not null, digest text, bytes integer not null default 0, cost_s real not null default 0, \
 trust text not null, pins text not null default '[]', last_used integer not null default 0, \
 primary key(project, key, variant)); \
create table artifact_copy(project text not null, key text not null, variant text not null, \
 machine text not null, body text not null, primary key(project, key, variant, machine)); \
insert into artifact(project, key, variant, kind, use, digest, bytes, cost_s, trust, pins, last_used) \
 select a.project, a.key, \
  case when json_extract(a.body, '$.kind') = 'fetch' then 'any' else a.role end, \
  json_extract(a.body, '$.kind'), coalesce(json_extract(a.body, '$.use'), 'ro'), null, \
  coalesce(json_extract(a.body, '$.size'), 0), 0, 'Private', \
  coalesce(json_extract(a.body, '$.pins'), '[]'), coalesce(json_extract(a.body, '$.last_used'), 0) \
 from job_artifact a \
 where json_extract(a.body, '$.kind') is not 'fetch' or a.role = 'gate' \
  or not exists (select 1 from job_artifact g where g.project = a.project and g.key = a.key and g.role = 'gate'); \
drop table job_artifact; \
drop table job_presence;";

/// The whole of runtime.db: its tables, then the general outbox (data-flow design §8.1: the effects the job store's
/// changes cause), the version counters (one row per store of the file, §8.5) and the kept outcomes of `(actor, req)`
/// commands (§8.2). One chain for the file; each step names its store in a comment.
fn create() -> String {
    format!(
        "{TABLES}\n{}\n{}\n{}",
        urdr::outbox::SCHEMA,
        urdr::version::SCHEMA,
        urdr::req::SCHEMA
    )
}

/// runtime.db's schema chain: live (backed up, then rebuilt), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "runtime.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/runtime.db"),
    class: urdr::schema::Class::Live,
    number: urdr::schema::NumberIn::Meta,
    base: BASE,
    create,
    steps: &[
        urdr::schema::Step {
            to: 8,
            up: urdr::schema::Up::Sql(STEP_8),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 9,
            up: urdr::schema::Up::Sql(STEP_9),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 11,
            up: urdr::schema::Up::Sql(STEP_11),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// Open (or make) `runtime.db` in HUB_DIR on its own store thread.
pub fn open(hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = hub_dir.join("runtime.db");
    let spec = || urdr::StoreSpec {
        path: path.clone(),
        mode: urdr::Mode::ReadWrite {
            file_mode: 0o600,
            synchronous_full: true,
        },
        schema: Some(&SCHEMA),
    };
    let fail = |e: urdr::Error| villa::Error::io(format!("cannot open {}: {e}", path.display()));
    // a file another connection holds past the open's own wait is `urdr::Error::Busy` (the store and the wait): the hub
    // lock lets one hub run and an ended process holds no lock, so it is a real fault and the start ends with it
    let (store, handle) = urdr::Store::spawn(spec()).map_err(fail)?;
    // a request of runtime.db that stands still stops the hub's work: the watchdog counts its stall
    store.beat().set_critical(true);
    Ok((store, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// [D] pure (a file): a live store below its base (6) or newer than the binary (99) is backed up, dropped and made
    /// again at the newest, with the session row's columns.
    #[test]
    fn a_runtime_db_at_6_is_rebuilt_with_a_backup() {
        for found in ["6", "99"] {
            check_reset(found);
        }
    }

    fn check_reset(found: &str) {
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
        let (store, _h) = open(dir.path()).unwrap();
        store.shutdown();
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(
                |n| ["runtime.db", "runtime.db-wal", "runtime.db-shm", "backup"]
                    .contains(&n.as_str())
            ),
            "schema {found}: only the file and its backup folder: {names:?}"
        );
        let backup = dir.path().join("backup").join("pre-dev").join("runtime.db");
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
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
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

    // [D] pure (a file): the queue's tables have the design's columns (§7.4), exactly
    #[test]
    fn the_schema_has_the_designs_columns() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _h) = open(dir.path()).unwrap();
        store.shutdown();
        let c = urdr::open_readonly(&dir.path().join("runtime.db")).unwrap();
        let want: &[(&str, &[&str])] = &[
            // the job store (20, 21): a job's only truth, its history, its inputs and its attempts
            ("job", &["id", "phase", "ended_at", "due_at", "rev", "body"]),
            // an artifact is its project's: one key of two projects is two rows; one variant each (placement spec §5.2)
            (
                "artifact",
                &[
                    "project",
                    "key",
                    "variant",
                    "kind",
                    "use",
                    "digest",
                    "bytes",
                    "cost_s",
                    "trust",
                    "pins",
                    "last_used",
                ],
            ),
            // one copy of an artifact on one machine: its state as one body
            (
                "artifact_copy",
                &["project", "key", "variant", "machine", "body"],
            ),
            ("job_artifact", &[]),
            ("job_presence", &[]),
            ("job_event", &["id", "job", "at", "phase"]),
            ("job_input", &["job", "body"]),
            // a unit-keyed stage's frozen file listing (23), beside its job: too big for the job's row
            ("job_units", &["job", "body"]),
            ("attempt", &["job", "n", "body"]),
            (
                "rq_history",
                &[
                    "key",
                    "machine",
                    "warm",
                    "wall",
                    "cpu",
                    "peak_mib",
                    "verdict",
                    "at",
                    "io_mib",
                    "censored_mem",
                    "cap_mib",
                    "reserve_mib",
                    "cores",
                    "jobs",
                    "reuse",
                    "predicted",
                    "warm_figure_mib",
                    "censored_cpu",
                    "units",
                ],
            ),
            ("rq_rows", &["job", "attempt", "row", "verdict", "machine"]),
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
            // the disk register (12, editing-model design §4.8)
            (
                "disk_items",
                &[
                    "machine",
                    "id",
                    "kind",
                    "owner",
                    "bytes",
                    "last_used",
                    "state",
                    "pinned_by",
                ],
            ),
            (
                "disk_evictions",
                &[
                    "machine", "id", "kind", "owner", "bytes", "why", "at", "refused", "freed",
                ],
            ),
            // the filesystem history (16, Task 28): btrfs's allocation at each report
            (
                "disk_fs",
                &[
                    "machine",
                    "at",
                    "unallocated",
                    "data_used",
                    "data_total",
                    "meta_used",
                    "meta_total",
                    "reclaim_count",
                    "reclaim_bytes",
                    "dynamic_reclaim",
                ],
            ),
            // the passes: a view of the job store, written with the end of the job (17)
            (
                "job_unit_pass",
                &["stage", "unit", "key", "job", "at", "tests"],
            ),
            // the unit list a job's stage listed, for `jobs green`
            ("job_listing", &["job", "stage", "tree", "body"]),
            ("job_check", &["id", "seq", "rec", "ended"]),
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
            // the wait history (18, Task 33) is the job store's `job_event` since 22; the resource graph's events
            // (19, Task 39)
            ("rq_wait", &[]),
            (
                "graph_event",
                &["id", "at", "kind", "src", "dst", "edge", "note"],
            ),
        ];
        for (table, cols) in want {
            let mut st = c
                .prepare(&format!("select name from pragma_table_info('{table}')"))
                .unwrap();
            let got: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(got, *cols, "{table}");
        }
    }

    fn rusqlite_like(path: &Path) -> urdr::Connection {
        urdr::Connection::open(path).unwrap()
    }

    /// Every row of the three tables step 9 touches, as text, in table order.
    fn rows_of(c: &urdr::Connection) -> Vec<String> {
        let mut out = vec![];
        for (table, cols, order) in [
            ("graph_event", "id, at, kind, src, dst, edge, note", "id"),
            (
                "disk_evictions",
                "machine, id, kind, owner, bytes, why, at, refused, freed",
                "rowid",
            ),
            ("job_input", "job, body", "job"),
        ] {
            let mut st = c
                .prepare(&format!(
                    "select '{table}' || '|' || ({}) from {table} order by {order}",
                    cols.split(", ")
                        .map(|c| format!("ifnull({c}, 'NULL')"))
                        .collect::<Vec<_>>()
                        .join(" || '|' || ")
                ))
                .unwrap();
            out.extend(
                st.query_map([], |r| r.get::<_, String>(0))
                    .unwrap()
                    .map(Result::unwrap),
            );
        }
        out
    }

    /// [D] pure (a file): a runtime.db at 8 holding an eviction loop's rows and the inputs of jobs is migrated to 9 behind a
    /// backup: the `evicts` events, the repeats of a refusal and the inputs of ended jobs are gone, every other row is
    /// as it was, and the step run again changes nothing.
    #[test]
    fn step_9_drops_the_flood_and_keeps_every_other_row() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime.db");
        {
            let c = rusqlite_like(&file);
            c.execute_batch(
                "create table if not exists meta(key text primary key, value text not null)",
            )
            .unwrap();
            c.execute_batch(include_str!("../schema/runtime.db/8.sql"))
                .unwrap();
            c.execute("insert into meta(key, value) values ('schema', '8')", [])
                .unwrap();
            for n in 0..500 {
                for kind in ["add", "del"] {
                    c.execute(
                        "insert into graph_event(at, kind, src, dst, edge) values (?1, ?2, ?3, 'disk:a', 'evicts')",
                        (n, kind, format!("waiter:order:{n}")),
                    )
                    .unwrap();
                }
            }
            for (at, edge) in [(1, "holds"), (2, "uses"), (3, "waits_for")] {
                c.execute(
                    "insert into graph_event(at, kind, src, dst, edge, note) values (?1, 'add', 'job:x', 'cache:c', ?2, 'n')",
                    (at, edge),
                )
                .unwrap();
            }
            let evict = |id: &str, refused: Option<&str>, n: u32| {
                for at in 0..n {
                    c.execute(
                        "insert into disk_evictions(machine, id, kind, owner, bytes, why, at, refused, freed) \
                         values ('desktop', ?1, 'job-folder', 'p', 9, 'ordered: quota', ?2, ?3, ?4)",
                        (id, 100 + at, refused, refused.is_none().then_some(7)),
                    )
                    .unwrap();
                }
            };
            evict("jobs/a.1", Some("Permission denied (os error 13)"), 300);
            evict("jobs/a.1", Some("in use"), 2);
            evict("jobs/b.1", Some("in use"), 5);
            evict("jobs/c.1", None, 3);
            for (id, phase) in [("xe", "ended"), ("xl", "offered")] {
                c.execute(
                    "insert into job(id, phase, body) values (?1, ?2, '{}')",
                    (id, phase),
                )
                .unwrap();
            }
            for job in ["xe", "xl", "xo"] {
                c.execute(
                    "insert into job_input(job, body) values (?1, 'frozen')",
                    [job],
                )
                .unwrap();
            }
        }
        let before = rows_of(&rusqlite_like(&file));
        assert_eq!(before.len(), 1_003 + 310 + 3);
        let (store, _h) = open(dir.path()).unwrap();
        store.shutdown();
        assert!(dir.path().join("backup").is_dir(), "a backup came first");
        let c = rusqlite_like(&file);
        let after = rows_of(&c);
        let kept: Vec<String> = before
            .iter()
            .filter(|r| !r.contains("|evicts|") && !r.starts_with("job_input|xe|"))
            .cloned()
            .collect();
        // of the refusals one row of each (machine, id, refused) stays, the first
        let mut want: Vec<String> = vec![];
        let mut seen = std::collections::BTreeSet::new();
        for r in &kept {
            if r.starts_with("disk_evictions|") {
                let f: Vec<&str> = r.split('|').collect();
                // fields: table, machine, id, kind, owner, bytes, why, at, refused, freed
                if f[8] != "NULL" && !seen.insert((f[1], f[2], f[8])) {
                    continue;
                }
            }
            want.push(r.clone());
        }
        assert_eq!(after, want);
        assert_eq!(
            after
                .iter()
                .filter(|r| r.starts_with("graph_event|"))
                .count(),
            3
        );
        assert_eq!(
            after
                .iter()
                .filter(|r| r.starts_with("disk_evictions|"))
                .count(),
            6
        );
        assert_eq!(
            after.iter().filter(|r| r.starts_with("job_input|")).count(),
            2
        );
        // the step again: nothing more goes
        c.execute_batch(STEP_9).unwrap();
        assert_eq!(rows_of(&c), after);
    }

    /// The `artifact` rows of C as `project|key|variant|kind|use|bytes|pins|last_used`, in key order; none when the
    /// table is not there.
    fn artifact_rows(c: &urdr::Connection) -> Option<Vec<String>> {
        let mut st = c
            .prepare(
                "select project || '|' || key || '|' || variant || '|' || kind || '|' || use || '|' || bytes \
                 || '|' || pins || '|' || last_used from artifact order by project, key, variant",
            )
            .ok()?;
        let rows = st.query_map([], |r| r.get::<_, String>(0)).ok()?;
        Some(rows.map(Result::unwrap).collect())
    }

    /// [D] pure (a file): a runtime.db at 9 with artifact rows of both roles is migrated to 11 behind a backup: an image's
    /// and a command's rows keep their role as the variant, a fetch's two roles fold into one `any` row (the gate's),
    /// and `job_artifact` and `job_presence` are gone (placement spec §14).
    #[test]
    fn step_11_moves_artifact_rows_and_folds_fetch_roles() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime.db");
        {
            let c = rusqlite_like(&file);
            c.execute_batch(
                "create table if not exists meta(key text primary key, value text not null)",
            )
            .unwrap();
            c.execute_batch(include_str!("../schema/runtime.db/9.sql"))
                .unwrap();
            c.execute("insert into meta(key, value) values ('schema', '9')", [])
                .unwrap();
            let row = |key: &str, role: &str, kind: &str, size: u64, pins: &str, at: u64| {
                let body = format!(
                    r#"{{"key":"{key}","role":"{role}","project":"p","kind":"{kind}","use":"ro","size":{size},"builder":"art{key}{role}p","pins":{pins},"last_used":{at}}}"#
                );
                c.execute(
                    "insert into job_artifact(project, key, role, builder, body) values ('p', ?1, ?2, ?3, ?4)",
                    (key, role, format!("art{key}{role}p"), body),
                )
                .unwrap();
            };
            row("ki", "gate", "image", 10, "[]", 5);
            row("ki", "author", "image", 11, "[]", 6);
            row("kf", "author", "fetch", 20, r#"["user"]"#, 7);
            row("kf", "gate", "fetch", 21, "[]", 8);
            row("kc", "author", "command", 30, "[]", 9);
            c.execute(
                "insert into job_presence(machine, project, key, role) values ('desktop', 'p', 'ki', 'gate')",
                [],
            )
            .unwrap();
        }
        let (store, _h) = open(dir.path()).unwrap();
        store.shutdown();
        assert!(dir.path().join("backup").is_dir(), "a backup came first");
        let c = rusqlite_like(&file);
        assert_eq!(
            urdr::meta(&c, "schema").unwrap().as_deref(),
            Some("11"),
            "runtime.db is at step 11"
        );
        assert_eq!(
            artifact_rows(&c),
            Some(vec![
                "p|kc|author|command|ro|30|[]|9".to_string(),
                "p|kf|any|fetch|ro|21|[]|8".to_string(),
                "p|ki|author|image|ro|11|[]|6".to_string(),
                "p|ki|gate|image|ro|10|[]|5".to_string(),
            ])
        );
        for gone in ["job_artifact", "job_presence"] {
            assert!(
                c.prepare(&format!("select count(*) from {gone}")).is_err(),
                "{gone} is dropped"
            );
        }
        // no copy is migrated: the runners' next hellos make them present
        assert_eq!(
            c.query_row("select count(*) from artifact_copy", [], |r| r
                .get::<_, i64>(0))
                .ok(),
            Some(0)
        );
    }
}
