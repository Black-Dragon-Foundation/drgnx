//! `<state>/hub/jobs.db`: the runners' own store (the queue's, apart from the hub's recovery state in `runtime.db`), through
//! urdr (0600, WAL, `synchronous=NORMAL`: the one commit an outward effect follows is made durable by the job store before
//! the effect, `leidangr::runners::job::store`). It has its own file so the commits of a busy queue never wait for the
//! sessions' and the gateway's, and the other way round (docs/develop/store-map.md).
//!
//! This module is the file's schema and its opener: the store is the runners' (`leidangr` owns it, with the job store's
//! writer), and `vitni::runtime_db` keeps the hub's other recovery state. Its tables came from `runtime.db`; a hub makes
//! it at its own base:
//!
//! - the job store (`leidangr::runners::job`): `job` (one row per job: its phase's word, when it ended, and the whole job
//!   as JSON: its only truth; a big list of artifact build specs is a reference `{"$blob": digest}` to its one row in
//!   `job_blob`, `runners::job::blobs`), `job_event` (the phase history), `job_input`, `job_units`, `attempt`, `job_unit_pass`,
//!   `job_listing`, `job_unit_manifest`, `job_unit_reads` and `job_compile_verdict` (views written in the transaction that
//!   ends a job), `job_tests`, `job_check`, `runner_health`,
//!   `runner_allow`, `local_feature`, `local_switch`; `graph_event` (the resource graph's edges, pruned at 14 days);
//! - the runner artifacts (`leidangr::runners::artifact`): `artifact` (one row per project, key and variant) and
//!   `artifact_copy` (one row per copy on a machine, its state as one body);
//! - the queue's history: `rq_history` and `rq_rows` (`leidangr::runners::queue`);
//! - the disk register: `disk_items`, `disk_evictions`, `disk_fs` (`leidangr::runners::disk`);
//! - the general outbox (data-flow design §8.1), the `version` counters (one row per store of the file, §8.5) and `req`,
//!   the kept outcomes of `(actor, req)` commands (§8.2).

use std::path::Path;

/// The number jobs.db's chain starts at: it was made whole at once, from the tables `runtime.db` held before it.
pub const BASE: u32 = 1;

/// 1 to 2 (this machine's own switch, `runner switch --jobs`): `local_switch` keeps the user's word that this machine
/// takes no job, one row per switch (`jobs`: 0 or 1), so a hub restart finds it again. No row: the switch is on.
const STEP_2: &str = LOCAL_SWITCH;

/// 2 to 3 (what a history row's peak counts): `rq_history.mem_basis` names the definition of the row's `peak_mib`
/// (`forseti::history::MEM_BASIS`). Every row that exists has 0, the older definition (Linux's `memory.peak`, which counted
/// the page cache): the estimate ignores such a row.
const STEP_3: &str = MEM_BASIS_COLUMN;

/// The `mem_basis` column: a fresh file has it from its start, an older one from [`STEP_3`].
const MEM_BASIS_COLUMN: &str =
    "alter table rq_history add column mem_basis integer not null default 0;";

/// 3 to 4 (what a jobserver job measured of its parallelism): `rq_history.peak_par`, the most compilers its cgroup ran at
/// one look (`forseti::RowSizing::peak_par`). Every row that exists has 0: none was measured.
const STEP_4: &str = PEAK_PAR_COLUMN;

/// 4 to 5 (a job's big lists, kept once): `job_blob` holds each list of artifact build specs by the digest of its JSON; a
/// job's row has a reference ([`crate::runners::job::blobs`]).
const STEP_5: &str = JOB_BLOB;

/// 5 to 6: every `job` row is written in the new form (the lists out to `job_blob`); none is dropped.
fn step_6(b: &saman::Blocking, tx: &urdr::Transaction<'_>) -> urdr::Result<()> {
    crate::runners::job::blobs::migrate(b, tx)
}

/// 6 to 7 (recorded keys): the manifest of each recorded unit pass (it is the pass record of a traced stage, with its test
/// count), what each unit's recording read or lost (`job_unit_reads`), and the audit verdict of each compile unit. All
/// three go with their job. The manifests of one `(stage, unit, fixed)` keep
/// the newest `jobs.manifests-per-key`; the job store's one writer prunes them in the transaction that adds one.
const STEP_7: &str = RECORDED;

