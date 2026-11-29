//! `<state>/hub/runtime.db`: the hub's own recovery state (design 3.3), through urdr (0600, WAL, `synchronous=FULL`).
//!
//! - `proc` (1): the processes the hub started, reaped when a crashed hub left them.
//! - `msession` (2): the sessions whose `mcp.sock` the hub minted ([`crate::sessions`]), bound again at the next start
//!   while their owner lives.
//! - `registration` and `kv` (3): the gateway's registrations, by the SHA-256 of their token (never the token), pruned
//!   with their owner; and `gateway_port` and `providers` (the last good provider table, which holds no key)
//!   ([`crate::gateway`]).
//! - `msession.profile` and `msession.tools` (4): the profile a session runs as and its tool sets (`{"tracker": B}`,
//!   none when the profile says nothing), so a socket bound again serves the same tools.
//!
//! - `asession` (5): the agent sessions the hub holds (id, name, profile, role, cwd, task, job, ACP session id,
//!   enforced, parent), so a restart knows what it held ([`crate::agents`]); from 11 also `machine`, where the user
//!   moved the session's next jobs (`machines/move`, [`crate::runners::queue::Kept`]).
//! - `op` (6): the touched-folder ledger (`kind = 'touched'`): the run folders a sandboxed agent worked in, so plain
//!   git never runs there, across restarts ([`crate::runner::git`]).
//!
//! - `wake` (7): a job's end that has to reach the session that started it, on file until the session's row holds its
//!   prompt (deleted in the transaction that writes that row), so a restart wakes once ([`crate::agents::wake`]).
//!
//! - `delegation` (8): the cells a manager handed a worker (`sid` → JSON), so a restarted worker never runs wider than
//!   its manager delegated ([`crate::manager`]); a worker whose row is missing gets nothing and a card.
//!
//! - the queue (9; `rq_history.io_mib` 15): `rq_history` and `rq_rows`, the runners design's §7.4 columns
//!   ([`crate::runners::queue`]); its job tables went with the job store (21).
//!
//! - the plugins (10): `plugin` (the hash last seen on disk, the hash the user approved with when and the manifest's
//!   whole reach as JSON, and whether it is switched on) and `plugin_kv` (a plugin's key-value store, shared by the
//!   projects it is enabled in) ([`crate::plugins`]). Approvals live here and in no settings file, so a settings file
//!   copied to another machine never approves code.
//!
//! - the disk register (12): `disk_items` (each machine's items as its last report had them: kind, owner, bytes, last
//!   use, state, who pinned it) and `disk_evictions` (every eviction, carried out or refused, with its reason)
//!   ([`crate::runners::disk`]).
//! - the project registry (13): `projects` (the hub-assigned id, the display name, the origin URL and the sorted,
//!   comma-joined root commits the user registered) and `project_clones` (each clone's git common dir, the project it
//!   maps to and the root commit its mapping is re-checked by) ([`crate::runners::projects`]).
//! - the filesystem history (16): `disk_fs` (each machine's btrfs allocation at every report: unallocated, data and
//!   metadata chunks used and total, the reclaim counters and the `dynamic_reclaim` switch), and `disk_evictions.freed`
//!   (what the filesystem gave back around an eviction) ([`crate::runners::disk`]).
//! - the artifact index (14): `artifacts`, dropped in 22: the artifacts are the job store's (`job_artifact`).
//!
//! - the passes (17): `job_unit_pass` (one row per stage identity, unit and key: the job that passed it, when, and its
//!   tests) and `job_listing` (the units a job's stage listed): views of the job store, written by `Store::apply_ended`
//!   in the transaction that ends the job.
//! - the rest of the job store (23): `job_presence` (what each runner holds), `job_tests`, `job_meta` (the instance and
//!   the version), `job_cmd` (the outcome of each `(actor, req)`), `job_check` (the checks), `runner_health`,
//!   `runner_allow` and `local_feature`; and the general outbox (24).
//!
//! The schema is changed in place, with no migration: a store of another schema is deleted and made again.
//!
//! - the wait history (18): `rq_wait`, dropped in 22: a job's waits are read off its phase history (`job_event`).
//! - the resource graph's events (19): `graph_event` (every edge added or removed: time, `add` or `del`, the two
//!   nodes, the edge's name and a note), pruned at 14 days ([`crate::runners::graph`]).
//! - the job store (20): `job` (one row per job: its phase's word, when it ended, and the whole job as JSON, its phase
//!   with its typed reason in it: the job's only truth), `job_artifact` (each artifact key's row: the job that builds
//!   it, where it was evicted) and `job_event` (each job's phase history, what `jobs why` shows)
//!   (`leidangr::runners::job`).
//! - the job store's inputs and attempts (21): `job_input` (each job's frozen inputs as JSON) and `attempt` (each
//!   attempt on a runner as the attempt protocol has it, written through); `rq_job`, `rq_attempt`, `rq_offer`,
//!   `rq_admission`, `rq_detached` and `rq_input` are dropped (jobs queued at the switch are lost).
//! - the artifacts and waits as views of the job store (22): `job_artifact` is made again with one row per key and
//!   role (project, kind, use, size, its builder, where it was evicted, pins and last use in its body: where it is comes
//!   from its builder's phase); `artifacts` and `rq_wait` are dropped (the artifacts known at the switch are built
//!   again).
//! - a session's life (in `asession`, 5): `life`, `since`, `turn`, `holds`, `queue`, `relaunches`, `rev` and
//!   `ended_at`, the one store of an agent session's state (`einherjar::session::store`; a write lands only over an
//!   older `rev`), and `meta`, its notes (topic note, design document, module env). An ended session's row is its
//!   tombstone, pruned after `agents.ended-days` (the index on `ended_at`, in 5).
//!
//! No migrations before launch (the user, 2026-11-29): the schema changes in place, and a file of any other schema,
//! older or newer (left by a newer binary before an `update --back`), is deleted with its `-wal` and `-shm` and a new
//! one made, never opened and never kept aside ([`reset_on_mismatch`], the one function that decides it).  It loses the
//! sessions it held: their sockets do not come back after the restart, which is accepted (installs are disposable).

