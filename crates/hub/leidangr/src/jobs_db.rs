//! `<state>/hub/jobs.db`: the runners' own store (the queue's, apart from the hub's recovery state in `runtime.db`), through
//! urdr (0600, WAL, `Commit::Durable`: `synchronous=FULL`, so every commit the job store's urdr store acknowledges is on
//! the disk before an outward effect follows it, `leidangr::runners::job::store`). It has its own file so the commits of a
//! busy queue never wait for the sessions' and the gateway's, and the other way round (docs/develop/store-map.md).
//!
//! This module is the file's schema and its opener: the store is the runners' (`leidangr` owns it, with the job store's
//! writer), and `vitni::runtime_db` keeps the hub's other recovery state. Its tables came from `runtime.db`; a hub makes
//! it at its own base:
//!
//! - the job store (`leidangr::runners::job`): `job` (one row per job: its phase's word, when it ended, and the whole job
//!   as JSON: its only truth; a big list of artifact build specs is a reference `{"$blob": digest}` to its one row in
//!   `job_blob`, `runners::job::blobs`), `job_event` (the phase history), `job_input`, `job_units`, `attempt`, `job_unit_pass`,
//!   `job_listing`, `job_unit_manifest`, `job_unit_reads` and `job_compile_verdict` (views written in the transaction that
//!   ends a job), `job_tests`, `job_check` (their test rows are name lists by digest, `runners::job::testrows`), `runner_health`,
//!   `runner_allow`; `graph_event` (the resource graph's edges, pruned at 14 days);
//! - the runner artifacts (`leidangr::runners::artifact`): `artifact` (one row per project, key and variant) and
//!   `artifact_copy` (one row per copy on a machine, its state as one body);
//! - the queue's history: `rq_history` and `rq_rows` (`leidangr::runners::queue`), and `rq_disk`, what each attempt did on
//!   its machine's disk (`queue::disk_runs`; a recording that decides nothing);
//! - the disk register: `disk_items`, `disk_evictions`, `disk_fs` (`leidangr::runners::disk`);
//! - the general outbox (data-flow design §8.1), the `version` counters (one row per store of the file, §8.5) and `req`,
//!   the kept outcomes of `(actor, req)` commands (§8.2).

use crate::runners::job::testrows::{self, At};
use crate::runners::job::{blobs, columns};
use runstav::stores::{Kind, Stores};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;
use std::path::PathBuf;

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

/// 7 to 8 (the allocator's names, 2026-12-20): every stored value of a name the allocator removed reads as its new
/// meaning. The verdict `Evicted` and the requeue `Ladder` are `Shed`; the frozen reason `ExternalLoad` is `Control`
/// (with no figures: the ladder read none of the controller's); the wait reason `LadderStop` is `NoRoom` (its runner
/// had no room). A hub of the older names made these rows; without this step a new hub cannot read its job store.
fn step_8(_b: &saman::Blocking, tx: &urdr::Transaction<'_>) -> urdr::Result<()> {
    renamed::rewrite(tx)
}

/// 8 to 9 (runner faults, item 4: what the user set on a runner is its registry record's only): this machine's switches
/// (`local_switch`) and opt-in features (`local_feature`) leave the file. Nothing moves to another store: this machine's
/// record starts at its defaults, and the user sets again what they had set.
const STEP_9: &str = "drop table local_switch; drop table local_feature;";

/// 9 to 10 (H4 of the 2026-12-21 utilization audit): `rq_history.tokens_max`, the most jobserver tokens the run's pool
/// held (`forseti::RowSizing::tokens`): a pass that ran as many compilers as it had tokens was bound by them, and says
/// nothing of the key's own parallelism. Every row that exists has 0: none was recorded.
const STEP_10: &str = TOKENS_COLUMN;

/// The `tokens_max` column: a fresh file has it from its start, an older one from [`STEP_10`].
const TOKENS_COLUMN: &str =
    "alter table rq_history add column tokens_max integer not null default 0;";