/// The tables of [`STEP_7`]: a fresh file has them from its start.
const RECORDED: &str = "\
create table job_unit_manifest(stage text not null, unit text not null, fixed text not null, job text not null, at integer not null, tests integer not null, body text not null, primary key(stage, unit, fixed, job)); \
create table job_unit_reads(job text not null, stage text not null, unit text not null, body text not null, primary key(job, stage, unit)); \
create table job_compile_verdict(hash text not null, digest text not null, verdict text not null, job text not null, at integer not null, primary key(hash, digest, job));";

/// The `job_blob` table: a fresh file has it from its start, an older one from [`STEP_5`].
const JOB_BLOB: &str = "create table job_blob(digest text primary key, body text not null);";

/// The `peak_par` column: a fresh file has it from its start, an older one from [`STEP_4`].
const PEAK_PAR_COLUMN: &str =
    "alter table rq_history add column peak_par integer not null default 0;";

/// The `local_switch` table: a fresh file has it from its start, an older one from [`STEP_2`].
const LOCAL_SWITCH: &str =
    "create table local_switch(name text primary key, value integer not null);";

/// The tables jobs.db holds that came from `runtime.db`, in the order they are made.
const TABLES: &str = "\
create table rq_history(key text not null, machine text not null, warm integer not null, \
 wall real not null, cpu real not null, peak_mib integer, verdict text not null, at real not null, \
 io_mib integer not null default 0, censored_mem integer not null default 0, cap_mib integer, \
 reserve_mib integer, cores integer, jobs integer not null default 0, reuse text not null default 'same-epoch', \
 predicted text, warm_figure_mib integer not null default 0, censored_cpu integer not null default 0, \
 units text not null default '[]'); \
create index rq_history_key on rq_history(key, machine, at); \
create table rq_rows(job text not null, attempt integer not null, row text not null, \
 verdict text not null, machine text not null, primary key(job, attempt, row)); \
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

/// The whole of jobs.db: the tables above, then the general outbox, version counters and kept commands.
fn create() -> String {
    format!(
        "{TABLES}\n{}\n{}\n{}\n{LOCAL_SWITCH}\n{MEM_BASIS_COLUMN}\n{PEAK_PAR_COLUMN}\n{JOB_BLOB}\n{RECORDED}",
        urdr::outbox::SCHEMA,
        urdr::version::SCHEMA,
        urdr::req::SCHEMA
    )
}

/// jobs.db's schema chain: live (backed up, then rebuilt), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "jobs.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/jobs.db"),
    class: urdr::schema::Class::Live,
    base: BASE,
    create,
    steps: &[
        urdr::schema::Step {
            to: 2,
            up: urdr::schema::Up::Sql(STEP_2),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 3,
            up: urdr::schema::Up::Sql(STEP_3),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 4,
            up: urdr::schema::Up::Sql(STEP_4),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 5,
            up: urdr::schema::Up::Sql(STEP_5),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 6,
            up: urdr::schema::Up::Rust(step_6),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 7,
            up: urdr::schema::Up::Sql(STEP_7),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::None,
    commit: Some(urdr::schema::Commit::Durable),
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// The spec of the file in HUB_DIR: 0600, WAL, `synchronous=NORMAL`. This spec only makes the file (`make`) and opens it
/// for a test; the runners' job store opens it with `synchronous=FULL` (`leidangr::runners::job::store`).
pub fn spec(hub_dir: &Path) -> urdr::StoreSpec {
    urdr::StoreSpec {
        path: hub_dir.join("jobs.db"),
        mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
        schema: Some(&SCHEMA),
    }
}

/// Make (or migrate) `jobs.db` in HUB_DIR and close it again, with no thread: the runners' job store
/// (`leidangr::runners::job::Store`) is the one connection that writes the file afterwards.
pub fn make(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<()> {
    let spec = spec(hub_dir);
    let path = spec.path.clone();
    urdr::open_store(b, &spec).map(drop).map_err(|e| match e {
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    })
}

/// Open (or make) `jobs.db` in HUB_DIR on its own store thread: for a test that reads or writes the file beside the
/// queue's store, and the one that stands in for it.
pub fn open(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let spec = spec(hub_dir);
    let path = spec.path.clone();
    let fail = |e: urdr::Error| match e {
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    };
    let (store, handle) = urdr::Store::spawn(b, spec).map_err(fail)?;
    // a request of jobs.db that stands still stops the queue: the watchdog counts its stall
    store.beat().set_critical(true);
    Ok((store, handle))
}

#[cfg(test)]
mod tests {
    // the committed dump is what the code makes; migrated equals fresh from every dump; a second open is current
    urdr::schema_tests!(super::SCHEMA);
}