use std::path::Path;

/// The schema, as data.
pub const MIGRATIONS: &[(u32, &str)] = &[
    (
        1,
        "create table proc(id integer primary key, purpose text not null, pid integer, start_time integer, \
         pgid integer, boot_id text, at real);",
    ),
    (
        2,
        "create table msession(sid text primary key, agent text not null, job text, task text, cwd text, \
         owner integer not null, owner_start integer not null, at real not null);",
    ),
    (
        3,
        "create table registration(hash text primary key, class text not null default 'agent', listener text not null, \
         job text, task text, agent text, chain text not null, budget real, openrouter text, owner integer, \
         owner_start integer, at real not null); \
         create table kv(key text primary key, value text not null);",
    ),
    (
        4,
        "alter table msession add column profile text; alter table msession add column tools text;",
    ),
    (
        5,
        "create table asession(sid text primary key, name text not null, profile text not null, role text, \
         cwd text, task text, job text, acp text, enforced integer not null default 0, parent text, \
         at real not null, life text, since integer, turn text, holds text, queue text, meta text, \
         relaunches text, rev integer, ended_at integer); \
         create index asession_ended on asession(ended_at);",
    ),
    (
        6,
        "create table op(folder text not null, kind text not null, at real not null, \
         primary key(folder, kind));",
    ),
    (
        7,
        "create table wake(job text primary key, session text not null, at real not null);",
    ),
    (
        8,
        "create table delegation(sid text primary key, cells text not null, at real not null);",
    ),
    (
        9,
        "create table rq_job(id text primary key, spec text not null, own integer not null, \
         effective integer not null, trust text not null, pin text, project text not null, input_key text, \
         state text not null, submitted real not null, attempt integer not null default 0); \
         create table rq_attempt(job text not null, attempt integer not null, nonce text not null, \
         runner text not null, placed real not null, grant text, state text not null, verdict text, \
         log_offset integer not null default 0, primary key(job, attempt)); \
         create table rq_offer(id integer primary key, job text not null, attempt integer not null, \
         runner text not null, sent real not null, expires real not null); \
         create table rq_admission(job text not null, attempt integer not null, runner text not null, \
         grant text not null, admitted real not null, primary key(job, attempt)); \
         create table rq_detached(job text not null, attempt integer not null, runner text not null, \
         since real not null, grace_until real not null, reason text not null, primary key(job, attempt)); \
         create table rq_input(key text primary key, commit_sha text not null, tree text, manifest_hash text, \
         manifest blob, extras text, created real not null, last_used real not null); \
         create table rq_history(key text not null, machine text not null, warm integer not null, \
         wall real not null, cpu real not null, peak_mib integer, verdict text not null, at real not null); \
         create index rq_history_key on rq_history(key, machine, at); \
         create table rq_rows(job text not null, attempt integer not null, row text not null, \
         verdict text not null, machine text not null, primary key(job, attempt, row));",
    ),
    (
        10,
        "create table plugin(name text primary key, hash text not null, approved_hash text, approved_at real, \
         enabled integer not null default 1, approved_reach text); \
         create table plugin_kv(plugin text not null, key text not null, value blob not null, \
         primary key(plugin, key));",
    ),
    (11, "alter table asession add column machine text;"),
    (
        12,
        "create table disk_items(machine text not null, id text not null, kind text not null, owner text not null, \
         bytes integer not null, last_used integer not null, state text not null, pinned_by text, \
         primary key(machine, id)); \
         create table disk_evictions(machine text not null, id text not null, kind text not null, \
         owner text not null, bytes integer not null, why text not null, at integer not null, refused text);",
    ),
    (
        13,
        "create table projects(id text primary key, name text not null unique, origin text not null, \
         roots text not null); \
         create table project_clones(common_dir text primary key, project text not null, root text not null);",
    ),
    (
        14,
        "create table artifacts(key text not null, role text not null, project text not null, kind text not null, \
         use_ text not null, route text, runner text, job text, state text not null, size integer not null, \
         made integer not null, last_used integer not null, pins text not null, primary key(key, role));",
    ),
    (
        15,
        "alter table rq_history add column io_mib integer not null default 0;",
    ),
    (
        16,
        "create table disk_fs(machine text not null, at integer not null, unallocated integer not null, \
         data_used integer not null, data_total integer not null, meta_used integer not null, \
         meta_total integer not null, reclaim_count integer, reclaim_bytes integer, dynamic_reclaim integer, \
         primary key (machine, at)); \
         alter table disk_evictions add column freed integer;",
    ),
    (
        17,
        "create table job_unit_pass(stage text not null, unit text not null, key text not null, \
         job text not null, at integer not null, tests integer not null, primary key (stage, unit, key)); \
         create index job_unit_pass_job on job_unit_pass(job); \
         create table job_listing(job text primary key, stage text not null, tree text not null, \
         body text not null); \
         create index job_listing_at on job_listing(stage, tree);",
    ),
    (
        18,
        "create table rq_wait(job text not null, at integer not null, kind text not null, reason text not null, \
         ended integer, primary key (job, at)); \
         create index rq_wait_ended on rq_wait(ended);",
    ),
    (
        19,
        "create table graph_event(id integer primary key, at integer not null, kind text not null, \
         src text not null, dst text not null, edge text not null, note text not null default ''); \
         create index graph_event_at on graph_event(at); \
         create index graph_event_src on graph_event(src, at);",
    ),
    (
        20,
        "create table job(id text primary key, phase text not null, ended_at integer, due_at integer, \
         rev integer not null default 0, body text not null); \
         create index job_phase on job(phase, ended_at); \
         create index job_due on job(due_at); \
         create table job_artifact(key text primary key, builder text not null, body text not null); \
         create table job_event(id integer primary key, job text not null, at integer not null, \
         phase text not null); \
         create index job_event_job on job_event(job, id);",
    ),
    (
        21,
        "create table job_input(job text primary key, body text not null); \
         create table attempt(job text not null, n integer not null, body text not null, primary key(job, n)); \
         drop table rq_job; drop table rq_attempt; drop table rq_offer; drop table rq_admission; \
         drop table rq_detached; drop table rq_input;",
    ),
    (
        22,
        "drop table rq_wait; drop table artifacts; drop table job_artifact; \
         create table job_artifact(key text not null, role text not null, builder text not null, \
         body text not null, primary key(key, role));",
    ),
    (
        23,
        "create table job_units(job text primary key, body text not null); \
         create table job_presence(machine text not null, key text not null, role text not null, \
         primary key (machine, key, role)); \
         create table job_tests(job text primary key, ran integer not null, failed integer not null); \
         create table job_meta(key text primary key, value text not null); \
         create table job_cmd(actor text not null, req text not null, body text not null, \
         primary key (actor, req)); \
         create table job_check(id text primary key, seq integer not null, rec text not null, \
         ended text); \
         create table runner_health(name text primary key, body text not null); \
         create table runner_allow(project text not null, class text not null, body text not null, \
         primary key (project, class)); \
         create table local_feature(project text primary key, body text not null);",
    ),
    // the general outbox (data-flow design §8.1): the effects the job store's changes cause
    (24, urdr::outbox::SCHEMA),
];

