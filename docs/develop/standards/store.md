# Store: one way to open, write and back up a store

**The rule.** Every SQLite file of the hub is a *store*. A store has one owner crate, one `urdr::Schema`, one module that
writes each table and one way to open it, which is urdr's. This page is the contract; the rest of the plan (the writer,
the read lane, the checkpoint, the hold of background writes) is in
`docs/specs/drgnx/2026-12-15-store-standard-design.md` of the org folder, and lands batch by batch.

Owner: `urdr`. Conformance: `crates/hub/urdr/tests/conformance.rs`. The owner is the `owner` of the `store` row in
`standards.toml`; no path is written in the scanner. `no-sqlite-open`, `no-raw-connection`, `no-pragma` and
`no-sqlite-dep` skip the owner's crate (it is the crate that opens, holds and tunes a connection); `one-writer`,
`one-door`, `store-path` and `raw-graph-write` scan it as any other, so a urdr file outside the writer modules of the graph is a
finding.

## The store map

The store map is the `[[store]]` rows of `standards.toml`; [`docs/develop/store-map.md`](../store-map.md) is generated
from them, so it cannot drift. A store names its owner crate, its class (`source`, `derived` or `live`), its tables or
graph kinds, the paths of its writer modules and of its schema modules, who allocates its version and what a restart
restores or ends.

```toml
[[store]]
name = "runners"
owner = "leidangr"
class = "source"
db = "jobs.db"
tables = ["job", "attempt"]
writers = ["crates/hub/leidangr/src/runners/"]
migrations = ["crates/hub/leidangr/src/jobs_db.rs"]
version = "the job row's own version, bumped by transition()"
restart = "queued jobs are kept; running attempts end as lost and are requeued by their rule"
```

- A new table has a `[[store]]` row first; a statement that writes it sits in its writer's file. The same table name in
  two databases is two stores, each with its `db`.
- A store that takes over the tables of an older one lists them in `retired = [...]`: only a step of its `migrations`
  modules may write them (the step that moves their rows and drops them), and no other store of the same `db` may own
  one.
- A raw graph write (`entity::create`, `link::add`, `EntityNew`) is made only from the paths in `[raw_graph]`, and a
  lifecycle kind (`kinds`) only from its store's writer.

A table that several stores name (`meta`, which `urdr::schema` makes in every store) may be written from the writer
modules of any of them: the scanner reads SQL text, not the connection it runs on. This leaves no hole: `one-door` keeps
a module from naming another store's file, so a writer module has no connection to another store's `meta`.

## One owner of the paths

The folder of a kept store has a number, so that an update can give one store a new folder and leave the old one as it is.
`runstav::stores` is the one owner of these paths (`[store_paths]` in `standards.toml`):

- `Stores::of(env)`, or `Stores::at(data, hub, numbers)` for folders by their true names, is where the stores of an install
  are. `file(kind)` is the database, `folder(kind)` the folder that holds it.
- Number 0 is the place that the store always had. Another number is `stores/<name>.<number>/`, beside it. The operation
  list's place at number 0 is `<state>/hub/operations/`. A state file that was written before it names no folder for
  it; only for this store, that means number 0, to be made.
  `Stores::renumbered(numbers)` and `Stores::first()` are the same install with other numbers.
- The state file `<data>/install.json` (`runstav::install`) says which folder each version uses. Its one writer is
  `kvedja::update::record`; `serve`, `ensure` and the commands read it. A program that it does not name as current does
  not serve.
- The older folder of a store stays, as the way back. A process that does not know the numbers would open it and write into
  it. So there are no paths without `Numbers`, and `Numbers` has no default. `Numbers::WITHOUT_STATE_FILE` is the one named
  value of an install that has no state file.
- No state file and a numbered folder present is an error of every reader and of the update: which folder is current is
  lost. Nothing is opened and nothing is deleted.
- A store folder is deleted only when the record lists it as `retired`: a folder that this install made and that an update
  or a way back left. It goes only when no version names it, no program holds its lease, and its fingerprint (size and
  newest write) is the one of when it was left. A folder that the record does not list is said and stays. The clean-up
  renames a folder to `*.removing` before it removes it; at number 0 it removes the database first. With no database at
  number 0, the rest goes only when its fingerprint is not above that of when it was left: presence alone removes
  nothing. The one other deletion is the user's removal of a `work.db` (excise, revoke), and only of a copy that
  `runstav::stores::work_copy` does not call the only one; no request deletes a copy that the user did not see by name.
