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
//!   JSON: its only truth), `job_event` (the phase history), `job_input`, `job_units`, `attempt`, `job_artifact` (one row
//!   per project, key and role), `job_unit_pass` and `job_listing` (views written in the transaction that ends a job),
//!   `job_presence`, `job_tests`, `job_check`, `runner_health`, `runner_allow`, `local_feature`; `graph_event` (the resource graph's edges,
//!   pruned at 14 days) and the general outbox (data-flow design §8.1), the `version` counters (one row per store of the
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
create table job_artifact(project text not null, key text not null, role text not null, \
 builder text not null, body text not null, primary key(project, key, role)); \
create table job_event(id integer primary key, job text not null, at integer not null, \
 phase text not null); \
create index job_event_job on job_event(job, id); \
create table job_input(job text primary key, body text not null); \
create table attempt(job text not null, n integer not null, body text not null, primary key(job, n)); \
create table job_units(job text primary key, body text not null); \
create table job_presence(machine text not null, project text not null, key text not null, \
 role text not null, primary key (machine, project, key, role)); \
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
    steps: &[urdr::schema::Step {
        to: 8,
        up: urdr::schema::Up::Sql(STEP_8),
        foreign_keys_off: false,
    }],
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
    urdr::Store::spawn(spec()).map_err(fail)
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
            // an artifact is its project's: one key of two projects is two rows
            (
                "job_artifact",
                &["project", "key", "role", "builder", "body"],
            ),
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
            // what a runner holds, as its hello and frames say (23)
            ("job_presence", &["machine", "project", "key", "role"]),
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
}