/// 10 to 11 (audit D2/M5: a runner's fitness is one record): `runner_health.body` (the bundle's health) becomes
/// `runner_health.fitness` (`leidangr::runners::fitness::Fitness`: the health inside it, with the strikes, the bench,
/// the checks that could not tell and the day's link losses, which before lived only in the queue's memory and ended
/// with a hub restart). Each row keeps its health and starts with no strike.
const STEP_11: &str = "alter table runner_health rename column body to fitness; \
update runner_health set fitness = json_object('health', json(fitness), 'strikes', json('[]'), 'in_a_row', 0, \
 'bench', null, 'unknown', json_object('count', 0, 'since', 0, 'words', ''), 'lost', json('[0,0]'));";

/// Step 12 (2026-12-21): the file listing of a job goes with its end (only a live job's is read); the listings that
/// ended jobs left (1.3 GB on the installed hub, one of 0.6 MB for each job) go. The update compacts a migrated file.
const STEP_12: &str =
    "delete from job_units where job in (select id from job where phase = 'ended');";

/// 12 to 13 (2026-12-21, the one estimator): `rq_history.predicted` and `rq_history.warm_figure_mib` go. The estimate
/// reads a row's warm mode from what the run measured (`warm`), and no reader was left for the offer's guess or its
/// figure. Every other value of a row stays.
const STEP_13: &str = "alter table rq_history drop column predicted; \
alter table rq_history drop column warm_figure_mib;";

/// 13 to 14 (2026-12-22, the manager's call: two facts shared the word "warm"): `rq_history.warm` (the start found its
/// slot and images in place) is named `in_place`, each row's value kept. The warm mode of a row is its `reuse`.
const STEP_14: &str = "alter table rq_history rename column warm to in_place;";

/// 14 to 15 (2026-12-23, a pass needs evidence): `job_unit_pass.empty`, 1 for a unit that ran no test in a run whose tests
/// were counted. A record of 0 tests alone does not say it: a stage with no report (a lint) counts none. The rows of a job
/// that counted tests are marked; the record of a project (`.`) has 0 for another reason (its rows name the unit).
const STEP_15: &str = "alter table job_unit_pass add column empty integer not null default 0; \
update job_unit_pass set empty = 1 where tests = 0 and unit <> '.' \
 and job in (select job from job_tests where ran > 0);";

/// The `empty` column: a fresh file has it from its start, an older one from [`STEP_15`].
const EMPTY_COLUMN: &str = "alter table job_unit_pass add column empty integer not null default 0;";

/// 15 to 16 (2026-12-24, the usual need): `rq_history.disturbed`, 1 for a run that was paused while it ran. Such a run was
/// not kept before; its peak counts now for the key's memory, and its times still count for nothing. Every row that exists
/// has 0: it was not paused.
const STEP_16: &str = DISTURBED_COLUMN;

/// 16 to 17 (the job record, 2026-12-25): the facts of a job that are listed or searched get columns of `job`; every
/// body is written in the form of [`crate::runners::job::blobs`] (repeated values once, no fact twice); and the test rows of
/// `job_tests` and of the check records are kept by digest ([`crate::runners::job::testrows`]). A body or a row that does not
/// parse stays as it is, and the start says it as before.
fn step_17(_b: &saman::Blocking, tx: &urdr::Transaction<'_>) -> urdr::Result<()> {
    let refused = |e: villa::Error| urdr::Error::Refused(e.message().to_string());
    tx.execute_batch(RECORD_COLUMNS)?;
    let cells = |sql: &str| -> urdr::Result<Vec<(String, String)>> {
        tx.prepare(sql)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    };
    let mut lists = Default::default();
    for (id, body) in cells("select id, body from job")? {
        let Ok(mut job) = blobs::decode_job(tx, &body, &mut lists) else {
            continue;
        };
        if job.phase.ended().is_some() {
            job.drop_work();
        }
        let (body, values) = blobs::encode_job(&job).map_err(refused)?;
        for (digest, text) in values {
            tx.execute(blobs::KEEP, (digest, text))?;
        }
        tx.execute("update job set body = ?2 where id = ?1", (&id, &body))?;
        columns::set(tx, &job).map_err(refused)?;
    }
    for (job, text) in cells("select job, rows from job_tests where rows != '[]'")? {
        let Ok(rows) = serde_json::from_str::<Vec<runstav::methods::runners::TestRow>>(&text)
        else {
            continue;
        };
        let kept = testrows::keep(tx, &rows).map_err(refused)?;
        tx.execute(
            "update job_tests set rows = ?2 where job = ?1",
            (&job, kept.to_string()),
        )?;
    }
    for (at, column) in [(At::Rec, "rec"), (At::Ended, "ended")] {
        let sql = format!("select id, {column} from job_check where {column} is not null");
        for (id, text) in cells(&sql)? {
            let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            // a record with rows that do not parse keeps them as they are
            if testrows::pack(tx, at, &mut v).is_ok() {
                tx.execute(
                    &format!("update job_check set {column} = ?2 where id = ?1"),
                    (&id, v.to_string()),
                )?;
            }
        }
    }
    Ok(())
}