- A file that is put aside because a store is replaced is kept by `urdr::schema::keep` under `<data>/backup/replaced/`
  (`store reset`, `store restore`, and a rebuild that has no copy of its own). No clean-up removes it.
- Each start of a hub takes the leases that the update holds by value, so that they are dropped before it.
- The hub reads the numbers once, at its start, and gives them to its processes in their start arguments
  (`drgnx service NAME DIR SOCKET STORES`). A process that gets no numbers, or not all of them, does not start.
- An open asks `Stores::to_open(kind)`. With no state file, the open may make the store. With a state file, a store that is
  missing or empty is an error with its path, and nothing is made; the streams must have their `seal.key` too.
- The open itself has the same rule: each opener gives `Stores::must_exist()` to `StoreSpec::must_exist` (`work.db` through
  `WriterOpts::must_exist` and `norn::schema::open_rule_of`). A file that is missing, has 0 bytes or has no tables is refused
  (`RefuseWhy::Missing`) at the first open and at each open again, also when it goes away while the hub runs. Put the file
  back, and the next write opens it. `status` (`store.stores`) and the doctor name the file; for the streams they name the
  file or the key. The store step of an update has the rule too, for all kept stores before it opens the first one. Only the
  user's own `drgnx store reset` makes such a file again.
- The openers take a `Stores` (`runtime_db::open_at`, `jobs_db::make_at`, `spor` through `laekr::streams::Places`). The
  forms that take a folder (`open`, `open_on`, `make`, `Stores::under`) are number 0 in that folder. Only the `test-support`
  feature builds them.
- The data folder is not the folder of `work.db`: `WriterHandle::data` is where its backups and exports are.
- The streams are a folder. Its journals and worktrees are not of the store: they stay in `Stores::streams_home`
  (`<state>/hub/streams`) at every number, because the editor finds its journals with no hub and git holds the paths of the
  worktrees.

The rule `store-path` refuses a path that another file builds. It also refuses `Stores::at`, `Stores::of` and the makers of
`Numbers` (`makers`) outside a short list of files (`made_in`): the start of the hub, the start of its processes, and the
commands. A schema's `place` is a fact of the schema, and a test holds each one equal to the owner's number 0. The derived
stores (`code/`, `vectors/`, the history indexes) have no number.

Limits of the rule: it sees a path only when a literal name, or one of the constants in `names`, is the argument of
`join`, `push`, `with_file_name` or `set_file_name`. It does not see a name that `format!` makes, a name that a variable
holds, or a whole path in `Path::new` or `PathBuf::from`. A review must catch these.

## Records

A *record* is a type whose fields a store keeps.

1. It is typed. No field holds `serde_json::Value` or `serde_json::Map`, also not inside `Option`, `Vec`, a tuple or a
   map, and not in a type that a field leads to.
2. A fact that the store is searched or listed by is a column.
3. A value that repeats from row to row is kept once, by its digest.
4. No fact is kept twice.
5. A record with a life says which part is dropped at its end.

The `records` key of a `[[store]]` row in `standards.toml` names the store's record types, as the owner crate calls them.
The rule `record-value` reads each of them from the source, follows its field types through the workspace, and refuses
a field that breaks rule 1; a listed name that the owner crate does not define is a finding too. A field with
`#[serde(skip)]` is not stored and not read. Rules 2 to 5 are for review.

## The scan rules

They are enforced by `cargo xtask standards` (`xtask/src/standards/state.rs` and `stores.rs`), on a crate marked `state`
in `[crates]`, unless the crate lists the rule in its `state_later` entry; for the others the findings are listed with a
count until their plan's batch fixes them. A `state_later` entry of a store rule names the store plan's batch 7a, which
moves the crate behind urdr and drops the entry; an entry with no finding left is itself a finding. Test code (a
`tests/` file, a `#[cfg(test)]` module, a `#[test]` function, and code that only a `test-support` feature builds:
`cfg(feature = "test-support")`, `cfg(any(test, feature = "test-support"))`) is scanned for `no-sqlite-open` and
`reopen-without-end` (which reads only test code); the other scan rules skip it (`no-sqlite-dep` reads the manifest,
dev-dependencies included). A test feature (`test-support` or `test-hooks`: `cfg(feature = "test-hooks")`,
`all(…)` with a test term, `any(…)` of test terms only) is test code because only dev-dependencies turn it on
(`no-test-support-in-deps`, every crate); a cfg that also holds outside the tests (`any(test, unix)`) is product code.
The scanner has one definition of test code (`state.rs`, `is_test`), which every rule reads.
A crate names SQL types through `urdr::sql` (re-exports), never `rusqlite`.