/// Open (or make) `runtime.db` in HUB_DIR on its own store thread.
pub fn open(hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = hub_dir.join("runtime.db");
    let spec = || urdr::StoreSpec {
        path: path.clone(),
        mode: urdr::Mode::ReadWrite {
            file_mode: 0o600,
            synchronous_full: true,
        },
        migrations: MIGRATIONS,
    };
    let fail = |e: urdr::Error| villa::Error::io(format!("cannot open {}: {e}", path.display()));
    reset_on_mismatch(hub_dir, &path)?;
    urdr::Store::spawn(spec()).map_err(fail)
}

/// PATH (`runtime.db` in HUB_DIR) of a schema other than [`MIGRATIONS`]' last, older or newer, is deleted with its
/// `-wal` and `-shm` before it is opened: no migrations before launch, the schema changes in place, and no copy is
/// kept.  A file whose schema is not read is left for the open to judge.
fn reset_on_mismatch(hub_dir: &Path, path: &Path) -> villa::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let newest = MIGRATIONS.last().map_or(0, |m| m.0);
    let found = urdr::open_readonly(path)
        .ok()
        .and_then(|c| urdr::meta(&c, "schema").ok().flatten())
        .and_then(|s| s.parse::<u32>().ok());
    let Some(found) = found.filter(|f| *f != newest) else {
        return Ok(());
    };
    for ext in ["", "-wal", "-shm"] {
        let file = hub_dir.join(format!("runtime.db{ext}"));
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(villa::Error::io(format!(
                    "cannot delete {}: {e}",
                    file.display()
                )));
            }
            _ => {}
        }
    }
    tracing::warn!(
        schema = found,
        newest,
        "runtime.db was of another schema: deleted, a new one made (no migrations before launch)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// [D] pure (a file): no migrations before launch: a file of another schema, older or newer, is deleted (no copy kept)
    /// and a new one made at the newest, with the session row's columns.
    #[test]
    fn a_file_of_another_schema_is_deleted_and_a_new_one_made() {
        for found in ["19", "99"] {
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
            names
                .iter()
                .all(|n| ["runtime.db", "runtime.db-wal", "runtime.db-shm"].contains(&n.as_str())),
            "schema {found}: no copy is kept: {names:?}"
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
        let newest = MIGRATIONS.last().expect("a migration").0.to_string();
        assert_eq!(
            urdr::meta(&fresh, "schema").unwrap().as_deref(),
            Some(newest.as_str())
        );
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // the proc, msession, registration and kv tables are there
        for table in ["proc", "msession", "registration", "kv"] {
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
        // the project registry (12)
        fresh
            .prepare("select id, name, origin, roots from projects")
            .unwrap();
        fresh
            .prepare("select common_dir, project, root from project_clones")
            .unwrap();
    }

    // [D] pure (a file): the queue's tables have the design's columns (§7.4), exactly
    #[test]
    fn migration_n_creates_the_designs_columns() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _h) = open(dir.path()).unwrap();
        store.shutdown();
        let c = urdr::open_readonly(&dir.path().join("runtime.db")).unwrap();
        let want: &[(&str, &[&str])] = &[
            // the job store (20, 21): a job's only truth, its history, its inputs and its attempts
            ("job", &["id", "phase", "ended_at", "due_at", "rev", "body"]),
            ("job_artifact", &["key", "role", "builder", "body"]),
            ("job_event", &["id", "job", "at", "phase"]),
            ("job_input", &["job", "body"]),
            // a unit-keyed stage's frozen file listing (23), beside its job: too big for the job's row
            ("job_units", &["job", "body"]),
            ("attempt", &["job", "n", "body"]),
            (
                "rq_history",
                &[
                    "key", "machine", "warm", "wall", "cpu", "peak_mib", "verdict", "at", "io_mib",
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
            ("job_presence", &["machine", "key", "role"]),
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