/// 17 to 18 (2026-12-26, one owner of a lost runner's grace): a detached job waits for no time of its own row any more; its
/// attempt holds the grace (`attempt.body`). The body's `grace_until` stays in the older rows, where nothing reads it.
/// From this step on a row can also hold what the build before cannot read: the reasons `LastAttempt`, `LogAside` and
/// `OverCeiling` of a job that waits.
const STEP_18: &str = "update job set due_at = null where phase = 'detached';";

/// 18 to 19 (2026-12-27, the disk's recording): `rq_disk`, one row for each attempt that started on a runner.
const STEP_19: &str = DISK_RUNS;

/// The `rq_disk` table: a fresh file has it from its start, an older one from [`STEP_19`]. `facts` 0: what the attempt did
/// on the disk is not known (it was lost, or its runner did not say it). `minutes` is a JSON list
/// (`forseti::disk_learn::Minute`). `late` 1: its `started` frame never came.
const DISK_RUNS: &str = "\
create table rq_disk(job text not null, attempt integer not null, machine text not null, priority integer not null, \
 started integer not null, ended integer, disk_job integer not null, by_hand integer not null default 0, \
 facts integer not null default 0, read_mib integer not null default 0, written_mib integer not null default 0, \
 minutes text not null default '[]', late integer not null default 0, primary key(job, attempt)); \
create index rq_disk_started on rq_disk(started);";

/// The columns of `job` beside its body ([`crate::runners::job::columns`]): a fresh file has them from its start, an older one
/// from [`step_17`].
const RECORD_COLUMNS: &str = "\
alter table job add column kind text; \
alter table job add column session text; \
alter table job add column submitted integer; \
alter table job add column name text; \
alter table job add column project text; \
alter table job add column verdict text; \
alter table job add column stage text; \
alter table job add column stage_digest text;";

/// The `disturbed` column: a fresh file has it from its start, an older one from [`STEP_16`].
const DISTURBED_COLUMN: &str =
    "alter table rq_history add column disturbed integer not null default 0;";

/// 19 to 20 (2026-12-31, the first estimate of a new key): `rq_history.work`, what work the run did
/// (`forseti::history::work_of`). Every row that exists says nothing.
const STEP_20: &str = WORK_COLUMN;

/// The `work` column: a fresh file has it from its start, an older one from [`STEP_20`].
const WORK_COLUMN: &str = "alter table rq_history add column work text not null default '';";

/// The rewrite of [`step_8`]: the JSON columns that can hold a verdict, a requeue, a frozen reason or a wait reason.
pub(crate) mod renamed {
    use serde_json::{Value, json};

    /// The text a cell must hold to need the rewrite (the cheap filter before a parse).
    const MARKS: [&str; 3] = ["Evicted", "Ladder", "ExternalLoad"];