A test opens a file through urdr: `open_readonly` or `open_probe` to read, `open_fixture` to seed a file or to change
a made store the way an outside writer would, `open_memory` for a database with no file, `open_scratch` for a shipped
file. `open_fixture` and `open_memory` are behind urdr's `test-support` feature, so no product build has them. A
harness (the conformance runner) writes through its doors: `urdr::seed` makes a new file only (a path that exists is
`Error::Exists`), `urdr::seed_into` writes an existing file under its writer lease (`Error::Leased` while a store holds
it), and a write while a hub runs goes to the hub (`__test_sql`, test-hooks), whose store owner makes it. No outside
connection writes a live store. The test code of the owner crate is not scanned.

urdr turns the foreign keys on at every writable store's open and in `open_memory` (`pragma foreign_keys = ON`), so a
row that names a missing key is refused, not kept as an orphan. The bundled SQLite has them on by default
(`SQLITE_DEFAULT_FOREIGN_KEYS=1`), but the rule does not rely on one build's flag. norn's
`step_retention_with_the_keys_on_leaves_no_orphan` fails if they are off. Only a schema step with
`foreign_keys_off` turns them off, for its 12-step procedure.

| Rule | Fails |
|---|---|
| `one-writer` | SQL that writes a table (`insert`, `replace`, `update`, `delete`, `create`, `alter`, `drop`) outside its store's writer or schema modules; a table no store names; SQL built at run time outside a writer; a raw graph write of a lifecycle kind outside its writer |
| `one-door` | a store's database file name (`db`), or the folder of its files (`dir`: `.join("code")`, `.join("vectors")`), outside its owner's modules |
| `store-path` | a call (`join`, `push`, `with_file_name`, `set_file_name`) that puts the file or the folder of a store of `[store_paths]` on a path, by a literal or by a listed constant (`names`), outside the paths' owner: also in the store's own modules |
| `raw-graph-write` | `entity::create`, `update`, `retire`, `link::add`, `retire` or an `EntityNew` outside `[raw_graph]` |
| `no-sqlite-open` | `Connection::open`, `open_with_flags` or `open_in_memory` (from `rusqlite` or `urdr`) outside the owner's crate (the `store` row's `owner`): a store is opened through urdr's `open_store` and `open_readonly` (`open_store` is the schema manager's door, below) |
| `no-checkpoint-outside-sync` | a SQL text with `pragma wal_checkpoint` outside `urdr/src/sync.rs` (non-test code): a store's log is copied back only by its sync thread, through `urdr::sync::checkpoint` |
| `reopen-without-end` | test code (outside the owner's crate) that opens a store again on the same arguments with no end between (`xtask/src/standards/reopen.rs`): an open is `CoordDb::spawn`, `spawn_with`, `Door::in_dir`, urdr's `Writer::spawn`, `Store::spawn…`, `open_owned`, or a helper of the file that opens and does not end; an end is a call of `end`, `shutdown`, `close` or an `end_…` function or method, or of a helper of the file that ends. Enforced in every crate, marked `state` or not. A lease refuses a second open and a drop on a runtime frees the lease later, so a restart is an end, then an open (the hub ends its own stores with its tree) |
| `no-raw-connection` | a struct field, a `static` or a typed `let` that holds a `Connection` (rusqlite's or urdr's, by path, `use` or inside another type such as `Mutex<Connection>`) outside the owner's crate: a store's connection is held only by urdr (its store thread and read lane); a `&Connection` lent for one call is not held. An untyped `let` is not read |
| `no-pragma` | SQL text that starts with `pragma` (any case), in a string or a `format!`, outside the owner's crate: urdr sets a store's pragmas when it opens the store, and answers what a pragma reads through its API |
| `no-sqlite-dep` | a crate other than the owner that depends on `rusqlite` (normal, build or dev), at its manifest's line |
| `no-test-support-in-deps` | in every crate, marked `state` or not: a normal or build dependency that turns a test feature (`test-support`, `test-hooks`) on, and a `[features]` entry that is no test feature yet names `<dep>/<test feature>`, at its manifest line. Only dev-dependencies turn test code on; a crate that is only ever a dev-dependency (raun) is test code as a whole and is skipped |

## One checkpoint policy

A store opened with `Store::spawn` has a sync thread of its own (`urdr/src/sync.rs`): the owner thread sets
`wal_autocheckpoint=0` and never checkpoints, so no request waits for the disk's flush. The thread runs a `PASSIVE`
checkpoint when the log holds `WAL_SOFT` frames and reports the frames it held and copied back; that report is the
pressure measure (`urdr::pressure`, `Event::Checkpointed`). work.db's graph writer is a `urdr::Store` (batch 6, step
6b). jobs.db's job store and spor's streams.db still run their own writer thread with SQLite's autocheckpoint: they move
onto `urdr::Store` in batch 6 (steps 6c and 6d), and only the checkpoint SQL (`urdr::sync::checkpoint`) is shared until
then.

