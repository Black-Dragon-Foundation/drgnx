# The store (Urdr): `work.db`

> Every store of the hub, with its owner, tables and writer modules, is the generated [store map](store-map.md) (from
> `standards.toml`; [standards/store.md](standards/store.md)). This page is `work.db`'s graph.

`work.db` holds one knowledge graph across projects: entities and immutable links with transaction-time history,
written by Ratatoskr only. The graph layer is the generic `urdr::graph` (kinds, link names and policy are the
caller's); drgnx's policy, the migration and the tracker are in `norn`.

## Tables (Task 2)

`urdr::graph::schema::GRAPH_DDL` creates the graph tables in one `execute_batch`: `tx`, `entity`, `entity_hist`,
`link`, `link_stat`, `entity_fts`, `entity_vec`, `project_alias`, `excise_log`, `test_name` and `run_test` (the names of
the passed tests of the runs, `records.md`, "Run records"), with their indexes. There are no
triggers and no foreign keys; the primitives write versions, FTS rows and stats in the caller's tx, and a test
(`urdr/tests/one_write_path.rs`) fails when other Rust code writes these tables.

- `tx.answer` holds a keyed request's answer (at most 64 KiB, else `{"truncated": true}`); `entity_vec.model` names
  the embedding model, so `vec_stale` can list entities without a vector of a model; `entity_hist` also keeps each
  version's lease (`lease_holder`, `lease_epoch`, `lease_until`), `origin` and `retired_tx`, so an as-of read shows
  them as they were (URDR-HIST-RETIRED-1). All three are departures from the design's sketch.
- `entity.n` is an explicit integer key: the FTS rowid and the link ends. Entities are never deleted, so `n` is
  never reused.
- `entity_fts` is `fts5(title, body, content='', contentless_delete=1)`. The DDL ends with
  `insert into entity_fts(entity_fts, rank) values('secure-delete', 1)` (FTS5 before 3.42.0 cannot read the table
  afterwards), and the writer runs with `secure_delete=ON`, so deleted cells and freed
  pages are zeroed. FTS5's `secure-delete` alone does not remove a deleted row's tokens here: a contentless-delete
  table only tombstones the rowid (removing terms in place needs the old values, which such a table refuses). So
  `search::fts_delete` follows the delete with `optimize`, which rewrites the index without tombstoned entries;
  only then do a deleted row's tokens, and those of versions `fts_put` replaced, leave the file.
- A current link has `tx_to = SENTINEL` (2^62). Current reads plan on `link_cur`, as-of reads on `link_out` or
  `link_in` (`tx_to > T`, `tx_from <= T`).

## The writer (Task 1)

`urdr::graph::writer` (design: storage §7; store batch 6, step 6b). `work.db` is a `urdr::Store`: its store thread
(beat `urdr-store`, the commit loop of every store, see [the store standard](standards/store.md#the-store-thread)) owns
the only write connection; nothing else in the process writes it, and no request runs SQLite on its caller's thread.
The graph writer is that store's caller: it gives the store its opening rule, its group limit and its publish hook,
and runs each request as a body of one group.

- **The connection.** The store takes the file's lease (`work.db.writer`), makes a missing file with mode 0600 (or refuses
  it, when `WriterOpts::must_exist` says that it must be there), then opens it with WAL, `synchronous=NORMAL`, a 5 s busy timeout and `secure_delete=ON`, so deleted cells are zeroed
  rather than left in free pages. Its sync thread copies the log back; `work.db` is a member of the hub's `Disks`
  (`WriterOpts::disks`), and `pressure_watch()` is its disk's level.
- **A post is a write nobody waits for.** `WriterHandle::post` (`CoordDb::post`, the front's `Writer::post`) queues a
  request on the same bounded queue (256) as `write` and returns at once, whatever the disk does: for the hub's own
  records whose caller has a budget of its own (a plugin's `proxy-denied` event), so a commit on a loaded disk is never
  spent from that budget. It never waits for room: a full queue refuses it (`PostError::Full`, `CoordError::Busy`) and
  counts it (`dropped_posts`), and a store that is not open refuses it. Nobody is told that it committed; the caller's
  own later `write` is ordered after it.
- **Opening is the caller's.** The generic writer knows no schema: the caller's `OpenRule` (norn's
  `schema::open_rule`) runs on the store thread with the connection before the first request (`urdr::Writes.open`),
  and answers `Ready { schema }`, `NotReady(text)` or `Failed(reason)`.
  - `NotReady` is the state `NotReady(Refused)`: the rule runs again at the next group, and the writes of a group it
    still refuses answer `NotReady` with its text. `WriterHandle::open_again()` sends an empty group, so a caller that
    saw a schema change (the hub's watch of the schema folder, norn's `gate`) opens it without a write. There is no
    tick.
  - `Failed` is the state `Ended(Failed)`: it is never tried again in this process; writes answer its reason until
    the hub restarts.
  - A group also re-opens when the file at the path is another file (its `(dev, inode)` changed): that group's
    writes answer `Retryable`, and the next group writes to the new file.
  - Whether the store is open, and why not, is the store's state (`state()`: the rule's "not ready" text is in
    `NotReady(Refused)`, a failed open in `Ended(Failed)`); it is the one record, and norn's gate and the hub's status
    read it. `status()` shows the last opened file's schema and counts of batches, writes and replays, with the
    last `COMMIT`'s time in milliseconds. `texts` counts the writes that put
    an entity's text (`search::fts_put`: a new entity, a changed title or body, a restored version, an import).
- **Group commit.** Requests arrive over a queue bounded at 256 (a write waits for room). The store thread takes the
  first one and the writes already queued behind it, up to `max_batch` (the setting `store.work-db-group-limit`,
  default 256), into one `BEGIN IMMEDIATE … COMMIT`. It never waits for company: a lone write commits at once.
  - The store's `on_fail` is `Isolate`: each request runs in its own savepoint, after its `tx` row. A closure that returns an error, or panics, rolls
    back to its savepoint and gets its error (a panic is `Sql("the write panicked: …")`); the others go on.
  - **No answer leaves the thread before `COMMIT` returns.** If `COMMIT` fails, every request that would have been
    written answers `Retryable` with SQLite's text, and the transaction is rolled back; a request that had failed on
    its own keeps its own error. If SQLite rolls the whole transaction back mid-batch (a full disk, an I/O error),
    the batch answers the same way.
- **The `tx` row.** Every request inserts its `tx` row first, from its `TxMeta` (actor, class, session, profile,
  job, project, tool, req, state, reverts, note). `tx.at` is `max(now, previous at)`: the previous one is
  read from the file once at open, so a clock that steps back never reorders time.
- **Request keys** (call 3, call 7). With `TxMeta.req` set, the writer looks `(actor, req)` up inside the batch's
  transaction before running anything.
  - On a hit it runs nothing and answers the stored first answer (`Written { replayed: true }`, the first tx's id).
  - On a miss it runs the closure and stores the value as JSON in `tx.answer`. An answer over 64 KiB is stored as
    `{"truncated":true}`, and its replay is refused: "the first answer was too large to replay; read the entity".
    An answer excise blanked (`[excised <tx>]`, never a JSON value) replays as "this answer was excised; read the
    entity"; a null answer as "the first answer is no longer kept; read the entity".
  - The same key twice in one batch writes once: the second finds the first's row in the same transaction.
  - Without a key, `tx.req` and `tx.answer` stay null: a key nobody can repeat would protect nothing.
  - The unique index `tx_req (actor, req)` is the second guard.
- **The publish hook.** After `COMMIT`, before the answers, the store calls the writer's publish hook with the
  group's committed writes (`urdr::Done`, by `Seq`). The writer keeps a note of each write by its `Seq` (its tx, its
  outcome, whether it put text) and publishes the notes of the committed writes on the bus; a write that was rolled
  back is in no `Done` and is never published.
- **Maintenance** (`checkpoint()`) is the store's truncate checkpoint, on its sync thread:
  `wal_checkpoint(TRUNCATE)`. The report says whether the WAL was truncated and, if not, that readers kept it. The
  serving writer never runs `VACUUM`: it rewrites the whole file and holds every queued write. Deleted text does not
  need it (`secure_delete=ON` zeroes a cell when it is deleted). A start gives free space back instead: when the file
  holds at least `VACUUM_FREE_MIN` free bytes (256 MiB) and they are a fifth of the file or more, the writer runs
  `VACUUM` once, in the first open, before it takes its first request (the beat reads `slow` meanwhile). The give-back is a step of the
  open: `Writer::spawn` returns only after it, so nobody holds a handle, and no reader opens a connection, while the
  `VACUUM` has the file's exclusive lock (it would hold a reader for the whole run). `spawn` therefore blocks its caller
  for the open and the give-back: call it on a blocking thread, never on a runtime worker (the hub's `open_store` does;
  `norn`'s `CoordDb::spawn` takes the blocking token). The step is logged with its free bytes and its time, and
  `WriterStatus::gave_back` (`hub/status` `store.gave_back`: `bytes`, `ms`) shows it, so a slow start says why.
- **Tests** reach the thread through `Writer::spawn_with_hooks` (`test-hooks`): a clock, and hooks right before
  `COMMIT` (`urdr::Writes.before_commit`) and right after it (in the publish hook). `writer::crash::kill_between_commit_and_answer` re-runs the test binary as a child that is
  `SIGKILL`ed between `COMMIT` and its answer; the parent's repeat of the same key gets the first answer and writes
  nothing.

## Entities and links (Task 2)

All in `urdr::graph::{entity, link}`; every function takes the write's `&mut Tx`.

- `entity::create` inserts at `ver = 1` with `field_tx` naming the tx for each non-null field (`data` only when not
  `{}`) and the FTS row; a duplicate `id` is `Refused("id exists")`. Every write (create, update, revert, restore,
  import) also names in `field_tx` the writer of each top-level `data` key it changes, as `data.<key>`, so a policy
  can trust one key by its own author (the matrix gate's `data.matrix`); `changed_since` lists `data` only.
- `entity::update(tx, n, expect_ver, changes)`:
  - A stale `expect_ver` answers `Conflict { ver, changed_since }` and writes nothing. `changed_since` lists the
    fields whose `field_tx` is newer than the tx that wrote the caller's version, each with its new value, the
    tx's actor and class.
  - Otherwise the old row goes to `entity_hist` (`tx_from` = its `updated_tx`, `tx_to` = this tx), the changes
    apply (`data_patch` is an RFC 7396 merge patch), `ver` and `field_tx` and `updated_tx` follow.
  - Title or body changes delete and re-insert the FTS row by rowid (never a partial `UPDATE`) and drop the
    entity's vector ("Search" below).
  - A change that changes nothing writes nothing and answers `Done` with the current `ver`.
- `entity::retire` sets `retired_tx` as a new version; the row stays.
- `entity::set_version` (crate-private) gives an entity a new version holding an older version's fields and, when
  asked, a new `retired_tx` (`None` un-retires); the lease stays. History's revert and restore write through it, so
  every entity version, its `entity_hist` row and its FTS row are written in `entity.rs`.
- `link::add` refuses a missing or retired end and answers `existed: true` for a current `(src, kind, dst)`; `data`
  is set once. `link::retire` and `retire_by_source` set `tx_to`; a re-add is a new row. `link::stat_bump` counts in
  `link_stat`, unversioned.
- Readers: `entity::{by_id, by_n}` answer the current row, retired or not.

## Guards (Task 2)

`urdr::graph::guard::Guard` maps an entity kind (and a `meta` key prefix) to the one class allowed to write it, with
the refusal text. Urdr knows no kind: norn registers drgnx's rules. `entity::{create, update, retire}` call
`guard::check` with the tx's class before writing, on every path (proposed txs and imports included), and the `meta`
writer calls `guard::check_key`. An unregistered kind or key passes; a class other than the registered one gets
`Refused(<text>)`.

A kind may also carry a rule (`guard::register_rule(&mut guard, kind, rule)`) that decides from the write itself:
`rule(conn, &meta, at, Target { id, project, origin })`, where `project` is the entity's project after the write (an
update's new one) and `origin` the origin a create gives it (`None` for a write to a stored entity, which keeps its
origin). Every entity write (`create`, `update`, `retire`, `unretire`, revert and restore, import) calls
`guard::check_entity(tx, kind, target)`, which runs the kind's class check and then its rule. norn registers one
rule, for kind `option` (below, "Settings history and grants").

## History (Task 3)

`urdr::graph::hist` reads and rewrites the past. It is policy-free: the caller checks the class (user only).

- **As of a tx.** `tx_at(conn, at)` is the last tx at or before a time. `entity_as_of(conn, n, tx)` answers the
  current row if `updated_tx <= tx`, else the `entity_hist` row that held at `tx` (one seek on `entity_hist_tx`:
  the first `tx_to` past `tx`), none before creation.
  Every `entity_hist` row keeps its version's lease, origin and `retired_tx` (written by `to_hist` with the fields),
  so an old version answers them as they were: an entity retired and later brought back is retired as of the time
  between, a lease held then is held; the source is the entity's. `links_as_of(conn, n, kinds, direction,
  tx)` is `tx_from <= tx < tx_to` on `link_out` / `link_in`.
- **Who changed what.** `history(conn, n, since)` lists versions (tx, time, actor, class, tool, session, the fields
  that version set, from `field_tx`; `retired` for the retiring version; `since` is inclusive).
  `link_history(conn, n)` lists a link's rows with the authors of `tx_from` and `tx_to`.
- **Revert.** `revert(tx, target)` gives every entity the target wrote a version of its previous state as a new
  version (an entity the target created is retired; one it retired is un-retired), retires the links the target
  added and adds again, as new rows, those it retired; the new tx's `reverts` names the target. If any such
  entity has a later version by another tx, nothing is written and the answer is `Blocked { later }`. Reverting a
  revert follows the same rule. `restore(tx, n, ver)` sets the fields of an old version (a new version; retirement
  untouched).
- **Proposed txs.** `settle_proposed(tx, txs, accept)` marks proposed txs `accepted`, or reverts them newest first
  (the batch's own earlier reverts are not "later changes"; a block rolls the whole call back) and marks them
  `reverted`. Any other state is refused. The settling tx is the user's record of the decision.
- **Limits.** A revert finds the links a tx added with a scan of `link` by `tx_from` (no index; reverts are rare).
## Walks (Task 4)

`urdr::graph::walk` answers `neighbors` and `path` from the read pool (storage §6.2). Both are async; each level is
one `ReadPool::with` call (one connection, given back before the next level), never held across an await.

- **Levels.** One level reads, in that call: the degree of each frontier node, then `select src, kind, dst from
  link where src in (…)` (or `dst in …` for incoming; both for `Both`) in chunks of 500 ids, with the `kind in (…)`
  filter and the live form (`tx_to = SENTINEL`) or the as-of form (`tx_from <= T and tx_to > T`), then the entity
  rows (`n, project, kind, id, title`) of the nodes reached that the walk does not have yet. The visited set holds
  nodes; every link between two nodes of the answer is listed once.
- **Retired and as-of.** A current walk reads only entities with `retired_tx is null` (search's rule): a retired
  entity is neither answered, followed, counted in `hidden` nor named by a link, and a retired root or path end
  answers nothing. An as-of walk reads each entity through `hist::entity_as_of` (its fields at that tx; one created
  later, or retired by then, is left out) and links with `links_as_of`'s `tx_from <= T < tx_to`.
- **Path.** Bidirectional: the forward side follows outgoing links from `from`, the backward side incoming links
  from `to`. It expands the smaller frontier a whole level at a time and, once a level meets the other side, answers
  the shortest meeting. No path: an empty answer, with `truncated: depth` when `max_depth` stopped it.
- **Budget.** 20,000 visited nodes (`budget`), 200 nodes in the answer (`cap`), and a 250 ms deadline armed as a
  SQLite progress handler on the level's connection (every 1000 VM steps; cleared before the connection goes back),
  so a slow statement is interrupted, not waited for. `kinds` is required past depth 3
  (`Refused("name kinds for depth over 3")`); depth is clamped to 16 (`truncated: depth`). A stopped walk answers
  what it found with `truncated`: `budget`, `deadline`, `depth`, `cap` or `scope`.
- **Hot nodes.** A node with more than `hot_degree` (1,000) live links in the walked direction(s), counted over
  `link` with a bound of `hot_degree + 1` (so a hot node costs a bounded scan), is answered with `hot: <degree>`
  and not expanded. `link_stat` counts repeats of a pair and has no index by `dst`, so it is not used.
- **Scope.** `Scope::allows(project)` decides per entity: `Hidden` is not followed, counted in `hidden`, and no
  link naming it is answered; `Stub` shows `id`, `kind` and `title` only (no project) and is followed. `valid()` is
  asked before the first level and before each next one; false stops with `truncated: scope`.
- **Bench.** `benches/walk.rs` (ignored; `--features test-hooks`) builds graph B with `walk::synthetic`.

## Search (Task 5)

`urdr::graph::search` holds full text, the vector scheme and rank fusion. Nothing in it knows a kind.

- **Full text.** `entity_fts(title, body)` is contentless with delete; its rowid is `entity.n`. `fts_put` deletes the
  row and inserts it (never an `UPDATE`), `fts_delete` deletes by rowid and then runs `optimize` so the tokens leave
  the file ("Tables"); the entity primitives call them (the only FTS write path) in the same transaction as the
  change. `find_fts(conn, q, limit)` takes the words of `q` (letters, digits, `_`), quotes each,
  and joins them with `OR`: no operator, column filter, prefix star or `NEAR` from a query reaches FTS5, and a query with
  no word answers nothing. Retiring an entity keeps its FTS row, so `find_fts` answers only live entities
  (`retired_tx is null`). Hits are ranked by `bm25(entity_fts, 5, 1)` (a title match counts five body matches;
  lower is better). A contentless table cannot make snippets, so they come from `entity.body` (about 160 characters
  around the first matching word; the title when there is no body).
- **Vectors.** `vec::quantize` is the quantizer, kept to its fixtures: sign bits (bit `i % 8` of byte `i / 8`), int8 values
  `round(v / scale)` (halves to even) and `scale = max|v| / 127`. `entity_vec(n, model, bits, vec, scale)` holds them,
  keyed `(n, model)` so each embedder keeps its own vector of an entity (a server's and the built-in model's side by
  side; switching between them embeds nothing again); `model` is a departure from the design's §5.2 table, needed by
  `vec_stale`. `hamming_scan` ranks fingerprints by
  Hamming distance (u64 popcount, a bounded heap) and `rerank` orders the candidates by the integer dot product
  of the int8 vectors times both scales. Fixtures: `test/fixtures/quantize/cases.json`, made once by an earlier quantizer; the Rust test `quantize_matches_the_lisp_fixtures` holds the Rust one to it.
- **Fusion.** `rrf(lists, 60)` sums `1 / (k + rank)` over the lists (rank from 1), best first.
- **Staleness.** `vec_put` replaces an entity's vector of that model; `vec_stale(conn, model, limit)` lists live entities with
  text and no vector of that model (the indexer's work list; Task 12b supplies the `Embedder`). A vector is always
  of its entity's current text: `fts_put`, which every write of a new title or body goes through, deletes the
  entity's `entity_vec` rows (of every model) in the same tx, so `vec_stale` lists it again and no vector of an old text is kept.
  (Chosen over a vector that records the version it was made from and a `vec_stale` that lists mismatches: that
  needs a column and leaves the old text's vector in the file until the embedder runs, which may be never when no
  provider answers.)

## Vectors (Task 12b)

Entity vectors are made by the hub (`muninn/src/embed.rs`), through the gateway, never by the store itself.

- **Provider.** The first provider of kind `tei` with the `embed` cap in the settings' provider table. Texts (`title`, a blank
  line, `body`, at most 8000 characters) go to the gateway's own loopback listener as the editor's
  `POST /p/PROVIDER/embed`, with an in-memory editor token (never stored). The request is counted in `spend` like
  any other. The model name is `tei:PROVIDER`. The hub never starts the provider.
- **Round.** `embed::fill` takes up to 64 stale entities (`vec_stale`) per request and stores the vectors with
  `vec_put` in one `system` tx (tool `embedder`). A failed batch is tried once more; failing twice stops the round.
- **The write checks again.** The provider is awaited outside the writer, so an excise, a revoke's excise, a retire
  or an edit can commit while it answers. The write therefore stores a vector only for an entity that, inside the
  writer's tx, is live at the `ver` and with the text that was read (an excise blanks in place without a new
  version, so the text is compared too); the others are stale again and the next batch sends their text of now.
  Test: `embed::tests::a_text_changed_while_the_provider_answers_gets_no_old_vector` (a held provider). The
  `embed::tests` provider is `ratatoskr-mock llm`, found beside the test binary and built there when missing (the
  run's own target dir and profile, so `--target-dir` and `--release` runs work too).
- **Door 4.** An entity whose source, id or `data.path` the personal-notes deny-list denies (or whose source form is
  unknown) is never sent, whatever the scan's door let in. It stays stale and is looked at again each round.
- **Schedule.** `embed::Timer`: a round starts when the graph writer has seen no write that put text (its `texts`
  count) for a minute and none runs. Lease, status, event and `meta` writes do not count: the hub's
  housekeeping writes every 60 s and would otherwise keep every round away. After a stop the next round begins by sending one text; it goes on only when the provider answers.
- **Spend.** `norn::write::spend::add_spend` takes the write's `Tx` and sets the row's `tx` (class `system`, tool
  `gateway`).

## Readers (Task 6)

Reads never go through the writer. Every `urdr::Store` has a **read lane**: reader threads that each own a read-only
connection (`file:…?mode=ro`, so a reader can neither write nor checkpoint the WAL). A read-only store has the lane
too (`Mode::ReadOnly { readers }` names its threads). `Handle::read` runs a closure on a lane thread; `Handle::read_tx`
runs it inside one deferred read transaction (every statement sees the file as at the first read); `Handle::read_with`
also gives the thread's token and `&mut Connection`.

- **One lane for a file that another process writes.** `urdr::Reopen` (`reopen.rs`) is a read-only store over a path:
  opened at the first ask, opened again when `(dev, inode)` of the path changed (a restore), `Error::Missing` while there
  is no file, `close()` at the stop. The check runs on each ask, with no timer. work.db has one: the hub makes it in
  `serve` (`norn::store::READ_LANE` threads) and the front's `WorkDb`, `CoordDb` and the tools' pool are its clients.
- `urdr::graph::ReadPool` (`graph/pool.rs`) is the closure facade over a lane: `ReadPool::on(lane)` for the hub,
  `ReadPool::open(path, size)` for a test or a tool (a lane of its own, lazy: a missing file is an error at the first
  `with`). `pool.with(|b, conn| …).await` runs the closure on a lane thread (SQLite never runs on an async worker).
- The closure is synchronous, so a caller cannot hold a connection across an await. A long reader (a walk) takes
  one closure per step rather than one for its whole run.
- A connection the closure leaves inside a transaction is closed and replaced: an open read transaction pins a WAL
  snapshot and would block checkpoints.
- **A caller that writes on its own thread** (spor's `streams.db`: its mailbox thread writes, in an order the segment
  files and the SQL share) opens with `urdr::open_owned(b, spec, disks)`: it gets an `Owned`, which keeps the writing
  connection and lends it (`Owned::conn`, `Owned::conn_mut`); no caller holds a `Connection` (`no-raw-connection`), and
  `Owned::end` closes it before the lease is free. The caller stays the file's only writer; urdr's sync thread only checkpoints (on a connection of its own, `wal_autocheckpoint` is 0,
  so no commit waits for the flush); the lane (`Owned::lane`) only reads. The one hook: the owner calls
  `Owned::committed()` after each job it ran (a call after a job that committed nothing does nothing: SQLite's WAL hook
  is the event). It takes in the checkpoints that ran, gives the commits' frames to the pressure gauge, asks the sync
  thread for a checkpoint when the log passes the soft limit, and the pressure goes to the disk's one state as a
  store's does; `Owned::reading()` is the owner's view of it. The upkeep (`keeper.rs`) is the same code the store thread
  runs: no second copy of the trigger or the gauge. No timer: a report waits in a channel until the owner's next call.
- A probe of a file the process holds no store on (the update's backup, a cache header) uses `urdr::open_probe`.

## graph/sql (Task 6)

`graph/sql` is the user's read-only escape hatch into the whole store (user class only). Its runner,
`urdr::graph::sqlro::run(pool, sql, params, deadline, row_cap)`, opens a dedicated `mode=ro` connection per call, not
a pool connection, and hardens it before preparing anything:

- **Defensive mode on, schema untrusted:** `SQLITE_DBCONFIG_DEFENSIVE` on and `SQLITE_DBCONFIG_TRUSTED_SCHEMA` off.
- **An authorizer** that allows only `SQLITE_SELECT`, `SQLITE_READ` and `SQLITE_FUNCTION`. Within functions it
  refuses `load_extension` and `fts3_tokenizer` by name: the bundled SQLite compiles extension loading and FTS3 in,
  and the authorizer must not depend on their API switches staying off. Everything else is refused: writes, DDL,
  `ATTACH`, `PRAGMA`, transactions and savepoints, and recursive CTEs (walks are the graph tool's job). The
  authorizer stays installed for the connection's life, because SQLite may re-prepare a statement during a step.
  This also covers statements that only act when they run: a pragma's table-valued function (`pragma_table_info`)
  prepares a `PRAGMA` when it runs, and `VACUUM` (including `VACUUM INTO`) attaches a database when it runs; both
  are refused at that point. A pragma function SQLite rejects itself is as harmless: `pragma_journal_mode('delete')`
  reads its argument as a schema name and fails with `unknown database 'delete'` before it prepares anything.
- **Lowered limits** on that connection only, because the progress handler cannot interrupt a single opcode
  (`randomblob(999999999)` would allocate about 1 GB first): `LENGTH` 1,000,000, `SQL_LENGTH` 100,000,
  `ATTACHED` 0, `EXPR_DEPTH` 100, `COMPOUND_SELECT` 50, `FUNCTION_ARG` 8, `LIKE_PATTERN_LENGTH` 1,000. The
  process-wide heap limit is not used: it would also bind the writer.
- **One statement:** a second statement after the first is refused (a trailing `;`, blanks or comments are fine).
- **A deadline** through the progress handler (callers default to 2 s) and **a row cap** (default 1,000; the
  answer says `truncated`).

Parameters are JSON values, bound positionally (booleans as 0/1, arrays and objects as their JSON text). The answer
is `Rows { columns, rows, truncated }`, each row an array of JSON values; a blob is shown as `{"blob": LEN}` and a
non-finite real as `null`. A refusal is `SqlRefusal::NotAllowed(action)` (the first refused action: `attach`,
`pragma`, `insert`, `recursive`, `load_extension`, …; DDL often reports `insert` or `delete`, SQLite's check on the
schema table, before its own code), `Deadline`, `TooManyStatements`, or `Sql(text)` for SQLite's own errors, such as
"string or blob too big" when a value passes `LENGTH`.

## Backup (Task 7)

`graph::backup` makes dated copies of the file without a second writer.

- **`vacuum_into(pool, dest)`** runs `VACUUM INTO dest.tmp` on a read-pool connection (a snapshot; writes go on),
  sets it 0600, runs `check` on the tmp, and only then renames it to `dest`. The directory is made 0700. A failed
  check deletes the tmp and leaves any copy already at `dest` (same day included) untouched.
- **`check(dest)`** runs `PRAGMA integrity_check` and FTS5's `integrity-check` (index only, which is all a
  contentless table can be checked for) on the copy. A failed check deletes that copy and answers the failure in the
  `Report` (`ok: false`, `error`); copies under other names stay, so yesterday's remains.
- **`rotate(dir, Policy { daily: 7, weekly: 4 })`** keeps the newest 7 `work-YYYYMMDD.db` and the newest 4 Sundays,
  and removes the rest. Other names (`.tmp`) are never touched.

### The nightly copy and compaction (Task 17)

- **Schedule.** `holl::backup_timer` (pure `due(now, last_ok, since_attempt)`, the clock injected): a copy
  is due when the local time is 03:00 or later, no good copy was made today, and the last try is over an hour old (a
  failure is retried hourly). The hub's task `server:watch-schema` asks it at each look and then waits once for the time
  that it says (no tick). A look comes from a change in work.db's folder or from another deny list in force; a folder that is
  not there yet, or that is made again, is heard of when it is made (`dirwatch::FolderWatch`), and no folder is needed for
  the copy. So a hub that was off at 03:00 copies at its first look after it is ready and has run five minutes (`SETTLE`: the copy is a request on the store's writer, which a shutdown waits out, so a hub stopped in its first minutes never waits for one; a `test-hooks` hub with `DRGNX_TEST_BACKUP_SETTLE_SECS=N` counts as settled after N seconds, for the live row). At start the newest `work-*.db` seeds the record, so a restart does not copy
  twice a day. No copy starts while an excise runs (`backup_timer::excising`) or the writer is not `Ready`.
- **Record.** `graph::run_backup` (the body of `graph/backup` and of the timer) logs and records the outcome;
  `status.store.last_backup` (RFC 3339) and `backup_ok` come from it.
- **`graph::compact`** (`graph/compact`, user only): per batch of 500 parsed
  entities, one writer request deletes the `entity_hist` versions that a later version of the same UTC day makes
  redundant (the kept version takes over the dropped one's `tx_from`, so as-of reads find no gap), then batches of
  500 `link_stat` rows of retired `session` entities that point at a `file` fold into a `<kind>_total` row whose
  `src` and `dst` are both the file. Other origins and kinds are never read for deletion. A batch with nothing to do
  writes nothing, not even a `tx`. `dry_run` counts on a pool connection.
- **`graph/scrub`** is the writer's `checkpoint()` on its own (what an excise ends with).

**The backups on the disk register.** The hub's `records` source (`R/records/disk.rs`) reports each nightly
`<data>/backup/work-YYYYMMDD.db` as a `store-backup` item and each records backup
(`<state>/hub/records-backup/<date>[-n]/`, `records.md`) as a `records-backup` item, so the register counts them and the
guard can remove them. Both are evictable after 3 days, when the disk is below the floor or over the owner's quota. The
source keeps: the **newest two** nightly copies (`backup_timer::copies` lists them newest first), every nightly copy
while an excise runs (`backup_timer::is_excising`), and a records backup made in the last day. Its `remove` refuses the
same (`Kind::Refused`), takes one name under its root and never follows a link. `graph::backup::rotate` still keeps its
own daily and weekly copies; the register only removes what is old and unneeded when the disk is short.

## Export and import (Task 7)

`graph::export` writes and reads a directory of JSONL files.

- **Files.** `entities.jsonl` and `links.jsonl` hold the current state, one object per line, sorted by id (links by
  src, kind, dst), keys in a fixed order, with ids only (no database-local numbers). `tx.jsonl` is the tx log
  (`since` limits it). `history.jsonl` (option) has every earlier version of an exported entity.
- **Content.** Authored entities (`recorded`, `imported`) and the links between them. Parsed entities are rebuilt
  from their files. With `with_activity`: `inferred` entities and `session` entities, `touched` links and
  `link_stat.jsonl`.
- **`allow`** (door 5 for export, door 2 for import) is asked for every entity; a refused one leaves no line, no
  history, and no link to it. On export it is asked for the entities not exported too (parsed, retired), and the
  tx log leaves out every tx that wrote a version of a refused entity or a link at one, so its note never leaves.
- **No half exports.** The files are written into `dir.tmp` and renamed; a failure or panic removes `dir.tmp`, and an
  earlier export at `dir` stays until the new one replaces it. The folders an export makes are 0700; an existing
  parent keeps its mode.
- **Only an export is replaced.** `dir`, `dir.tmp` and `dir.old` must each be missing or a folder holding only an
  export's files (`entities.jsonl`, `links.jsonl`, `tx.jsonl`, `history.jsonl`, `link_stat.jsonl`); a file, a link
  or a folder with anything else (`--out` naming a repository) is refused before a file is written. Backups write a
  fixed file under `<data>/backup/`, and import and the 6 → 7 copy only read or add, so no other path replaces a
  folder.
- **Import** is idempotent by `id` and `ver`: a record present at that version or later is skipped; an older one is
  updated (the old row goes to `entity_hist`); an absent one is created at the record's `ver`. One tx per 500
  records (`actor` and `tool` `import`, class `system`: real versions). A different kind under an
  existing id, a bad line, or a link with a missing end is refused with its line number. Because the class is
  `system`, kinds the guard reserves for the user are refused too.

## Excise (Task 8)

`urdr::graph::excise` removes a text written in by mistake (a secret, a personal note) from everything in
`work.db` that kept it (storage §8.3). It is the one rewrite of history; the caller checks that the user asked
(user class), and `excise` itself refuses an agent or outside agent.

- **`excise(writer, meta, target, fields, reason, blankers)`** is one tx:
  1. **Versions.** A target `Entity(id)` blanks the named fields (default `title`, `body`, `data`; any of `title`,
     `status`, `body`, `assignee`, `data`) in the current row and in every `entity_hist` version. A target `Tx(n)`
     blanks, in every version of every entity, the fields whose `field_tx` names that tx (default: all five), so a
     value it wrote is blanked in the later versions that still carried it. A text becomes `[excised <tx>]`, `data`
     becomes `{"excised": <tx>}`; unset fields stay unset. Versions, `ver` and `field_tx` stay: history still shows
     that something changed, and who changed it.
  2. **FTS.** Each blanked entity's row is put again (delete, insert), then one `optimize` rewrites the segments
     without the tombstoned tokens of every old version (see "Search").
  3. **Vectors.** The `entity_vec` row is deleted; the embedder makes it again.
  4. **`tx` rows.** `answer` and `note`, where set, become the marker for every tx that wrote a version of an excised
     entity (an entity target), or wrote a blanked version (a tx target), and for the target tx. So do the txs that
     name the target without versioning it: a tx that wrote a link at an excised entity, the txs of the events,
     notices and cards a blanker blanks as about it (`Blanker::txs_about`), and every tx whose answer or note holds
     one of the needles (a keyed `work op=task_update` that echoed the target while versioning another). A repeat of a keyed
     request answers `Refused("this answer was excised; read the entity")`, never the old text.
  5. **Blankers.** Each `Blanker` (norn's: events, messages, cards) gets `Excised { entities, txs, marker }` and
     blanks its copies in the same tx; a blanker's error fails the whole excise.
  6. **`excise_log (tx, target, fields, reason)`**: the target is the entity's id or `tx:<n>`; never the content.
- **`ExciseReport { tx, entities, versions, txs_blanked, blanked }`**, plus `needles` (in memory only, never
  serialized): every value removed of at least 12 bytes (`MIN_NEEDLE`; shorter ones would match unrelated text), as
  stored and JSON-escaped, and the blanked notes.
- **`scrub(writer)`** is the writer's `checkpoint()` (see "The writer"), run after the excise's commit, never on a
  second connection: `secure_delete` has zeroed the cells (and the excise's `optimize` rewrote FTS5's old segments, so
  their old pages are zeroed too), and `wal_checkpoint(TRUNCATE)` empties the WAL. No `VACUUM`: the excised text is not
  in the free pages, and the space goes back at the next start. A reader's open transaction keeps the WAL
  (`wal_truncated: false`, `blocked_by: "readers"`, after the 5 s busy timeout); `scrub` can be run again once
  the readers are gone.
- **Outside the file.** `kept_copies_in(data)` lists every regular file under `<data>/backup/` (the dated
  copies) and every file under `<data>/export/`; `holding(files, needles)`
  is the byte search over them (a file that cannot be read is listed). `redact(path, needles, marker)` rewrites a
  file (a session transcript) without the needles, through a `.tmp` and a rename, keeping its mode.
- **Limits.** `link.data`, entity ids and `source` are not blanked. A tx that quoted a value shorter than
  `MIN_NEEDLE` without naming the target otherwise keeps it. A tx target finds its versions with a scan of
  `entity_hist` by `tx_from`, and the needle search scans every tx's answer and note (no index; excise is rare).

## The deny-list (Task 9)

`norn::deny` keeps the user's personal notes out of the store (storage §5.6). The denied root is `HOME/org/`; the
one exception is exactly `HOME/org/board.org` (`Verdict::Board`; `board.org.bak` is denied).

- **`DenyList::read(home, config_dir)`** is the only constructor, and it is private; nothing sets a list's contents (a
  test reads the source to keep it so). The hub has one owner of the list in force, `SharedDeny`, which also has the stamps
  of the files that the list was loaded from. A load replaces the list whole, and a list that says something else is an event
  for its followers (`SharedDeny::changes`).
- **The look at the files** (`norn/src/deny/look.rs`). `SharedDeny` gives nobody a list. A door calls `SharedDeny::look` for
  each question and takes its list from the answer (`Looked`); the getters without a look are built only with `test-hooks`, so
  a door that goes around the look does not compile. (`SharedDeny::refusals` answers for many paths with one look.)
  - The look compares the stamps of the two files (time, size, inode and its change time) with the ones of the list in force,
    and loads first when they differ. It takes the stamps before the load, so a save during the load is another stamp for the
    next look. A file that the disk did not give keeps no stamp, so the next look reads it again.
  - A question counts for a look that begins after it, so a file that was saved before the question is in force for it. One
    look runs at a time: the questions that come meanwhile wait together for the next one.
  - A look that fails or gives no answer in 5 s (`LOOK_WITHIN`) is a refusal, never the list before. A question waits for at
    most the look that runs and its own, and each of the two has the limit for itself. The list stays the same one, with its
    generation, so an answer that comes later is no change of it. `SharedDeny::words` tells of both, a change and an answer
    after a refusal: who was refused follows it and tries again. `SharedDeny::changes` tells of a change only.
  - The search's process has no files. Its look asks the hub (`index/deny-look`), which makes the look and sends the list only
    when the process has another one. A link that is down, or that gives no answer in the time of two looks, is a refusal.
  - Work that goes on after a question's look (a write that waits for the store's thread, a pass of the index) reads the
    list of the last look (`After`) and waits for nothing.
  - What a list let through may leave the machine, or stay on a disk, only while that list is still the one of the files.
    `SharedDeny::stands(&judged)` looks for that. It is asked before each request to a provider (`Sends`, for the lookup of
    keys too), after a vector pack is written and after an export of the graph: else nothing is sent, or the pack or folder
    is removed. `records::if_moved` is the same for writes to the store: what the newer list denies goes again.
  - The hub's task `server:watch-deny-list` makes a look at each word of the config folder, so the followers hear of a change
    also when nobody asks. It waits for no store.
- **Worktrees** (`norn/src/deny/worktrees.rs`). A user entry covers its path in every checkout of its repository.
  Nothing is kept: the path is compared with the entry by name first, and only for a candidate git's files are read, on
  both sides (the checkout's `.git` file and `commondir`, and `<common>/worktrees/*/gitdir` of the repository). A link
  that the other side does not confirm is "not known", which denies. A listed folder that is a whole checkout has no
  name to compare: a `check` asks its repository's list for each such entry. `reaches` and `moved_under` also say yes
  when a root or an entry is in a checkout whose `.git` is a file, or the root is in a folder that such a list names, so
  they take a `Blocking`.
- **Two tiers.** The hard tier is `HOME/org/notes.org`; under `HOME/org/` at any depth, a file whose name starts with
  `notes`, `journal`, `diary` or `personal` (any case), or anything under a folder so named (`HARD_PATTERNS`); and
  the user's own entries. The soft tier is the rest of `HOME/org/`. `check` tries the hard tier before the opt-ins,
  so an opt-in never lifts it, and a grant never reaches it.
- **The user's entries** come from `<config>/personal-notes-deny.json`: `{"version": 1, "entries": [{"kind":
  "file"|"folder"|"glob", "path": "…"}]}`, `~` expanded, resolved through links. They may name paths outside
  `~/org`, and they cover the board too. A file or folder entry denies the path and everything under it. A glob has
  `*` and `?` in its last part only and also denies everything under a folder it matches. The built-ins cannot be
  removed: the file only adds.
- **The opt-ins** come from `<config>/personal-notes-allow.json`: `{"version": 1, "paths": [...]}`. An entry counts
  only if it resolves to an existing regular file under the denied root; a folder, a glob, a missing file, the
  board or a path outside `~/org` is ignored with a warning. An entry in the hard tier is kept but opens nothing,
  with a warning (Task 9b's notice lists it).
- **Failing closed.** A missing file means none. An opt-in file that is unreadable, malformed or writable by group
  or others opens nothing. A deny file that is unreadable or malformed leaves the built-ins; one writable by group
  or others still applies its entries; a bad entry is skipped. Any of those also drops every opt-in, since what the
  user meant to keep out is not known. Each problem is a warning (`warnings()`, for the doctor). A deny file or an
  entry that cannot be read also makes the list `Broken`, which stops the search: `Looked::search` gives an error
  then. No fault deletes a record: `DenyList::waits` says so for each fault that drops the opt-ins, and `apply` (below)
  waits then.
- **The doors of the work graph** ask one list, `Looked::door`: the list in force (with the user's bypass, what the
  bypass holds to), and while the list is `Broken` one that denies every path, with the problem as the reason
  (`DenyList::closed`). So `graph/put-parsed`, `graph/record`, `graph/import`, `records/import`, `records/adopt` and
  `graph/export` refuse a record with a path then, and one with no path goes on. The reader of a record file asks
  `DenyList::file` for each read: `Open`, `Denied` (the file counts as one that is not there: a denied ledger beside a
  plan gives it no marks, rulings or commits) or `Waits` (no decision keeps it out, but a fault, or it is an opted-in file
  that is not there now: it is not read, and its records stay).
  `records/write` and a new plan refuse a file that the list in force denies, and go on while it is `Broken`: the text
  is the caller's own. A list that comes in force during an import, an adopt or a read of a file is applied again after
  it, so nothing that it denies stays. Each move of a mirror asks the same list before it reads or writes the file, and
  each list that comes in force makes the mirrors' task look at every mirror again ([records.md](records.md), "A file that
  the deny-list keeps out").
- **Paths are resolved, never trusted as text.** `check` resolves `..`, doubled slashes, a trailing `/` and links
  with `std::fs::canonicalize` (no `/proc`); a path that does not exist is resolved from its nearest existing parent,
  and a dangling link is followed to its target. A path is denied when its resolved form is, and also when the name
  it was given by is (a link in `~/org` to a file elsewhere). A hidden file of a mirror (`.NAME.mirror-swap`,
  `.NAME.mirror-save-1`: `norn::hidden`) has the text of its file, so it is denied when its file is, for the search, the
  reads of agents, the export and the watch alike. A relative path or a link loop is denied. macOS folds
  case (`cfg(target_os = "macos")`); Linux and Android compare bytes; the hard names fold case everywhere.
- **Every path a record carries.** `paths_of(source, id, data)` gives the source's path (`Source::File`,
  `Source::Spec`), the path inside a path-form id (`spec:`, `plan:`, `file:` whole; `task:`, `step:`, `ruling:`,
  `todo:` cut at the first and at the last `#`), and `data.path`. `check_record` denies a record when any of them is
  denied. `Source::parse` reads schema 6's source strings (`"spec /path"`, `/path`, `commit`, `branch`,
  `recorded`); anything else is `None`, and the door denies the record ("unknown source form").
- **Project roots** (door 3): `check_root` refuses a root inside a denied path, and for a root that contains denied
  paths (`HOME` itself) lists them (`Contains`): `~/org`, the user's file and folder entries, and the names a glob
  matches at that moment. The code indexer (Hrafn, in the hub) has one door, `files::list`
  (`crates/hub/hrafn/src/files.rs`), the one place every indexed path passes, with the hub's deny check as its
  `allow` closure (`Fn(&saman::Blocking, &str) -> bool`: the deny check reads files, so it runs on a blocking
  thread and takes the token; the opt-ins ignored): a root it denies is refused before its `.drgnx/search.toml` is read, and every
  listed file it denies is dropped before anything reads it.
- **Import and export** (doors 2 and 5): `may_import` and `may_export` are the hub's filters for `graph/import` and
  `graph/export` (`check_record` over the record's source, id and `data`; an unreadable source string is denied).
  Export asks again at each run, so a path the user denied after it came in does not leave. When the list changes while the
  export writes, its folder is removed and the call is an error; what an import wrote under the older list goes again.
- **The canary** (Task 19): `norn/tests/canary.rs` drives the Rust-only doors (crafted `graph/put-parsed` payloads,
  the 6 → 7 migration of `test/fixtures/work-db-6-canary.sql`, a tampered import, export after a new deny entry) and
  `test/conformance/privacy/personal-notes-canary.jsonl` the whole path through the scan and Hrafn; random
  bytes planted in fixture notes must reach no store, WAL, export, provider request or log, and no file under
  `HOME/org` may change. The entity embedder's door (Task 12b) joins them there.

## The opt-in (Task 9b)

`norn::privacy` applies the two files of the deny-list (`personal-notes-allow.json`, `personal-notes-deny.json`) to
the store; the user's commands write them (call 8; question 5).

- **`apply(writer, deny: Arc<DenyList>) -> PrivacyReport`** compares DENY (just loaded, and already in force in the
  hub's `SharedDeny`, so no door lets back in what goes) with the **applied state**, `meta` `privacy:applied`
  (`{opt_ins, denied, ignored}`: the opt-ins that open something, the user's entries as `kind:path`, the
  warnings). Only `apply` writes that key (a test reads the sources); the `privacy:` key guard (`privacy::register`,
  called by `grants::register`) refuses every class but the user's.
- **A file with a fault deletes nothing.** An excise cannot be taken back, so only a decision of the user deletes: a deny
  entry added to a file that is right, or an opt-in taken out of one. While `DenyList::waits` (a deny file that is `Broken`,
  gone since the hub started, writable by others, or has an entry of the wrong kind; an opt-in file that cannot be read, is
  malformed or is writable by others), `apply` retires, excises, scrubs and writes nothing. Its report names the problem,
  with no path, and says that nothing is removed until the file is right, so the hub sends the notice once for each
  change of the files, and the doctor lists it. The applied state stays, so the first list with no fault is compared with
  the last one that had none, with no restart. A new deny entry in a file that others can write waits too. **A deleted
  opt-in file is a decision, not a fault:** a user who deletes it expects the notes to go, so every opt-in is revoked. An
  entry of it that opens nothing (a glob, a folder) is no fault either: that opt-in goes.
- **An opted-in file that is not there keeps its records.** A move or a disk that is away is no decision: the entry opens
  nothing, but `DenyList` holds its path in `absent` (`DenyList::keeps`): `apply` leaves the records and the opt-in in the
  applied state, and for a reader and for its mirror the file waits (`FileDoor::Waits`). The entry taken out, or a deny
  entry for the file, deletes them; a path in the hard tier is never kept. The file that comes back is open again from the
  next load of the list.
- **What the list now denies goes.** Every entity one of whose absolute paths (`deny::paths_of`) the list denies is
  retired with its current links (one tx, which reads the applied state and the denied entities itself, inside the
  writer: a write queued before it is seen, so nothing it stored with the old list stays; when nothing is denied
  the tx is rolled back and writes no row), then excised entity by entity (`excise::FIELDS`, reason "personal-file
  opt-in revoked", `write::blankers()`), its source's `parsed_file` row forgotten (so a later opt-in is read
  again), then the applied state and the notice are written (one tx), then `scrub`; the report lists the copies
  that still hold an excised value (`excise::holding`): `backups_holding` (`deletable_copies_in`: `backup/` and the
  other versions' `work.db`) and `exports_holding`. **The older folders of the hub's other stores** and the older
  `streams` folders are searched by one function, `norn::privacy::older_holding` (`runstav::stores::other_hub_files`),
  for an excise and for a revoke (`apply_in`, with the hub folder that `CoordDb::set_hub_folder` holds); a hit is
  `older_holding`, is kept in `held_copy` so that each later `graph/privacy` names it until the file is gone, and no op
  removes it. A `work.db` of another version that can be the only copy of newer days (`runstav::stores::work_copy`:
  the one that `--back` left, one that the record does not list or that was written to since, each one when there is no
  record) is treated the same way. `older_goes` (`OLDER_GOES`) says when such a folder goes, and a revoke's notice
  counts the files. When a deletable copy is the `work.db` of the version before, the answer says first that its
  deletion ends `update --back` (`way_back_note`). **`apply` and `tick` never delete a file:** a
  change of the opt-in file by anything else (an agent too) must not cost a backup. `delete_copies_in(data, wanted)`
  deletes those of WANTED that are deletable copies, nothing else and never an export; only `graph/privacy
  {delete_copies}` (user only) calls it. Each entry of WANTED is a `ListedCopy` of an answer's `backups_listed`:
  the path and a mark of the file's size and change time at that time (`norn::privacy::mark`). A file that has
  another mark now (written again, or made again under the same name) is kept. An answer lists the held copies
  again, with their marks of that time. This covers a revoked opt-in, a new deny entry
  and a change made while the hub was down alike. An entity already retired and excised since is skipped; relative
  paths are not looked at. Added opt-ins need nothing: the next scan reads them. Link `data` is not excised (as for
  every excise).
- **The notice** is an `event` row (kind `status`, agent none) in the applied state's tx: "personal-file opt-ins
  changed: +X / −Y", then "; your deny list: +A / −B", "; N ignored", "; N excised" when non-zero: counts, never a
  path. `PrivacyReport.notice` carries the text; nothing is written and it is `None` when nothing changed.
- **The mirrors end first.** The hub does not call `apply` itself, it calls `stjorn::records::mirror::apply_privacy`: in
  one turn of the mirrors' queue each mirror whose file the same list denies ends, its stored edits go, and its file stays
  as the user left it ([records.md](records.md), "A file that the deny-list keeps out"). Then `apply` retires the records.
  The report's notice gets the number of mirrors that ended, and the number of files with a save that waits because it could
  not go back into the file.
- **`tick(watch, deny, home, config_dir, apply)`**, from the hub's 2 s schema tick: at the first tick, and when
  either file's `(mtime, size)` moved, it reloads the list into `deny`, then gives it to `apply` (the hub's is
  `apply_privacy`). The hub broadcasts a changed
  report as a `notice` event (`key` `privacy-opt-ins`, level `warning`) to every editor and wakes `coord/notify`. A
  failure (a store not ready) is said once and tried again at the next tick.
- **`graph/privacy {reload, delete_copies?}`** does the same at once for the commands: load, swap, apply, then
  delete the named copies; the answer is the report plus `backups_removed`. Its `notice` is the text for the user, and is
  left out when there is nothing to say (also when the tick applied the same files before and told every editor).
- **The commands** (`drgnx-store-{allow,revoke}-personal-file`, `drgnx-store-{deny,undeny}-personal-path`) refuse
  a folder, a path outside `~/org`, the board and the hard tier (the built-in names, and the
  user's entries) before asking; confirm with the resolved path; write the file with `drgnx-file-write-text
  :private t` (a temp file renamed, `0600`); refuse to overwrite a file with a mistake; then call `graph/privacy`
  through `drgnx-hub-call-sync` (30 s). A hub that does not answer leaves the file written: the tick applies it.

## Scope and grants (Task 10)

All in `norn::{scope, grants}`. The caller, its class and its project come from the connection, never from a tool's
arguments.

- **`Caller`** `{ class, actor, session, profile, job, project, backend }`. `Caller::from_identity(&Identity,
  &ProjectCache)` builds it for a tool connection: a session drgnx runs is class `agent`, actor `agent:<sid>`, with
  its sid, profile and job, and the project of its `home` (a job's agent runs in the job's worktree, which shares
  the repository's project); an outside agent is class `ext`, actor and session its `ext:KIND:PID-HASH` name, and
  the project of the cwd its bridge reported; no identity is class `ext` with nothing. It runs no git: the project
  comes from the `ProjectCache`, filled before (below). A folder the cache has not resolved and registered gives no
  project. `Caller::user()` is a proven user connection. `tx_meta(tool)`
  makes the write's `TxMeta`; `may_write_into(project)` is the user anywhere, an agent only its own project.
- **`scope::for_caller(conn, &caller, now)`**, computed from the rows on every call and never cached:
  - class `user` (and the hub's `system`): everything;
  - `agent` and `ext`: the caller's project plus the projects of every active `read` grant whose `who` is the
    caller's project, profile or session (`*`: every project, future ones too);
  - `allows(project)`: in scope `Full`; an entity without a project (`agent:`) `Stub`; otherwise `Hidden`.
    `reach()` gives the same as `Everything`, `AnyProject` or `Projects(&[n])` for queries that filter by project;
  - a caller with no project and no grants reaches nothing but stubs.
- **`valid()`** is cheap and never blocks (walks call it from async code before each level). Each database file has
  a watch: `grants::{create, revoke}` bump it inside their tx (`scope::grants_changed`), and every `for_caller`
  bumps it when the grants' highest `updated_tx` moved since the last look, so a change made by another path (a
  revert, an import) still ends older scopes at the next scope computed on that file. A scope holding a grant that
  has since expired is not valid either. The user's scope does not depend on grants and stays valid.
- **Grants** are entities of kind `grant` (`grant:<8 base36>`, no project), `status` their lifecycle's word
  (`norn::lifecycle::grant`: `active`, `spent` by the one change of the card it was made for, `revoked` by the user,
  `expired`: stored by the hub's timer, then retired), `data
  {who: {project: N} | {profile: NAME} | {session: SID}, what: {project: N} | "*" | {task: N}, access: "read" |
  "edit-user-tasks", expires?}`. A row that does not parse opens nothing.
  - `create(tx, who, what, access, expires)`: a `read` grant opens a project or `*`; an `edit-user-tasks` grant a
    task, a project or `*`. The named projects and task must exist; `expires` must be later than the tx.
  - `create_matrix(tx, who, action, target, host, expires, card)`: the user's yes to a browser row's card (the
    permissions matrix's grant record; [coordination.md](coordination.md), "The matrix in the hub"). `who` is
    `{session: SID}` or `{plan: ID}` (only a matrix grant names a plan), `what` `{matrix: ACTION, host?: "H:P",
    target?}` (a host only for `browser.web`, a target, required, only for `browser.private`), `access` `matrix`,
    `card` the card it answered. It opens no store access. `matrix_grants_for(conn, action, session, plan, now)`
    lists the active ones for a session or its plan.
  - `create_matrix_change(tx, session, change, expires, card)`: the user's yes to a bound outside agent's
    `graph.change` card: `who` `{session: "ext:…"}`, `what` `{matrix: "graph.change", change: {method, record,
    digest}}` (`grants::Change`), with `expires`. The gate lets one call of exactly that change through and spends the
    card (`cards::matrix_card_spend`).
  - `revoke(tx, id)` sets `revoked` (the user only); false when there was no active grant. `spend(tx, id, card)`
    sets a settings card's "Allow once" grant `spent` once its change was proposed. Making, editing and revoking are
    the user's; the guard lets the `hub` actor write a stored grant too (its timer expires and retires them), never
    make one, and refuses imports and scans.
  - `list(conn, &caller, &Filter { who, active }, now)`: the user sees every grant; an agent or ext caller only the
    grants whose `who` is its own (others would name other projects).
  - A `task-write` grant (`create_task_write`, `edit`; the user's, refused for any other class): `who` also
    `{"agent": ID}`, `{"kind": KIND}` (an `ext:KIND:…` caller) or `{"any": "outside"}`; `what` a project, `{"plan": ID}`
    or `{"task": N}` (the task and its `parent_of` descendants), never `*`; `ops` (1 to 32 of `create`,
    `update.title|body|acceptance|priority|labels`, `status.<s>` for every status but `parked`, `note`, `link`,
    `split`, `claim`). `may_write_task(conn, &caller, task, ops, now)` is true when active grants of the caller cover
    every op for the task; it is also what opens a write across projects (the tracker's `writable_task`, `ends`),
    and `status.done` is inert while `setting:only-user-closes` is on. With no grant everything is as before.
  - `may_edit_user_task(conn, &caller, task, now)`: an active `edit-user-tasks` grant for the task, its project or
    `*`, and the task in the caller's own project (a grant never opens writes across projects); the user always.
  - `may_edit_records(conn, actors, project, now)`: an active `edit-records` grant (a project or `*`) for one of the
    agent's ids, so that it may write md files in the folders of `agents.record-folders`.
- **The class check is in the write path.** `grants::register(&mut Guard)` puts norn's two rules into urdr's guard:
  kind `grant` needs class `user` ("grants are the user's"), and `meta` keys `setting:*` need class `user` ("settings
  are the user's"). `entity::{create, update, retire}` check it on every path, so a proposed tx, an import (class
  `system`), a parsed entity (class `system`) or any agent tool that names kind `grant` is refused;
  `grants::{create, revoke}` check it first too. Test: `grants::tests::every_agent_reachable_write_is_refused`.

## Settings history and grants (Urdr Task 10b)

Built in the unified-settings plan (its Task 23; design §12, §13), in `norn::options` and `norn::grants`. The file
stays the truth for a setting; the store records its history as entities of kind `option`.

- **Ids** (`options::parse_id(&str) -> Result<OptionId, BadId>`; `OptionId { scope, dir, mode, var }` prints back
  as its id):
  - `option:global:<var>` and `option:global:mode/<mode>:<var>` (`settings.toml`);
  - `option:private/<project>:[dir/<sub>/:][mode/<mode>:]<var>` (your private workspace file) and the same with
    `shared/` (the repository's `.drgnx/settings.toml`).
  - `<project>` is the Urdr project id without `project:` (`[a-z0-9-]`), or `root-<12 hex of sha256(true root)>` for
    a folder with no Urdr project. `OptionId::project()` gives `project:<project>`, or `None` for a global id and a
    `root-` folder.
  - A dir is relative, ends in `/`, and has no empty, `.` or `..` part; a mode has no `/`; the variable comes last,
    is not empty and does not start with `dir/` or `mode/` (it may hold `/` and `:`). No part holds whitespace or a
    control character, and an id is at most 1024 bytes.
- **The `options` grant** is a grant (above) with `access: "options"`, `what: "options:global" | "options:project"`
  and optional `names`: 1 to 64 globs, `*` the only wildcard, no `/`. `grants::create_options(tx, who, what, names,
  expires)` makes one (user class only, as every grant). An `options` grant opens no reads, and a `read` or
  `edit-user-tasks` grant never names an `options:` scope or carries names; a row that mixes them opens nothing.
- **The rule** (`options::rule`, registered by `grants::register`), on every write of kind `option`:
  - every class: the id parses;
  - the user: passes;
  - an agent (`Class::Agent`, a proposed tx included): the name is not on the deny-list (`DENIED`); for a private or
    shared id, the agent's project is the id's project and the entity's `project` column is that project
    (`NOT_ITS_PROJECT`); a global id has no project; and an active `options` grant whose `who` is the agent's
    project, profile or session, whose `what` is the id's scope (`options:project` covers the agent's own project's
    private and shared ids, never a `root-` folder) and whose `names` match (`NO_GRANT` otherwise);
  - the tracker scan (class `system`, tool `scan`: `graph/put-parsed`; `options::scan_may_write`, unified-settings
    Task 24): a repository's `.drgnx/settings.toml` describes the repository, never your global or private settings,
    so only a shared id ("settings are the user's" otherwise), made `parsed` by a create (a write to a stored one
    keeps its origin: a shared setting's history holds your Settings changes and the repository's alike), in the
    project the id names, live (`NOT_THE_REPOSITORYS`; a `root-` folder: no project). What it records applies
    nothing: workspace trust decides what the file's values do;
  - an outside agent, the hub and an import (`Class::Ext`, `Class::System` with another tool): refused ("settings
    are the user's").
  - `options::may_write(conn, &caller, target, now)` is the same check without a write (the hub's `work op=setting_change`
    asks it before it records a proposed tx; [hub.md](hub.md#agents-change-settings)).
  - `options::may_read(conn, &caller, scope, now)` is `work op=setting`'s: the user always; anyone else under an active
    grant of its own `who` that is an `options` grant of the scope or a `read` grant covering it (`*`, or its own
    project for private and shared; `NO_READ_GRANT` otherwise). `options::option_id(scope, project, name)` is the
    id of an agent's plain setting (never a dir or mode section; `NO_PROJECT` for a project scope with none).
- **The deny-list's name half** (`options::deny::is_denied(name)`, call 9): the names, prefixes and suffixes of
  `test/fixtures/settings-deny.json` (the security settings, `eval` and `mode`, `drgnx-trust-*`,
  `safe-local-variable-*`, the risky endings (an Emacs-era rule kept as a real one) and design §4.4's program endings, case folded), and every name
  no variable has (`options::deny::is_not_a_name`: a keyword such as `:eval`, `nil`, `t`, whitespace, a control
  character or one of the file's `characters`, which the editor refuses too; `work op=setting_change` and `work op=setting`
  refuse such a name before any grant or card). The test `options::tests::deny_table` keeps the Rust lists equal
  to the file and runs its cases, and the editor's `drgnx-settings-agents/the-shared-deny-table` runs them against
  its check, which adds what the setting table knows.
- **`graph/put-parsed`** (Task 24) takes `option` entities from a `file` source whose path ends in
  `/.drgnx/settings.toml` only: each id a well-formed shared id, `data` only `value` (a text), `file` (the source's
  path) and `line` (a number). Anything else refuses the source, which stores nothing (`norn::parsed`). The entity's
  project is the repository's (the source's folder, resolved as for every parsed entity); the guard checks it again.
- **`settings/record`** (Task 24; `norn::write::options::{project_of, meta, record}`; the method:
  [hub.md](hub.md#settings-history)): one call is one tx of the editor's, its `tool` the call's, its `req`
  `settings <req>`, `reverts` the tx it undoes (which must exist), and `project` the ids' (one project per call; a
  project the store does not know is refused). Each change makes its entity (origin `recorded`, `data {value, file,
  line}`), brings back a retired one, or gives it a new version; a removed setting's `data` has no `value`. A value
  `runstav::secrets::looks_like_secret` flags is never stored: that version's `data` has no `value` and
  `redacted: true` (the next value in the clear drops the flag).
- Tests: `options::tests::{id_grammar, project_is_the_ids_project, deny_table, globs_match_star_only}`,
  `grants::tests::{every_agent_reachable_write_is_refused, an_options_grant_allows_its_names_only,
  project_grant_covers_private_and_shared, options_grants_are_well_formed_and_open_no_reads}`,
  `write::options::tests::{one_tx_per_call, a_tx_of_another_project_is_refused_in_the_write,
  the_project_is_the_ids_live_project, a_retry_is_one_tx,
  removed_is_null, a_secret_is_never_stored, reverts_is_recorded, a_retired_option_comes_back}`, `norn/tests/parsed.rs`
  `a_repositorys_settings_file_brings_its_shared_options`, `urdr::graph::guard::tests::{a_rule_decides_from_the_target,
  a_rule_sees_a_creates_origin_only, every_entity_write_runs_the_rule}`,
  `urdr::graph::export::tests::an_import_runs_the_rule_on_both_paths`; rows `history/*`.

## Trust (Task 10)

`norn::trust`: every text field a tool returns carries its author, `Authored { text, by, class, tx, project, trust
}`, read by `trust::authored(conn, &ent, field)` from the field's `field_tx` entry and that tx's `actor` and `class`
(`project` is the entity's project id).

- `trust` is `user` for text a user-class tx wrote, and for text of a parsed entity written by the scan (class
  `system`). Everything else is `untrusted`: agents' and outside agents' text, the reader's own included, and the
  hub's other `system` writes, which carry what agents sent. A tx that cannot be read gives an untrusted `unknown`
  author.
- `fence(text, by, project)` renders untrusted text as `<untrusted-data by="…" project="…">…</untrusted-data>`.
  Inside the text, a backslash goes after the `<` of every `</untrusted-data` and `<untrusted-data` (ASCII case
  ignored), so the text can neither close the fence nor open one that claims another author. `by` and `project` are
  one line of at most 80 characters (`runstav::text::one_line`) with `&`, `"`, `<` and `>` escaped.
  `Authored::render()` fences untrusted text and leaves the user's as it is.

## Projects (Task 10)

`norn::project`. A project's id is `project:<root commit, 12 hex>`.

- `resolve(cwd)` runs the hardened git of `hello` (`draugr::git`, the root-owned git, a minimal environment, 3 s)
  and answers `Ok(Some(ProjectRef { id, root, slug, root_commit, roots }))`, or `Ok(None)` outside a repository
  (git ran and said so, or the folder does not exist) and for the home folder itself. When git cannot answer — no
  trusted git (Android), it cannot start, or a call takes over its 3 s (it is killed) — it is an error naming the
  git command, the folder and what was seen (how long the start took; whether git was still running, or had ended
  with its output still held open elsewhere). No caller reads that as "no project": the hub's callers that answer a
  request (a job's placement and its project's settings, a session's launch and its hooks, a proposal, a plan
  run's step, `tasks/write`, the graph's writes, a session's scope, the coordination tools' caller, a search, whose
  error the Search view shows on its state line) answer the error. A hook point fails closed: a project's hooks can
  be guards, so the step behind it (at the seam, the adapter's `before_tool` and Codex's, a hub tool's server) is
  refused, the agent is told why and the chat shows it; only the seam's row that a hub tool is hooked at its server
  (a note, not a guard) is left out, with a warning. A task's scope, the manager's budget and the tracker's head go
  without the project with a warning in the log. Nothing is kept, so the next look asks git again; the migration
  stops as busy and tries again on the next tick. It is
  blocking: it never runs on an async worker or under the writer's lock.
  - `root` is the main repository's top-level: a linked worktree's common git dir is the main `.git`, so worktrees
    share their repository's project. `slug` is its folder name.
  - With several root commits (an unrelated history merged in), the earliest committer date wins, ties by sha.
  - A repository without commits gets `project:x-<8 base36, random>`.
- `register(tx, &root)` answers the project entity's `n`, making it when new (kind `project`, title the slug, its
  `project` column its own `n`, `data {root, path}`):
  - with a root commit, the stored project made from any of the repository's roots (so a later merge of an earlier
    root, or a renamed folder, changes nothing); a `project:x-…` project of the same folder gives its aliases to
    it, is retired, and names it in `data.moved_to`;
  - without one, the `project:x-…` project of the same folder.
  - The slug becomes a `project_alias` row when no project holds it yet (a rename adds one). The row is written by
    urdr's `entity::set_alias`, the one writer of `project_alias`.
- `ProjectCache` keeps resolved folders so `Caller::from_identity` runs no git: `fill(dir)` resolves (blocking;
  git's error is returned and nothing kept),
  `unregistered()` lists what one write should `register`, `set_registered(id, n)` records the answer,
  `project_n(dir)` is what callers get, `forget(dir)` drops one. The hub fills it when a session starts; the
  migration fills it before its transaction.

## One schema chain, opened by the schema manager

`work.db` has one schema chain, `norn::schema::CHAIN` (`SCHEMA` = `runstav::registry::SCHEMA`, 22 now; 21 added
`spend_day`, 22 took the migration-era `tx.imported` flag and the `ledger-of` reading of the view `edge` away: a step
each): the tables, the views and `GRAPH_DDL` as the `create` of the chain. It is a source store (the user's only copy of
the records, notes, reports, steps and spend). The graph writer's opening rule (`norn::schema::open_rule(path)`) runs the
schema manager of `urdr::schema` on the file first, the one decision for every store (the rules are in
[standards/store.md](standards/store.md), "Schemas", which is also the one way to open a store):

| The file | The answer |
|---|---|
| missing or empty | made at the schema, with a new `instance` in `meta` |
| the schema | kept: `Ready { schema }` |
| older, down to the chain's base | migrated forward in one transaction after a checked backup (`VACUUM INTO`, under `<data>/backup/pre-<commit>/`) |
| below the base, or a failed step | a refusal at hub start: a source store that a rebuild would empty is left as it is; only `drgnx update` with the user's answer, or `drgnx store reset NAME`, makes it again (backup first) |
| newer than the chain | a refusal (a source store is never made again by a start) |

A store that is made again is filled from the docs by an adoption of the org folder (`stjorn::records::adopt::adopt`:
the plans, specs and decision records, then the ledgers, each a mirror again; the deny-list still applies). The sections
below say what each table holds; the schema numbers in their titles are where the table first appeared.

## Copy-on-write: NOCOW on the derived stores (Hrafn redesign, 2026-12-10)

A store file that is rewritten in place all day is the case that btrfs's copy-on-write likes least: each page written
goes to a new extent, and a 27 MB store file ended with about 4,500 extents after 4,000 single-row commits, against 2
for the same file with NOCOW (`chattr +C`; measured on a btrfs disk with a loader that commits all the time). Under `synchronous=FULL` on a busy disk the copy-on-write file also had the long commits (p99 120 to
158 ms against 8 to 22 ms). NOCOW means no data checksums and no compression for the file, and a snapshot or reflink of
the file makes it copy-on-write again.

The rule, by the store's `Class` (`urdr::schema`):

| Class | NOCOW | Why |
|---|---|---|
| `Derived` (the code index, vectors, history index: `code/*.db` and the others in the registry) | set | made again from its source: it loses nothing that a rebuild does not give back |
| `Source`, `Live` (`work.db`, `runtime.db`, the decisions, the edit history) | never | the user's data keeps the integrity btrfs gives (checksums, compression), and its `FULL` sync stays |

- `urdr::schema` is the one door that makes a store file, so it is the one place that sets the flag. `make_file` makes
  the empty file of a derived store through `eitri::create_new_nocow` (`O_EXCL`, then the flag on the empty file; a flag
  on a file that holds data has no defined effect), then the empty `-wal` and `-shm` the same way, before the first
  connection opens it. SQLite makes the side files plain at its first write and again after the last connection closes
  them, so they are made empty and NOCOW at every open of a derived store (a file that is there is left as it is).
  `eitri` owns the call (`FS_IOC_SETFLAGS`); it sets the flag only on btrfs (`statfs` says so), and on any other file
  system, and on macOS, it sets nothing and says nothing.
- A store that exists keeps its state: its file stays copy-on-write until the store is made again (`drgnx store
  reset`, or a rebuild by the schema manager). Only its `-wal` and `-shm`, which are transient, get the flag at the
  next open.
- A refused flag (a read-only mount, a missing right) does not stop the store: the file is made copy-on-write and the
  hub log has the line `NOCOW was refused for a derived store file`.
- `drgnx doctor --json` has `store.nocow`: one entry `{file, path, nocow}` for each derived store file that exists:
  `true` (the flag is set), `false` (copy-on-write: made before this rule, or a flag refused) or `null` (the file system
  has no such flag). Source and live stores are not listed.

## Schema 8: exec, report, proposal and the step table (agent system part 1, Task 4)

`norn::migrate8` moves a schema-7 file to 8 in one `BEGIN IMMEDIATE` transaction (the opening rule runs it after
schema 7 is made, migrated or found, so schema 6 and a fresh file arrive at 8 too; a crash leaves 7). It adds the
`step` table and sets `schema = 8`; no row is rewritten (`migration_7_to_8_keeps_every_row`).

- **Kinds** (`norn::kinds`): `exec` (a job the hub runs: `norn::write::exec`, status `running` then `done`, `stopped`,
  `timed-out` or `lost`), `report` (what an agent ends a task with: `write::reports::submit`, linked `report_of` its
  task) and `proposal` (a generated view's edit, decided by the user; Task 14b).
- **Status** `waiting` (on a job, a machine or another agent). `norn::tracker::board_column(status)` maps statuses to the
  board's columns: queued (`open`, `blocked`, computed `ready`), running (`claimed`, `running`), waiting, needs-you
  (`needs-input`), review (`in-review`), done (`done`, `dropped`).
- **Links**: `waits_on` (session or task to exec), `report_of` (report to task), `proposes` (proposal to plan, task,
  note or report), `narrows` (grant to grant); `implements` now also reaches a `decision`.
- **`run` and `stream`** (`norn::kinds`): a `run` is a recorded run (a merge-gate check, a live recording; later agent
  or training runs) and is written only by the hub (`Class::System`: an agent, an outside agent or the user is refused
  with `runs are the hub's`); it is linked `ran_for` a task, a commit or a plan. `graph/import` (only the user may
  call it) writes as the system and so restores runs from an export: a restore keeps the run history, while no agent
  and no live edit can forge one. A `stream` (id `stream:<n>`, data
  `{store_id, branch?, task?}`) is linked `stream_of` a task. Neither link changes readiness.
- **`step`** (one row per unit of an agent's timeline): `id, session, task, plan, project, agent, provider, seq, class,
  start, end, tool, tool_kind, message_id, turn_id, snapshot, log_version, tokens_in, tokens_out, cache_read,
  cache_write, cost, cost_unit`. The owners are entity ids (text); `seq` counts a session's steps from 1 (assigned by
  `write::steps::open`); `class` is `think`, `tool`, `job-wait`, `machine-queue`, `user-wait`, `paused` or `stalled`;
  `end` is null while the step runs. `write::steps::{open, close}` write it; `read::steps::for_session(conn, sid,
  since_seq)` lists a session's steps and `rollup(conn, Scope::{Session, Task, Plan, Project}, id)` sums seconds by
  class (closed steps only), cost by unit (units never mix) and tokens.
- `status.schema`, `store.schema` and the hub's read-only rule said 8 here; they say 10 now (schemas 9 and 10 below).

## Schema 9: asks, step detail, worktree bases and conclusion sources (agent system part 2, Task 1)

`norn::migrate9` moves a schema-8 file to 9 in one `BEGIN IMMEDIATE` transaction (the opening rule chains it after
`migrate8`; a crash leaves 8; no row is rewritten: `migrate9::tests::upgrade_keeps_rows_and_is_idempotent`).

- **Kind `ask`** (what the user asked: `{text, at, by: user, channel: say | chat | manager | brainstorm, session?,
  message_id?}`) and **link `asked`**, ask to `spec`, `plan`, `task` or `session`. The hub writes them as
  `("hub", Class::System)` through `write::work::{new_ask, link_asked}`; kind `ask` is registered with the class guard,
  so an agent's `graph_write` of it is refused.
- **`step_detail`** (what a timeline step read, searched or fetched; one row per `step`): `step, tool, kind, path,
  line_start, line_end, query, url, title, parent_tool, origin`, with `origin` one of `acp`, `acp-title`, `browser`,
  `command`, `opened`; `parent_tool` is the `Task` tool call of the Claude Code subagent that made the step (every
  subagent step has a row for it). Content is never kept. `write::work::put_step_detail`, `read::work::step_detail`.
- **`worktree_base`** (`worktree, repo, base_branch, base_commit, base_tree, at`): where a worktree branched from.
  `write::work::put_base`, `read::work::base`.
- **`decision.sources`**: `decision` is a view over the entity, so the migration recreates the view with a last column
  `sources` (the `sources` key of the entity's `data`, a JSON array). A conclusion names at most 12 sources
  (`{path, lines?: [a, b]}` or `{url}`; `write::work::check_sources`). On a `finding` note the same array is the
  `sources` key of its data.
- `write::work` refuses every author but `("hub", Class::System)`: nothing is written (`work::agent_write_of_ask_is_refused`).

## Schema 10: `entity_vec` keyed by `(n, model)` (Hrafn)

Schemas 8 and 9 kept `entity_vec` keyed by `n` alone, so a second embedder's vector replaced the first's.
`norn::migrate10` moves a schema-9 file to 10 in one `BEGIN IMMEDIATE` transaction (the opening rule runs it after 9,
so older files and fresh ones arrive at 10 too; a crash leaves 9): it builds the table keyed `(n, model)` with
`without rowid`, copies every row with its model (a row with no model keeps the empty name, which no embedder asks
for), drops the old table and sets `schema = 10`. A table that already has the key (a file made from today's DDL) only
gets the number. A second move does nothing. Tests: `rebuild_keeps_every_row_and_its_model`,
`a_second_model_sits_beside_the_first`, `a_table_with_the_key_is_left_alone`, `a_failed_move_changes_nothing`, and
`tests/entity_vec_schema8.rs` (a schema-8 file through the real opening rule). A file above `norn::store::SCHEMA` is
read-only.

## Schema 11: forecast samples (agent system part 5)

`norn::migrate11` moves a schema-10 file to 11 in one `BEGIN IMMEDIATE` transaction (a crash leaves 10): it adds
`step.context` (the session's context size in tokens when the step closed: a turn's last step and a job wait) and two
tables. `forecast_sample` has one row per finished task, keyed by the task id (`JOB#N`, or `JOB#manager` for the job's
manager, with `tasks` its task count): the tokens by class, the turns, the active, wall and job-wait seconds, the
wakes and cold wakes, the context, the cost with its unit (`usd` from the gateway's `spend` rows, else `usd-est` from
the steps), the outcome, and `last_step`, the newest step id the row covers. `forecast_made` has what a forecast said
when a job was proposed (p50 and p90 of tokens, seconds and cost, its basis and sample count), keyed by job and task
(`JOB` is the plan's total). Both hold numbers and ids only: a brief is kept as its length in bytes. The rows are
derived from `step`, `spend` and the job and session entities (`norn::forecast::sample`), so they are rebuilt by the
same sweep after a restart. Tests: `the_previous_top_moves_to_11_and_a_second_open_changes_nothing`,
`a_schema_7_file_goes_through_to_the_top`, `a_failed_move_changes_nothing`.

## Schema 12: the timeline's step facts (agent system part 4)

`norn::migrate12` moves a schema-11 file to 12 in one `BEGIN IMMEDIATE` transaction (a crash leaves 11): four
nullable `step` columns, so old rows keep every value and read the new ones as empty.

- `acp`: the agent conversation (its ACP session id) the step ran in. A revert keeps the hub session and starts
  another conversation under it, so one session's steps can name several.
- `head`: the worktree's commit when the step's snapshot was taken. It is read from the worktree's ref files, never
  by running git there (`timeline::snapshot::head_of`: `HEAD`, the loose ref, then `packed-refs`, each without
  following a link, a FIFO refused at once; a linked worktree's `.git` file is followed through `gitdir:` and
  `commondir`). The agent writes those files, so a ref name must stay under `refs/` with no `..`, and only a full hex
  object id is kept: a hint, checked before it is used.
- `history_op`: the edit history's record the step anchors.
- `undone_by`: the revert record that abandoned the step. `norn::write::steps::mark_undone(session, after_seq, op)`
  marks the steps after a sequence number, and a step an earlier revert marked keeps its mark.

The link kind `forked_from` (session → session) is added for a session forked from another's conversation. The
timeline's wire `Step` carries the four facts and `revertible`: true while the step has a history record and its
session's snapshots were not removed at the checkpoint cap in this hub's run. Tests:
`upgrade_keeps_rows_and_is_idempotent`, `a_schema_7_file_goes_through_to_the_top` (in `migrate12`),
`mark_undone_marks_only_after_seq`, `step_carries_acp_head_and_revertible` and the `head_of_*` tests.

## Schema 15: the `node` view lists the importer's tasks

`norn::migrate15` moves a schema-14 file to 15 in one `BEGIN IMMEDIATE` transaction (a crash leaves 14): the compat
view `node` is made again with every task that is no job task (`data.job` empty) — the records importer's
(`task:rec-…`) as well as the scanner's (`task:/…`), and a node's `parent` is `data.parent` or, for the importer's
pieces (which keep none), the source of the live `parent_of` link into it: a task's plan head. Schema 7's view took a task by its `task:/` id, so the
importer's plan tasks were in neither `node` nor `jtask`, and the editor's Work tab, `drgnx work status` and
`drgnx-work-nodes` showed none. Tests: `migrate15_lists_the_importers_tasks_as_nodes` (a populated schema-14 file) and
`a_failed_move_leaves_schema_14`.

## Schema 16: `entity_vec.model` is a fingerprint (Hrafn redesign, MP-17's identity part)

Until schema 16 the `model` of an `entity_vec` row was a label: a model id, or a server's name (`tei:tei`,
`ollama:<provider>:<model>`), which says nothing of the weights, the pooling or the prompt that made the vector. It is now
the model's fingerprint (`hrafn_embed::fingerprint::Fingerprint::hex()`, 64 lowercase hex characters), which
`urdr::graph::search::Embedder::model()` returns. `norn::migrate16` moves a schema-15 file to 16 in one `BEGIN
IMMEDIATE` transaction (a crash leaves 15): it deletes every row whose `model` is not 64 hex characters (a label, an
empty name, none), then sets `schema = 16`; rows keyed by a fingerprint stay as they are. The work graph embeds the
entities that lost their vector again, at its next round, with whichever embedder answers first. Entity vectors never use
the shared vector cache, vector packs or any remote vector source (design MP-17: work-graph text can include material near
the personal-notes deny-list); they are made by the embed role's chain and kept in this table only. A file of schema 16
is `Ready { 16 }` and one above it is read-only. Tests: `tests/entity_vec_fingerprint.rs`
(`migrate16_drops_label_rows_keeps_hex_rows`, through the real opening rule) and, in ratatoskr,
`search_prefer::entity_round_writes_fingerprint_hex`.

## Schema 17: the lifecycles' rows (work tracking w5)

`norn::migrate17` moves a schema-16 file to 17 in one `BEGIN IMMEDIATE` transaction (a crash leaves 16): each
lifecycle kind's state moves into its row's `status` and `data.state` (`norn::lifecycle`, the one store each kind
reads), written through urdr in one hub tx (`migrate17`), so the rows' history keeps the move. Rows in a form no
state reads move to the nearest state that says so: a `blocked` task, or a `waiting` one that names nothing, is
`open` (`data.blocked` goes: dependencies are `blocks` links); a merge queued before merges named their repository is
refused (manual), or landed with its sha; a lane's `current` becomes its state's `task`, a waiting one's wait its
`waits_for`; a flake's `owner`, `commit` and `greens` become its state's (a fixed flake's proof starts again); a
revoked grant was revoked by the user; a withdrawn card says it was withdrawn before cards kept a reason. A file of
schema 17 is `Ready { 17 }` and one above it is read-only. Tests: `migrate17::tests`.

## Schema 18: record mirrors are rows

`norn::migrate18` moves a schema-17 file to 18 in one `BEGIN IMMEDIATE` transaction (a crash leaves 17). It makes
`mirror` (one row per file the hub writes from its records: `path`, `head`, `kind`, `root`, the state's word in
`state` and its fields in `data`), `mirror_edit` (an edit's bytes, stored before anything is applied), `mirror_claim`
(an agent's open claim on a file) and `held_copy` (the personal-notes copies held for the user's answer). Every adopted
file (a `records-adopted:` key and pieces marked `records.view`) becomes a `clean` row, its render's digest, history
and piece stamps taken from its `records-rendered:` key; the pieces' mark becomes `data.records.mirror`; the three-way
merge's `data.records.conflict` flags go; the kv keys `records-adopted:`, `records-rendered:`, `records-base:` and
`records-view:` go. Nothing else holds a mirror's state (`docs/develop/records.md`). A file of schema 18 is
`Ready { 18 }`. Test: `migrate18::tests::an_adopted_file_becomes_a_clean_mirror_row_once`.

## Schema 19: the entity vectors' skips (`norn::migrate19`; Hrafn batch 5, F6)

An entity the personal-notes deny-list keeps from the provider was listed as stale by every round and counted as denied
for ever. `entity_vec_skip(n, model, ver, reason)` records it once: entity `n` at version `ver` is not sent to the
fingerprint `model` (`reason` is `denied`). `urdr::graph::search::vec_stale` passes over an entity whose skip row names
its current version, so an edited entity is looked at again; the row holds no text. Its one writer is the entity round
(`muninn::embed::fill_chain`, through `urdr::graph::search::vec_skip`); an entity gone between the round's two reads is
neither sent nor counted. `norn::migrate19` moves a schema-18 file to 19, making the table in one `BEGIN IMMEDIATE`
transaction (a crash leaves 18); a new file has it from `GRAPH_DDL` already (`create table if not exists`). A file of
schema 19 is `Ready { 19 }` and one above it is read-only. Tests:
`search_prefer::f6_a_denied_entity_is_recorded_and_not_listed_again`, and the opening rule's rows against
`norn::store::SCHEMA`.

An entity round is bounded: it gives at most `muninn::embed::ROUND_MAX` entities a vector, and the next round (after
the next quiet minute) goes on with the rest, so a large backlog (an import, a new model) never drives the engine flat
out for hours. A batch whose vectors are stored for none of its entities (each entity changed while the provider
answered) is passed over for the rest of its round, so a round never sends the same text again and again. Tests:
`embed::tests::a_round_is_bounded_and_the_next_one_goes_on` and
`embed::tests::a_batch_that_stores_nothing_is_not_sent_again_in_its_round`.

Births (`docs/develop/records.md`, "Births") change no table: a store from before them may hold task rows the
lifecycle cannot read (an import's bare `waiting`), refused as `Corrupt`. There is no migration before launch: such a
store is deleted, recreated and re-imported from the docs.

## Parsed entities (Task 15a)

The tracker scan reads plans, specs, ledgers and git; what it finds reaches the graph through two front methods
(`norn/src/parsed.rs`, `stjorn/src/graph.rs`; class `user`, hub.md's table). Each is one request of the
graph writer, with the deny-list in force when the writer runs it: the list is read inside the writer's closure,
after the git resolution, so a revoke or deny entry applied meanwhile (whose `apply` the writer runs first, or
after) is never undone by a write that checked the older list.

**`graph/put-parsed`** `{root?, sources?, gone?, updates?, collected?}` → `{changed, retired, refused}`:

- **Not a plan or a task:** a plan file's head and tasks are the records importer's (`records import`, their one
  maker; `docs/develop/records.md`, "Births"): an entity or update of kind `plan` or `task` is refused, naming
  `records import`.
- **A source is typed:** `{kind: "file"|"spec"|"commit"|"branch", path?}`. Its entities are stored with origin
  `parsed` and the source text schema 6 used (the path, `spec PATH`, `commit`, `branch`), so migrated rows and new
  ones are one set. A `file` or `spec` source is whole: an entity or `parsed` link of it that is not sent again is
  retired. `commit` and `branch` sources only add.
- **Door 1 (§5.6):** every path a source carries is checked against the deny-list: the source's path, each
  entity's id (`check_record`), `data.path`, `data.repo`, `data.worktree`, `data.parent` and both ends of every link.
  One denied path refuses the whole source with `personal notes are never stored`, a text that names no path, and
  nothing of it is written. A source whose shape is wrong (a kind the source kind cannot hold, an id or `data.path`
  that is not the source's path, a link kind `kinds::LINKS` refuses) is refused the same way with its reason; the
  other sources of the request are stored.
- **Unchanged is untouched:** an entity whose kind, title, status and data are what is stored gets no new version
  (the same scan twice writes nothing). One that changed gets one version; a retired one sent again comes back
  (`entity::unretire`). `data.parent` becomes a `parent_of` link; `on-branch` becomes `on_branch`; `ledger-of`
  becomes `relates` `{"was": "ledger-of"}`.
- **`updates`** are derived statuses: `{id, status?, data_patch?}`, status `open` or `done`, a patch of the scan's
  flags only (`gone`, `stale`, `range-stale`, `merged`, `branch`, `worktree`, `repo`). An update of an entity sent
  in the same request is folded into it; any other must name a live `parsed` entity. Other fields are refused.
- **`gone`** retires a source's entities and links and forgets its file time (a gone file also its `spec` source).
- **Cleanups**: commits no live link reaches are retired, and so is a spec no live plan
  `derives` from (unless it sits under a `specs` folder). Entities sent in the request are exempt: a plan, its spec
  and its ledger's commits go in one request.
- **`collected`** keys (`job <id>`) are set to `collected` in `meta`.
- **File times** go to `parsed_file` (the `file` view). **Projects** of new entities are resolved (git) before the
  write, on a blocking thread, and registered in it. The tx is `scan:<root>`, class `system`, tool `scan`.

**`graph/record`** `{task, repo, commits: [{sha, date, subject, seq?}], collected?}` → `{ids}` records a job's
commits against its task (§9 step 3): each a `commit:<sha>` entity and an `implements` link (origin `recorded`). The
tx is the caller's, keyed by `collected`: the same record again answers the first answer and writes nothing; a key
already collected by a put writes nothing either. A denied repository or task is refused with the door-1 text.

## The store's methods (Task 15b)

Every other `graph/*` method and `tasks/*` are the front's, class `user` only (hub.md's table;
`stjorn/src/graph.rs`). Writes go through the front's writer as the user's tx (`actor user`, class `user`,
tool the method's name); another class is `not-allowed` at the registry, and `graph/grants` refuses one again itself.

- **Reads:** `graph/entity {id, as_of?, include?: [links|notes|history]}` → `{entity, by: {created, updated},
  links?, notes?, history?}`; `graph/neighbors` and `graph/path` (`max_depth` 1 to 6, default 3; kinds
  required past 3) walk with the walk budgets and answer `truncated` and `hidden`; `graph/history {id, since?}` →
  `{versions}`. The user's scope is everything.
- **`graph/sql {sql, params?, deadline_ms?, rows?}`** → `{columns, rows, truncated}`: one read-only `SELECT` through
  `sqlro` (defaults 2000 ms, 1000 rows); a write, `ATTACH`, a `PRAGMA`, a second statement or a recursive CTE is
  `invalid-params` at `sql`, a run past the deadline at `deadline_ms`.
- **`graph/revert {tx} | {entity, ver}, cascade?`** → `{reverted?: {entities, links}, blocked?, listed?}`: a tx is put
  back by new versions, or blocked (nothing written) by the later txs named; an entity goes back to a version as a
  new one. A later link of the same kind to the same end blocks too (a move moved again), and so does a later link
  that the link to add again would close into a circle (`blocks`, `parent_of`). Neither way makes a task `claimed`
  or `running` again for somebody else, because no lease comes back: that is refused. `cascade` only lists. A reverted grant changes scopes at once. **`graph/proposed {accept | reject: [tx]}`**
  settles proposed txs the same way (`hist::settle_proposed`). Both are the user's (as scrub, compact, excise,
  grants and import are).
- **`graph/excise {target: tx | id, fields?, reason, transcripts?}`** → the excise report, the
  scrub's (`wal_truncated`, `blocked_by`), and the copies outside `work.db` that hold an excised value:
  `backups_holding`, `exports_holding`, `older_holding` and `transcripts_holding` (or `transcripts_redacted`:
  the hub's `sessions/*.jsonl`, rewritten in place with `transcripts`). The excise deletes no copy: it keeps
  `backups_holding` and `older_holding` in `held_copy`, and `graph/privacy {delete_copies}` deletes the backups that
  the user names, each one with its mark of `backups_listed`. `drgnx graph excise --rotate-backups` prints each one,
  asks, then sends them. It names the files that stay, also when a later request of the same command fails. Exports
  are listed, not made again and not deleted.
- **`graph/grants {list: {who?, active?, effective_for?}} | {grant: {who, what, access, expires?, names?, ops?}} |
  {edit: {id, ops?, expires?, clear_expires?}} | {revoke: id}`**: `who` is
  `project:ID` (or a slug), `profile:NAME`, `session:SID`, or for `task-write` and `edit-records` `agent:ID`,
  `kind:KIND`, `any-outside`;
  `what` is `project:ID`, `*`, `task:ID` or `plan:ID`; access `read`, `edit-user-tasks`, `options`, `edit-records` or
  `task-write` (with `ops`). `effective_for` an actor id lists the active grants that apply to it. Only the user's connection makes or revokes one (an agent's or the backend's is
  `not-allowed`, the registry's class check aside); the store's grant guard refuses any other tx too.
- **`graph/settings {get} | {set: {only_user_closes, project?}}`** → `{only_user_closes}`: the hub setting
  `work.only-user-closes` (no `meta` row any more): set at the `user` level, or with `project` (a folder) in that
  project's project-local settings file. norn asks the hub's settings, by the task's project folder, before the write
  that may close a task (`Coord::closes_for_task`, with the hub's `CloseSource`): the answer is a value in the writer's
  transaction, which reads no file there. The method is the user's connection only; the old
  `setting:` key guard is gone. **`graph/privacy {reload}`** applies a change of the
  personal-notes opt-ins and deny entries at once (`norn::privacy`, "The opt-in" above); the hub's tick also checks
  both files.
- **Copies:** `graph/export {project?, out?, since?, history?, …}` (default `<data>/export/`), `graph/import {dir,
  …}` (never a `grant`: grants are made only through `graph/grants`), `graph/backup` (a dated
  `backup/work-YYYYMMDD.db`, rotated), `graph/compact {dry_run?}` and `graph/scrub` (Task 17: "The nightly copy and
  compaction"). `drgnx graph …` (`drgnx graph …`) is a client of these methods (`graph_cli.rs`); the doctor's
  `store` section is `drgnx doctor --json`'s: the schema, a failed move, the WAL (a warning above 64 MiB), the last
  backup's age (above 48 h) and check, the opt-in file's warnings and count, and the pre-migration copies. It does not
  open the live file: the full-text and integrity checks run on each copy before it is kept.
- **Tasks for the editor:** `tasks/ready {labels?, limit?, project?}` and `tasks/find {query?, status?, assignee?,
  labels?, type?, project?, limit?, cursor?}` → `{tasks: [{id, title, status, priority, assignee, labels, project, ver, lease}],
  next?, remaining?}` (50 at a time, `limit` up to 200; `next` is the `cursor` of the next page); `tasks/write {op, …}` runs one tracker op as the user (`create` needs `project` or
  `cwd`; `tools {id, tracker?}` sets a task's tracker tools; `create` and `update` take `type`; `move {moves}` and
  `set {items}` act on 1 to 500 tasks) and answers `{id, title, ver, lease?, parts?, tx}`, `{moved, tx}`,
  `{set, tx}` or the op's `{conflict}`, `{set_conflict}`, `{lease_lost}` or `{proposed, tx}`.
- **The outline** (`tasks/outline {project, ids?, closed_since?, all?, cursor?}`, the user's; `norn::read::outline`):
  the specs, plans and tasks of a project as one tree. By default the open tasks, their parents and what was done in
  the last 7 days (`closed_since`, in seconds, names another time); `all` gives every task. A row is `{id, kind,
  parent, title, type, state, can_claim, parts, waits_for, priority, labels, holder {kind, id, name}, ver,
  below {done, all, aside}, steps?, from_file}`, with no text and no acceptance. A holder's kind is `user`, `agent`
  or `outside-agent`. The answer also has the store's `version` and the project's `types` with their numbers; a page
  is 2,000 rows at most and stays under the reply budget (`next`). Sums and `can_claim` are calculated at each read
  and never stored. `below` counts the tasks under a row that have no part; dropped and superseded ones do not
  count, parked ones are `aside`. `can_claim` is what `claim` accepts: ready, and no task of a job or of a file.
  - `ids` (at most 256) takes the names that the bus gives for a change (`task:`, `plan:`, `spec:`, `merge:`,
    `row:link:N`; others give nothing) and answers only what they touched: each named one, the tasks that it blocks,
    a merge's tasks, both ends of a `parent_of`, `blocks` or `derives` link, and all above these. What is not in the
    outline (any more) is in `gone`. `whole: true` says that one answer does not hold it: read the outline whole.
  - A circle of parents in the store is cut at one link for the sums; each row still names its parent.

**Cards the store settles** (`cards/settle`): an `access` card's choices are `session`, `project`, `profile` (a read
grant of the target project for the requesting session, its project or its profile, made in the settle's tx; a
`session` grant expires a day after the settle, since the session's end is not known then and a session id is never
used again, while the other two last until revoked) and `refuse`; `resolved` is `refuse`; the requester gets a message either way. A `close` card's are `accept` (the task
done as the user, its lease cleared, if it is still at the card's version: else the conflict, and the card stays
open) and `reject` (`resolved` too: nothing changes, the proposing agent gets a notice). Any other choice is
`invalid-params`. Other card kinds settle as before.

**Sessions' tool sets:** `mcp/session` takes `profile?` and `tools?: {tracker}` (runtime.db `msession.profile` and
`msession.tools`, migration 4). The session socket serves `verk::tools_for` of: the task's
`data.tracker_tools` if set, else the profile's `tools.tracker`, else on (21 tools; 16 without the tracker tools).
The list is fixed when the socket opens, and again when a session comes back after a restart.

`status.store` adds `batches` and `replays` (the writer's counters) and `readers` (read connections in use).