    /// `(table, column)` of every JSON cell that can hold one of the old names; each table has a rowid.
    const CELLS: [(&str, &str); 14] = [
        ("job", "body"),
        ("attempt", "body"),
        ("job_input", "body"),
        ("job_units", "body"),
        ("job_listing", "body"),
        ("job_tests", "rows"),
        ("job_check", "rec"),
        ("job_check", "ended"),
        ("job_unit_reads", "body"),
        ("runner_health", "body"),
        ("rq_history", "verdict"),
        ("rq_rows", "verdict"),
        ("artifact_copy", "body"),
        ("outbox", "payload"),
    ];

    /// Every cell of [`CELLS`] that names an old value, written again with the new names.
    pub fn rewrite(c: &urdr::Connection) -> urdr::Result<()> {
        for (table, column) in CELLS {
            let filter = MARKS
                .iter()
                .map(|m| format!("instr({column}, '{m}') > 0"))
                .collect::<Vec<_>>()
                .join(" or ");
            let cells: Vec<(i64, String)> = c
                .prepare(&format!(
                    "select rowid, {column} from {table} where {column} is not null and ({filter})"
                ))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            for (rowid, text) in cells {
                let Ok(mut v) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if value(&mut v) {
                    c.execute(
                        &format!("update {table} set {column} = ?2 where rowid = ?1"),
                        (rowid, v.to_string()),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// V with the new names; true when it changed.
    pub fn value(v: &mut Value) -> bool {
        match v {
            Value::String(s) => match s.as_str() {
                "Evicted" | "Ladder" => {
                    *s = "Shed".into();
                    true
                }
                "LadderStop" => {
                    *v = json!({"NoRoom": {"need_mib": 0, "free_mib": 0}});
                    true
                }
                _ => false,
            },
            Value::Array(items) => {
                // every item, never a short circuit: each one may hold an old name
                let mut changed = false;
                for i in items {
                    changed |= value(i);
                }
                changed
            }
            Value::Object(map) => {
                if map.len() == 1 && map.contains_key("ExternalLoad") {
                    *v = json!({"Control": {"need_mib": 0, "signal": null, "pct": 0}});
                    return true;
                }
                let mut changed = false;
                for old in ["Evicted", "Ladder"] {
                    if let Some(x) = map.remove(old) {
                        map.insert("Shed".into(), x);
                        changed = true;
                    }
                }
                for i in map.values_mut() {
                    changed |= value(i);
                }
                changed
            }
            _ => false,
        }
    }
}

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

/// The `local_switch` table of [`STEP_2`]; [`STEP_9`] drops it, and a fresh file never has it.
const LOCAL_SWITCH: &str =
    "create table local_switch(name text primary key, value integer not null);";

/// The tables jobs.db holds that came from `runtime.db`, in the order they are made.
const TABLES: &str = "\
create table rq_history(key text not null, machine text not null, in_place integer not null, \
 wall real not null, cpu real not null, peak_mib integer, verdict text not null, at real not null, \
 io_mib integer not null default 0, censored_mem integer not null default 0, cap_mib integer, \
 reserve_mib integer, cores integer, jobs integer not null default 0, reuse text not null default 'same-epoch', \
 censored_cpu integer not null default 0, units text not null default '[]'); \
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
create table runner_health(name text primary key, fitness text not null); \
create table runner_allow(project text not null, class text not null, body text not null, \
 primary key (project, class));";

/// The whole of jobs.db: the tables above, then the general outbox, version counters and kept commands.
fn create() -> String {
    format!(
        "{TABLES}\n{}\n{}\n{}\n{MEM_BASIS_COLUMN}\n{PEAK_PAR_COLUMN}\n{TOKENS_COLUMN}\n{DISTURBED_COLUMN}\n{EMPTY_COLUMN}\n{JOB_BLOB}\n{RECORDED}\n{RECORD_COLUMNS}\n{DISK_RUNS}\n{WORK_COLUMN}",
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
        urdr::schema::Step {
            to: 8,
            up: urdr::schema::Up::Rust(step_8),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 9,
            up: urdr::schema::Up::Sql(STEP_9),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 10,
            up: urdr::schema::Up::Sql(STEP_10),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 11,
            up: urdr::schema::Up::Sql(STEP_11),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 12,
            up: urdr::schema::Up::Sql(STEP_12),
            foreign_keys_off: false,
        },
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
        urdr::schema::Step {
            to: 16,
            up: urdr::schema::Up::Sql(STEP_16),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 17,
            up: urdr::schema::Up::Rust(step_17),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 18,
            up: urdr::schema::Up::Sql(STEP_18),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 19,
            up: urdr::schema::Up::Sql(STEP_19),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 20,
            up: urdr::schema::Up::Sql(STEP_20),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::None,
    commit: Some(urdr::schema::Commit::Durable),
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// The spec of the file at PATH: 0600, WAL, `Commit::Durable` (`synchronous=FULL`). This spec only makes the file
/// (`make`) and opens it for a test; the runners' job store opens it on its urdr store (`leidangr::runners::job::store`).
fn spec(path: PathBuf, must_exist: bool) -> urdr::StoreSpec {
    urdr::StoreSpec {
        path,
        mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
        must_exist,
        schema: Some(&SCHEMA),
    }
}

/// [`make_at`] with the file in HUB_DIR.
#[cfg(any(test, feature = "test-support"))]
pub fn make(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<bool> {
    make_at(b, &Stores::under(hub_dir))
}

/// Make (or migrate) the `jobs.db` of STORES and close it again, with no thread: the runners' job store
/// (`leidangr::runners::job::Store`) is the one connection that writes the file afterwards. Whether the file was there. With
/// a state file, one that is not there is an error ([`Stores::to_open`]).
pub fn make_at(b: &saman::Blocking, stores: &Stores) -> villa::Result<bool> {
    let path = stores.to_open(b, Kind::Jobs)?;
    let spec = spec(path.clone(), stores.must_exist(runstav::stores::Kind::Jobs));
    let was_there = eitri::fs::present(b, &path);
    urdr::open_store(b, &spec)
        .map(|_| was_there)
        .map_err(|e| match e {
            urdr::Error::Busy { .. } => {
                villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
            }
            e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
        })
}

/// Open (or make) `jobs.db` in HUB_DIR on its own store thread: for a test that reads or writes the file beside the
/// queue's store, and the one that stands in for it.
#[cfg(any(test, feature = "test-support"))]
pub fn open(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = Stores::under(hub_dir).file(Kind::Jobs);
    let spec = spec(path.clone(), false);
    let fail = |e: urdr::Error| match e {
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    };
    let (store, handle) = urdr::Store::spawn(b, spec).map_err(fail)?;
    // a request of jobs.db that stands still stops the queue: the watchdog says `degraded`, it holds no ping
    store.beat().set_health(saman::beat::Health::Service);
    Ok((store, handle))
}

#[cfg(test)]
mod tests {
    // the committed dump is what the code makes; migrated equals fresh from every dump; a second open is current
    urdr::schema_tests!(super::SCHEMA);

    /// The file is opened in the folder of its number, and one that is not there is not made.
    #[test]
    fn the_file_is_opened_in_the_folder_of_its_number() {
        use runstav::stores::{Kind, Numbers, Stores};
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let numbers = Numbers::WITHOUT_STATE_FILE.with(Kind::Jobs, 3);
            let stores = Stores::at(dir.path(), dir.path(), numbers);
            eitri::fs::create_dir_all(b, stores.folder(Kind::Jobs)).unwrap();
            let missing = super::make_at(b, &stores).unwrap_err();
            let file = stores.file(Kind::Jobs);
            assert!(
                missing.message().contains(&*file.to_string_lossy()),
                "{missing}"
            );
            assert!(!eitri::fs::present(b, &file), "none is made");
            // as an update makes it, in its own folder
            assert!(
                !super::make(b, &stores.folder(Kind::Jobs)).unwrap(),
                "a new file"
            );
            assert!(super::make_at(b, &stores).unwrap(), "the same file");
            let first = Stores::under(dir.path()).file(Kind::Jobs);
            assert!(!eitri::fs::present(b, first), "none at number 0");
        });
    }

    /// The number of the chain's last step: where every migration ends (a new step moves it, no test names it).
    fn newest() -> String {
        super::SCHEMA.steps.last().map_or(1, |s| s.to).to_string()
    }

    /// [D] (the c41 install, 2026-12-20: "jobs.db: unknown variant `Evicted`" stopped the runners) A jobs.db at 7 that a
    /// hub of the older names wrote opens at 8, and every old name reads as its new meaning.
    #[test]
    fn a_jobs_db_at_7_with_the_old_names_opens_with_the_new_ones() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/7.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '7')", [])
                    .unwrap();
                let job = serde_json::json!({
                    "id": "j1",
                    "phase": {"Waiting": {"requeue": "Ladder", "refusals": [{"reason": "LadderStop"}]}},
                    "ends": [{"verdict": "Evicted"}, {"verdict": {"Infra": "Evicted by hand"}}],
                    "frozen": {"why": {"ExternalLoad": {"available_mib": 1, "floor_mib": 2, "ours_mib": 3, "others_mib": 4}}},
                    "counts": {"Evicted": 2},
                });
                c.execute(
                    "insert into job(id, phase, body) values ('j1', 'waiting', ?1)",
                    [job.to_string()],
                )
                .unwrap();
                c.execute(
                    "insert into rq_history(key, machine, warm, wall, cpu, verdict, at) \
                     values ('k', 'm', 0, 1.0, 1.0, '\"Evicted\"', 1.0)",
                    [],
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let n: String = c
                .query_row("select value from meta where key = 'schema'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(n, newest(), "at the newest number");
            let body: String = c
                .query_row("select body from job where id = 'j1'", [], |r| r.get(0))
                .unwrap();
            let got: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                got,
                serde_json::json!({
                    "id": "j1",
                    "phase": {"Waiting": {"requeue": "Shed", "refusals": [{"reason": {"NoRoom": {"need_mib": 0, "free_mib": 0}}}]}},
                    "ends": [{"verdict": "Shed"}, {"verdict": {"Infra": "Evicted by hand"}}],
                    "frozen": {"why": {"Control": {"need_mib": 0, "signal": null, "pct": 0}}},
                    "counts": {"Shed": 2},
                })
            );
            let verdict: String = c
                .query_row("select verdict from rq_history", [], |r| r.get(0))
                .unwrap();
            assert_eq!(verdict, "\"Shed\"");
            // the new names are what this build reads
            let v: forseti::Verdict = serde_json::from_str(&verdict).unwrap();
            assert_eq!(v, forseti::Verdict::Shed);
        })
    }

    /// [D] (runner faults, item 4: what the user set on a runner is the registry record's only) A jobs.db at 8 opens at
    /// the newest number without this machine's switch and feature tables; the other rows stay.
    #[test]
    fn a_jobs_db_at_8_opens_at_9_without_this_machines_tables() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/8.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '8')", [])
                    .unwrap();
                c.execute_batch(
                    "insert into local_switch(name, value) values ('jobs', 0); \
                     insert into local_feature(project, body) values ('p1', '[\"build-net\"]'); \
                     insert into runner_health(name, body) values ('r1', '\"Unproven\"');",
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let n: String = c
                .query_row("select value from meta where key = 'schema'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(n, newest(), "at the newest number");
            let tables: i64 = c
                .query_row(
                    "select count(*) from sqlite_schema where type = 'table' \
                     and name in ('local_switch', 'local_feature')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(tables, 0, "this machine's tables are gone");
            let health: i64 = c
                .query_row("select count(*) from runner_health", [], |r| r.get(0))
                .unwrap();
            assert_eq!(health, 1, "the other rows stay");
        })
    }

    /// [D] (audit D2/M5: a bench ended with a hub restart) A jobs.db at 10 opens at 11 with each runner's health inside
    /// its fitness record, which this build reads: the health kept, no strike, no bench.
    #[test]
    fn a_jobs_db_at_10_opens_with_the_health_inside_the_fitness() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/10.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '10')", [])
                    .unwrap();
                c.execute_batch(
                    "insert into runner_health(name, body) values ('r1', '{\"Healthy\":{\"at\":7}}'); \
                     insert into runner_health(name, body) values ('r2', '\"Unproven\"');",
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let read = |name: &str| -> crate::runners::fitness::Fitness {
                let text: String = c
                    .query_row(
                        "select fitness from runner_health where name = ?1",
                        [name],
                        |r| r.get(0),
                    )
                    .unwrap();
                serde_json::from_str(&text).unwrap()
            };
            let r1 = read("r1");
            assert_eq!(
                r1.health(),
                &crate::runners::health::Health::Healthy { at: 7 }
            );
            assert_eq!((r1.bench(), r1.count()), (None, 0));
            assert_eq!(
                read("r2").health(),
                &crate::runners::health::Health::Unproven
            );
        })
    }