**The log has a limit** (64 MiB, `Limits::wal_hard`). SQLite begins a log again only when a write finds all of it copied back
and no question on an older state; in a long run of writes that moment does not come, and a first pass over 175,000 files
left a log of 34 GB. So a commit that leaves the log at the limit asks for a cut:
- `PASSIVE` checkpoints copy most of the log back, and the writes go on.
- Then the database file is flushed (`flush` in `urdr/src/sync.rs`, on SQLite's own handle of the file), and the writes still
  go on. SQLite flushes it in a `PASSIVE` only when no commit came meanwhile, so with steady writes the flush of the whole
  log (about 300 ms for 64 MiB on a usual SSD) would come in the next step, with the writes held.
- Then one `TRUNCATE` holds the writes of the store: no commit comes, it copies and flushes the small rest, and waits 50 ms at most
  (`CUT_HOLD`) for the reads that began before all was copied. A read that begins after that uses the database file alone.
  So no question waits, and questions shorter than those 50 ms do not stop a cut.
- When the copies leave more than 1 MiB (`CUT_LEFT`), a question is on an older state, and the try ends without a `TRUNCATE`.
  The question could end while the `TRUNCATE` waits for it, and all that is left would be copied and flushed with the writes
  held (265 ms for 64 MiB).
- When a read holds the log for longer, the cut is tried again as soon as the reads that ran have ended
  (`urdr/src/running.rs`: every read of a hub runs on a thread of urdr, so its end is an event, also when it only attached
  the file; the record belongs to the `Disks` that the hub's stores share).
- The store takes no background request until the cut has ended; an interactive one goes on. So the log grows over its limit
  by one background commit, and by what interactive writes add. When one question runs for long and interactive writes go
  on, the log grows until that question ends; the hub's log says it with the size, each time that it has doubled.
- Whether a cut is due is one state (`urdr/src/cuts.rs`), which a commit and the end of each try change at once. A commit
  that comes while a cut runs is refused; when that cut has ended, the sync thread looks at the size of the log and asks
  itself. So the last commit of a run is cut too, with no further commit.
- After three tries the background work goes on, whoever holds the log. When questions of the hub hold it in turn, the cut is
  still tried at the end of each, until the log is cut. Such a later try copies first, which holds no write. When something
  is left, a question is on an older state, and the try ends there. Else its `TRUNCATE` waits 5 ms at most (`CUT_GLANCE`).
  When the holder stands still while all questions of before have ended, it is a reader in another process, and the tries
  end. A question or a write of the hub that ran during the `TRUNCATE` is never taken for one.
- When questions follow each other without a gap, no try succeeds, and the log grows until a gap comes. On a usual SSD, with
  questions of 60 ms, a gap of 20 ms was enough at once and one of 5 ms was not. The hub's log counts it: "cuts of the log failed because questions left no gap", with the number of cuts
  (`failed`) and the largest size (`largest`), at the 1st, 2nd, 4th, 8th … cut and when the log is cut at last.
- A reader in another process gives no event. The next cut is asked when the log has grown by a quarter of its limit
  (16 MiB), and so it is after an error of the disk. So the log has no upper bound while that reader stays open: it grows by
  all that is written meanwhile. The hub's log names the condition, with the size, after the second cut that failed. When
  the reader has ended, the log is cut when it has grown by 16 MiB since the last try. No part of drgnx is such a reader
  while the hub runs: `drgnx update` stops the hub before it copies the stores. It takes another program that opens
  the file.
- Who waits: only the store's own writer thread (for `streams.db`, the thread of its mailbox) waits for the lock, never a
  runtime worker. The caller of an interactive write gets its answer when the cut lets the write go on. A disk that is
  very busy can make that longer than 250 ms, because two small flushes stay under the lock.
- A log that is at the limit when the store opens is cut then.

The owner of the background lane needs no wait of its own for this.

What a commit waits for is the schema's `commit` (`Commit::Fast`: `synchronous=NORMAL`; `Commit::Durable`: `FULL`, for a
store whose commit has an outward effect: jobs.db, search.db, streams.db). No call site sets `synchronous`. A derived file
that a build before the NOCOW flag made is made again once, with its rows, so it has the flag (source and live stores
never get it).

A read of the read lane that holds its snapshot for 30 s keeps the log from being copied back: the lane names it (the
code line that asked) in `status.held_readers` and in the stack dump (`debug stacks`, part "held readers"), from the fact
`store-readers/<store>` on the change bus. The lane keeps one deadline for all its reads, never one timer for each.

**One pressure for each disk** (`urdr::disk`). Each store judges its own work and tells its disk its level; producers of
background work wait on the disk's state (`urdr::pressure::calm`), never on one store's. The hub makes one `Disks` at its
start and opens every `urdr::Store` on it (`Store::spawn_on`): the Hrafn code stores, vector caches and histories, the
past-sessions index, `runtime.db`, `decisions.db`, `search.db` and `work.db` (its writer and its read connection). A store opened with
`Store::spawn` (a tool, a test) gets a private `Disks` and is alone on its disks. A device id is a mount's: two btrfs subvolumes of one physical disk have two
ids, so they are two disks. The runners' job store (`jobs.db`) has its own writer thread and is not a member yet; batch 6
(step 6c) makes it one. The past-sessions scan waits for a calm disk before each scan, and a records import before each
file. Jobs telemetry is a relay with no store and has no gate.

What the rules do not cover yet, and the batches that close it: who owns the connection after the open
(`Store::spawn` is the target for every writer), the writers that are not members of a disk, and the backup paths other than
the two below. A store opened with `Store::spawn` has the thread, the lanes and the pressure gauge of `urdr::Store`.

## The store thread

A writable `urdr::Store` has one store thread (`urdr/src/serve.rs`, batch 6, step 6a): the one commit loop of the store.
Its caller sets the loop's rules in `urdr::Writes` when it opens the store (`Opts.writes`).

- **Group commit, with no timer.** The thread takes the first write, then the writes that are already queued behind it
  in the same lane, up to the group limit (`Writes.group`), and runs them in one `BEGIN IMMEDIATE … COMMIT`. It never
  waits for more writes to come: a lone write commits at once. The default limit is 64 (`urdr::writes::GROUP_DEFAULT`).
  The settings are `store.work-db-group-limit` (256, work.db's writer reads it at hub start) and `store.group-limit`
  (64, for the stores that move onto the store thread in steps 6c and 6d; no store reads it yet), each 1 to 4096,
  user files only.
- **A group that changed nothing is rolled back.** SQLite writes the log also for a `COMMIT` after a savepoint that was
  rolled back (two frames, 8 KB, for an empty write of work.db), and that write wakes who watches the file's folder. So a
  write's closure can say that it changed nothing (`Turn::unchanged`, inside urdr only: the graph writer says it for an
  empty write without a `req`, for a repeat that replays a stored answer and for a refused write). One that says nothing
  counts as a change, because SQLite counts no row for a table or a pragma. When no write of a group changed the file
  (each said so, or failed in its own savepoint), the group ends in `ROLLBACK`: the acks, the reads after commit, the hook
  and the answers come in the same order, and `batches` does not count it. One real write in the group commits it.
- **Whether work.db has a new version** (`WriterHandle::moved`). The hub watches the folder of work.db, but the folder's
  word says only that bytes were written: a checkpoint raises it too. So the watch asks the store, and wakes the readers
  of the graph only for a version that no look has seen. The look compares SQLite's `data_version` (the commits of other
  connections), the store's own count of commits (many of the hub's writes tell nobody) and the count of opens (another
  file at the path). It runs as a group that changes nothing, thus with the file's write lock: the bytes of another
  process's commit are in the log, and the folder's word is out, a moment before the commit can be read, and no other
  word follows. A look with no lock could miss that commit; this one waits for the lock, and asks again when the wait
  ends with "busy".
- **A failure is data** (`Writes.on_fail`). `EndStore`: a failed write rolls the whole group back, no write of the group
  is acked, and the store ends (`Ended(Failed)`). `Isolate`: each write runs in its own savepoint, a failed write rolls
  back to it and answers its own error, and the others commit.
- **Ordered acks.** Each write gets a `Seq` in queue order. `Handle::acks()` is a watch of the highest `Seq` up to which
  every write has its final answer; it never goes back. A write's body gets its `Seq`. An owner with no runtime (a queue
  owner on its own thread) sets `Writes.on_acks`: the store thread calls it after each move of the acks, and once when a
  group ends the store, and the owner then reads the acks and the state.
- **A read after a write, with no answer** (`Handle::after_commit_post(seq, f)`). `f` runs on the store thread after the
  group that holds write `seq` has committed, so it sees that write and every one before it, and sends its result where
  it wants. A full queue refuses it (`Error::Full`); it never waits. When the store ended before the write committed,
  `f` is dropped unrun (its sender ends), whether it came before the end or after it. `Handle::after_commit` answers
  `Error::Ended` then.
- **One publish hook** (`Writes.publish`). After `COMMIT` and before the answers, the thread calls it once with the
  group's writes that did not fail (`Done`) and the time of the `COMMIT` (none: the group changed nothing and was rolled
  back). A failed write is in no `Done`.