    /// [D] (the installed hub, 2026-12-21: 1.3 GB of listings of ended jobs) A jobs.db at 11 opens at 12 without the
    /// file listings of its ended jobs; a live job's listing stays.
    #[test]
    fn a_jobs_db_at_11_opens_without_the_listings_of_ended_jobs() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/11.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '11')", [])
                    .unwrap();
                c.execute_batch(
                    "insert into job(id, phase, body) values ('xe', 'ended', '{}'), ('xl', 'running', '{}'); \
                     insert into job_units(job, body) values ('xe', '[]'), ('xl', '[]');",
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let left: Vec<String> = c
                .prepare("select job from job_units order by job")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(left, vec!["xl".to_string()]);
        })
    }

    /// [D] a jobs.db at 17 opens with no time of its own for a detached job: its attempt's grace is the one that ends it. The
    /// times of the other jobs stay.
    #[test]
    fn a_jobs_db_at_17_opens_with_no_due_time_for_a_detached_job() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/17.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '17')", [])
                    .unwrap();
                c.execute_batch(
                    "insert into job(id, phase, due_at, body) values \
                     ('xd', 'detached', 900, '{}'), ('xr', 'ready', 800, '{}');",
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let due: Vec<(String, Option<i64>)> = c
                .prepare("select id, due_at from job order by id")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(
                due,
                vec![("xd".to_string(), None), ("xr".to_string(), Some(800))]
            );
        })
    }

    /// [D] a jobs.db of an installed hub (17, 18) opens with an empty recording of the disk, and its history, its pass records
    /// and its jobs are what they were, column for column. Catches: a step that fails on a real file, after which urdr starts
    /// the file empty.
    #[test]
    fn a_jobs_db_at_17_or_18_opens_with_its_rows_and_an_empty_disk_recording() {
        urdr::schema::testing::as_the_update();
        const ROWS: [&str; 3] = [
            "select json_array(key, machine, in_place, wall, cpu, peak_mib, verdict, at, io_mib, censored_mem, cap_mib, \
             reserve_mib, cores, jobs, reuse, censored_cpu, units, mem_basis, peak_par, tokens_max, disturbed) \
             from rq_history order by at",
            "select json_array(stage, unit, key, job, at, tests, empty) from job_unit_pass order by unit",
            "select json_array(id, phase, due_at, body, name, stage) from job order by id",
        ];
        let rows = |c: &urdr::Connection| -> Vec<String> {
            ROWS.iter()
                .flat_map(|sql| {
                    let mut st = c.prepare(sql).unwrap();
                    let all = st.query_map([], |r| r.get::<_, String>(0)).unwrap();
                    all.map(Result::unwrap).collect::<Vec<_>>()
                })
                .collect()
        };
        for (number, dump) in [
            (17, include_str!("../schema/jobs.db/17.sql")),
            (18, include_str!("../schema/jobs.db/18.sql")),
            (19, include_str!("../schema/jobs.db/19.sql")),
        ] {
            urdr::schema::testing::with_token(|b| {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("jobs.db");
                eitri::create_new(b, &path, 0o600).unwrap();
                let before = {
                    let c = urdr::open_scratch(&path).unwrap();
                    c.execute_batch(
                        "create table if not exists meta(key text primary key, value text not null)",
                    )
                    .unwrap();
                    c.execute_batch(dump).unwrap();
                    c.execute_batch(&format!(
                        "insert into meta(key, value) values ('schema', '{number}'); \
                         insert into rq_history(key, machine, in_place, wall, cpu, peak_mib, verdict, at, io_mib, \
                          cap_mib, reuse, mem_basis, peak_par, tokens_max, disturbed) values \
                          ('k', 'r1', 1, 60.5, 120.0, 900, 'Pass', 10.0, 70, 2048, 'cold', 1, 6, 8, 0), \
                          ('k', 'r1', 0, 61.0, 121.0, 950, 'Fail', 20.0, 0, null, 'same-epoch', 1, 0, 0, 1); \
                         insert into job_unit_pass(stage, unit, key, job, at, tests, empty) values \
                          ('s', 'u1', 'k', 'xp', 1, 5, 0), ('s', 'u2', 'k', 'xp', 1, 0, 1); \
                         insert into job(id, phase, due_at, body, name, stage) values \
                          ('xr', 'ready', 800, '{{}}', 'n', 's');"
                    ))
                    .unwrap();
                    rows(&c)
                };
                assert_eq!(before.len(), 5);
                super::make(b, dir.path()).unwrap();
                let c = urdr::open_scratch(&path).unwrap();
                assert_eq!(rows(&c), before, "from {number}");
                let one = |sql: &str| c.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
                assert_eq!(one("select value from meta where key = 'schema'"), newest());
                assert_eq!(one("select cast(count(*) as text) from rq_disk"), "0");
            })
        }
    }

    /// [D] a jobs.db at 14 opens with the units that ran no test marked `empty`: a record of 0 tests of a job that counted
    /// some. A record with tests, one of a job that counted none (a lint), and the project's record are not marked.
    #[test]
    fn a_jobs_db_at_14_opens_with_its_empty_units_marked() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/14.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '14')", [])
                    .unwrap();
                c.execute_batch(
                    "insert into job_tests(job, ran, failed) values ('xt', 5, 0); \
                     insert into job_unit_pass(stage, unit, key, job, at, tests) values \
                      ('s', 'full', 'k', 'xt', 1, 5), ('s', 'none', 'k', 'xt', 1, 0), \
                      ('s', '.', 'k', 'xt', 1, 0), ('l', 'lint', 'k', 'xl', 1, 0);",
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let marked: Vec<String> = c
                .prepare("select unit from job_unit_pass where empty = 1")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(marked, vec!["none".to_string()]);
        })
    }

    /// [D] (the manager's call, 2026-12-22: two facts shared the word "warm") A jobs.db at 13 opens with
    /// `rq_history.warm` (a start that found its slot and images in place) named `in_place`, each row's value kept; the
    /// warm mode is the row's `reuse`, and no column of that name is left.
    #[test]
    fn a_jobs_db_at_13_opens_with_the_in_place_column() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../schema/jobs.db/13.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '13')", [])
                    .unwrap();
                c.execute(
                    "insert into rq_history(key, machine, warm, wall, cpu, verdict, at) \
                     values ('k', 'm', 1, 1.0, 1.0, '\"Pass\"', 1.0)",
                    [],
                )
                .unwrap();
            }
            super::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let columns: Vec<String> = c
                .prepare("select name from pragma_table_info('rq_history') where name in ('warm', 'in_place')")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(columns, vec!["in_place".to_string()]);
            let kept: i64 = c
                .query_row("select in_place from rq_history", [], |r| r.get(0))
                .unwrap();
            assert_eq!(kept, 1);
        })
    }
}