- **Bounded post.** The queue holds `256` requests. `post` and `enqueue` never wait for room: a full queue refuses them
  (`Error::Full`) and counts them (`dropped_posts`). The stop has a place of its own, taken when the store opens, so a
  full queue never refuses it: every end (`close`, `shutdown`, the last drop, the hub's forced end) asks once, the thread
  writes what was queued before the stop, and then it ends.
- **One writer of a file.** A writable open takes the file's lease, `<file>.writer` (an `flock`; the file holds the
  writer's PID, written by the holder and emptied before its release), and holds it until the connection closes. It is
  the file's only writer lock (Hrafn's vector caches use it through their stores). A writer in any process, this one
  included, refuses the open (`Error::Leased`, with that PID). A store that is to open again in the same process (a
  hub restart in one process) is ended first: every end of a store is joined and lets the lease go, so a restart is
  "end, then open". A drop is an end too when it is the last of the store and its handles: it joins the thread there,
  so the lease is free when the drop returns; only on a runtime's thread or on one of the store's own threads (where
  it must not block, or would wait for itself) does it report once and ask, and then the lease goes when the thread
  ends. The release is an unlock before the close, so a child process that still has a copy of the descriptor (from its
  start to its `exec`) does not keep the lease. `urdr::wait_lease_free` waits for a holder of another process (the
  kernel's lock wakes the wait, with no timer). The lock file stays on disk. The store's thread is named `urdr:<file name>`.
- **The owner's opening rule** (`Writes.open`). Without one the store opens through `urdr::schema`. With one, the rule
  runs on the store thread with the connection and answers `Ready`, `NotReady(text)` (the rule runs again at the next
  group; writes answer `Error::NotReady`) or `Failed` (the store ends). A store with a rule whose file cannot be made
  yet (its folder is not there), or must be there and is not (`StoreSpec::must_exist`), starts `NotReady(Missing(why))`: its writes answer `Error::NotReady` with
  `<path>: cannot open: <why>`, and each group (or `open_again`) tries the lease and the open again (a failed try
  keeps the state with its newest reason).
- **A replaced file.** Once for each group the thread compares the file at the path with the one it holds. If the file
  changed, every connection of the old file closes (a file renamed under open connections is undefined for SQLite;
  their last close leaves the new file's `-wal` and `-shm` alone, as SQLite skips it for a moved file), the thread
  opens the new file, and only then the group answers `Error::Replaced`. An `EndStore` store opens no other file, because
  its owner's memory is ahead of any file but its own: the group answers `Error::Ended`, and the store ends
  (`Ended(FileChanged)`, with the path and whether the file was moved or replaced). It writes nothing to the file at the
  path or to its `-wal` and `-shm`. Only a group looks: a move that no write follows is not seen.
- **A truncate checkpoint** (`checkpoint_truncate`) runs on the sync thread; the report says whether the log is empty.

The store's state is one enum, `StoreState` (`urdr/src/state.rs`): `Opening`, `NotReady(Missing | Replaced |
Refused)`, `Ready`, `Stuck`, `Ended(Closed | Failed | FileChanged | Panicked | StuckClose)`. Its one writer is `Track::transition`,
which the store thread calls; `Store::close`, `Store::join` and `Store::shutdown` call it only for `Stuck`, `Panicked`
and `StuckClose`. A panic of the store thread writes `Ended(Panicked)` as the thread unwinds, and wakes the owner
(`on_acks`), so the state is right at once and no later close has to find it out. `Store::close` and `Store::join` take
`&self`: a close that ends `Stuck` is joined later through the same store (`join`, after the hub's forced end), and the
join gives the thread's own end. A thread that ended with no end of its own is `Ended(StuckClose)`, never read as a
panic. An end stays an end. A restart opens the file again: the state is not stored, and every write that was answered
as written is in the file.

## Schemas

`urdr::schema` is the one door that opens a store file for writing. A file owner declares one `urdr::Schema` constant beside its tables and registers it
(`inventory::submit!(urdr::schema::Registered(&CHAIN))`):

- `file`: the file kind, exactly as the `db` of its `[[store]]` rows names it;
- `class`: `Source` (the user's only copy), `Live` (runtime state) or `Derived` (made again from a source);
- `base`, `steps`: the oldest number the chain migrates from, and the forward steps to the target (the target is the last
  step's number, else `base`); `create`: the whole schema at the target; `refill`: what fills the store after a rebuild.

What an open does, by number and class: no file is made; the target is kept; between `base` and the target is migrated in
one `BEGIN IMMEDIATE` transaction after a backup (`VACUUM INTO` and `integrity_check`, under
`<data>/backup/pre-<commit>/`), with `foreign_key_check`, `quick_check` and a schema compare against `create` before the
commit; below the base, a failed step or a failed check is a rebuild (the file kept first under `backup/replaced/` for a
source or live store, none for a derived one); a newer file is a rebuild for a live or derived store and a refusal for a source store. At hub start
a source store that a rebuild would empty is refused and left as it is; only `drgnx update` with the user's answer
and `drgnx store reset NAME` rebuild it. A file of another application (`application_id`) is refused. A backup that
cannot finish is a refusal, never a change.

Each owner gets three generated tests from `urdr::schema_tests!(CHAIN)`: the committed dump `schema/<file>/<N>.sql` is
what `create` makes (`UPDATE_SCHEMA_DUMPS=1` writes it), a file built from every committed dump migrates to a schema equal
to a fresh one, and a second open is `Current`. `cargo xtask standards` adds the static rules:

| Rule | Fails |
|---|---|
| `schema-no-store-row` | a `Schema` whose `file` is the `db` of no `[[store]]` row |
| `schema-dump-missing` | no dump at the target |
| `schema-step-gap` | steps that do not go base+1, base+2, ... |
| `schema-create-changed-without-step` | steps from a base whose dump was never frozen |
| `schema-dump-differs` | a dump whose header names another number than its file |
| `schema-step-outside-owner` | a `Step` literal outside a schema chain and the store's `migrations` modules |

The store map's Schema column is generated from the newest dump of each file. Formats of wire shapes and records still
change in place; only the store files migrate.

## Backup

A copy of a store is urdr's: `urdr::schema` makes the checked copy before a change (`backup/pre-<commit>/`), and
`urdr::graph::backup` makes the nightly copy of `work.db` and the copy a records import makes
(`<hub>/records-backup/<date>/work.db`): `VACUUM INTO` through `<file>.tmp`, an integrity check of the copy, then the
rename (the folder 0700, the copy 0600). No other code copies a store.

The user's own commands, `store reset` and `store restore`, and a rebuild keep the file they replace with
`urdr::schema::keep` (a rebuild inside an update's copy makes none: the older folder is the file as it was): the bytes
of the file, its `-wal` and its `-shm`, under the next free number at `backup/replaced/<path>.<N>`. It is not a `VACUUM INTO`:
a file that cannot be read must be kept too, and a `-wal` that belongs to another file would be read into the copy. The
check runs on the copy and only says whether it passes. The rotation of the `pre-<commit>` sets never removes these copies,
and `update --back` never takes one for its own.

## Layers

The layers rows keep the UI crates away from the stores: a UI crate may not depend on `rusqlite` or the hub's storage
crates (`ui-never-waits`).
