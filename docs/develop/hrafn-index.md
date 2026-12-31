# Hrafn's exact index and snapshot

How an exact search (`text`, `regex`, `name`, `pattern`) finds its files, and how a save reaches the next query. The
user-facing side is in [Search](../guide/search.md). The code is `crates/hub/hrafn` (`ngram/`, `snapshot.rs`,
`snapshot/ngram.rs`, `published.rs`, `reads.rs`, `exact.rs`, `save.rs`).

All of it runs in the process of the search, the service `index` of the hub ([hub.md](hub.md), "The hub and its search").
Only that process has the stores of the indexes open. What it needs from the hub (the settings, the deny list, the
projects, the texts that are not on disk) crosses the service's link as values. When the process ends, the hub starts
another one, which opens the projects of the hub's list again: what is in the stores is there, and what was only in memory
is made again.

## The root's state

A root's index has one state the user sees, typed on the wire (`runstav::methods::search::IndexState`, in
`search/status` and `search/list`, never a word to match):

| `kind` | Meaning | Extra fields |
|---|---|---|
| `idle` | nothing to do | none |
| `running` | tier 2 is filling vectors | none |
| `paused` | it waits | `why`: `user`, `battery`, `load`, `disk-floor`, `store-slow`, `deny-list`, `no-embedder`, `engine` or `failed`; `text`, the words for a person (no client reads meaning from it) |
| `stopped` | the user stopped it; the next change or `search/index` continues | none |

A change ends a stop only when the tier 1 pass that finds it began after the stop. A pass that was running when the
user stopped (the first build of a root, for one) does not: the stop is the user's latest word.

**Store pressure.** Each store thread judges its own disk (`urdr::pressure`): the time of its commits (smoothed), the
age and the depth of the background requests it takes, and its WAL's size. It publishes one typed state, `normal`,
`elevated` or `saturated`, with the reason and the time it last measured. The thread is the one writer; everyone else
reads its own state (`Handle::own_pressure`). Only events move the state: a commit, a background request taken, a
write's WAL size. No timer and no probe writes it, so an idle store keeps its last reading and `search/status` says how
old it is (`stores`: `store`, `state`, `why`, `seen_ago_s`). A commit counts with its time less what its bytes take on a
disk that is well (`Limits::disk_rate`, 32 MiB/s): a large step of the index is no slow disk by its size alone.

A state ends at another limit than it begins (`Limits`), so it does not come and go at one limit, and no time holds it.
Eight commits in a row under the state's level step it down. The WAL raises a state at 16 MiB of frames that no
checkpoint has copied back, and the checkpoint's report ends that state under 8 MiB.

**Disk pressure.** What producers wait on is the disk's state, not the store's (`urdr::disk`): a slow commit of one store
is a slow disk for every store on it. Each store tells its disk its level at each event (`Member::report`); the disk keeps
the highest level of its members, and a store that ends leaves. A `Disks` value maps a device id (`st_dev` of the store
file's folder) to its disk. The hub's caches make one for the state (`Caches::disks`) and open the code stores, the vector
caches and the histories on it; a store opened with no `Disks` is alone on a private one. A disk's state moves with the
event that moves the highest level, up and down: no timer is in it, and who waits goes on at the event that clears it.
`Handle::pressure` and `Handle::pressure_watch` give the disk's reading and watch (the watch sends when the pressure
moves); when the last store of a disk ends, the watch closes, and `urdr::pressure::calm` returns. The state is never
stored: a restart starts every disk `normal`. The limit: two btrfs subvolumes of one physical disk have two device ids,
so they are two disks. `status.disk_pressure` lists a disk that left `normal`, with the store whose level holds it; the
fact is `disk-pressure/<device>` on the bus.

Tier 2 holds while a disk of a store it writes to (the code store, a vector cache, the history) is `elevated`
(`store-slow`, with the reason and the store that gave it); it asks each disk once, however many of its stores are on
it (`project::pressure::by_disk`). A pass that runs when a cache's or the history's disk becomes `saturated` asks no
source for it (`Slot::saturated`) and goes back to the hold, so there is one place that waits. `index now` goes
through `elevated` and stops at `saturated`, like the disk floor. The hold ends when the disk's reading
moves, or when the reading that holds is older than `urdr::pressure::STALE` (60 s): an old reading is no evidence of the
disk now, so tier 2 goes on and its next write measures again. The code store writes a pass's batches on
the background lane (`hrafn::snapshot::lane_of`); a batch of metadata (the user's pause bit) is on the
interactive lane.

The type inside the search is `muninn::search::manage::RootState`; `From<&RootState>` for the wire's enum is the one mapping (an
exhaustive `match`). The user's pause or stop comes first, then what tier 2's one state says.

The state is a store on the bus, `hrafn-state/<project id>` (`docs/develop/bus.md`). Its truth is the memory of the search's process and
the user's bit in the store's `index_state` meta, so its owner is a `straumr::Volatile`, not the store's file: its
version counts the changes since that process started, and a new process is a new instance of the store. `Inner::announce` is the one place that publishes: `restate` calls it
after each input of the state is written (the user's bit, the sources, tier 2's pass), and it publishes one change, with
the delta kind `state` naming the root, only when the root's state differs from the one last published. A subscriber
reads `search/status` for the rest.

## The index

A sparse n-gram index over blobs: each blob (a git blob id) is indexed once, whatever paths hold it. Four tables, all
written by the one writer (`CodeStore::apply`, `snapshot/ngram.rs`) in the transaction that writes the files' rows:

- `ngram_seg`: a segment, `live`, `building` (a merge's, read by no query) or `dropped` (merged away, its rows deleted
  in later chunks). A write with 64 new blobs or more (a batch of a pass) is one segment.
- `ngram_fresh`: a write with fewer new blobs (a save) keeps each as one row with all its grams, and no posting row, so
  a save writes a few rows whatever its count of grams. A plan takes each fresh blob as a candidate, so it is read and
  checked. When 64 are there, the merger drops those that no file names and, with 48 or more left, writes up to 96 of
  them as one segment.
- `ngram_blob`: each indexed blob and its id (autoincrement, so an id is never reused).
- `ngram_post`: per gram and segment, the count `n` and the delta-encoded blob ids. Blobs that hold a code point a
  case-insensitive match may reach through another byte are the gram `-1` (`wild`), a list like any other.

`meta` `ngram_total` is the writer's count of indexed blobs, so a plan reads it and never counts.

The index only narrows. The scan verifies every candidate, so an answer is the one a search of every file gives, and a
property test (`tests/saves.rs`) checks that after any run of saves, deletes, passes, merges, folds and restarts.

## The plan

`ngram/seg.rs::plan` reads as little as it can, from the counts alone:

1. each gram of the need is counted from the posting rows' `n` (no list decoded);
2. a gram held by more than `DROP_SHARE` (50) percent of the blobs is not read (`plan::order`);
3. the rest are read rarest first, as sorted `u32` arrays, and intersected (merge for similar sizes, galloping when one
   list is over 32 times the other, `ngram/sets.rs`);
4. reading stops once the running set is at most `STOP_AT` (64) blobs or the next list is over `GALLOP` (32) times the
   running set (`plan::keep_reading`);
5. a result over `SCAN_SHARE` (30) percent of the blobs is no narrowing: the answer is a scan.

Each constant is a planner choice, never correctness. The result is a list of blob ids; an entry of the snapshot carries
its blob's id (`Entry::nid`), so the scan maps candidates to files with no lookup by name.

## The published snapshot

The base view's files are a value (`published.rs`): a **base** (a `Vec` sorted by path, the blob ids' table to ordinals,
the bits of each name's visibility, built once) under a small **delta** of the paths written since. The one writer
derives the next value from the batch's own changes in the same store-thread job that commits them and publishes it
after the commit (`CodeStore::apply` → `urdr::Handle::write_then`). It keeps the current value and the one before it. The
rows of `file` are never read to make a snapshot of the base view, except once at open.

A **fold** turns the delta into a new base off the store thread (`fold_begin`), and one command swaps it in
(`fold_swap`), keeping the delta rows written after the fold's epoch. It changes the representation, not the content, so
no epoch moves. A worktree's snapshot is read from its rows and kept by its epoch.

`hrafn::maintain` folds when due and runs the merge a step at a time; the owner calls it after a pass, after saves and
after a worktree's overlay job, never inside a pass's last batch and never inside the job (see "Merges").

**The structural answers close their gap at read time.** A saved file has its row at once (its text is searched at once)
and its symbols and references come with the next pass: its row is *owed* (`file.owed`). `outline`, `symbols` and
`code op=usages` read the index alone, so an owed file would be missing from them, or show the lines of the version before
the save. `hrafn::live::read` takes the owed files of the view, reads their bytes under the view's root (pinned, bounded
by the index's file size limit; a path the hub's deny-list refuses is never read and never named) and parses them with
the index's own parser. `symbols::outline_in`, `symbols::find_in` and `map::usages_in` then answer from the rows of every
file that is not owed and from those parses for the ones that are (an owed file's definitions at the lines of its bytes
now; its uses; its own definition not counted as a use). The work of one answer is bounded: at most `OWED_MAX` (32)
files and `OWED_BUDGET` (150 ms on `stund`'s clock). A file past the bound is *unread*: its stored rows are out of the
answer, and the answer's `owed` lag names it (an owed file that was read is no lag). A worktree view owes its own rows,
read under the worktree's root. `Project::live_of` is the hub's one door (it holds the deny-list); the map and the
text searches are not closed this way (the map is the index's ranking; text is searched in the newer bytes already).

**The deny-list and an open project.** The hub has one deny-list, `norn::deny::SharedDeny`, and each question gets it by a
look at the user's files ([store.md](store.md), "The look at the files"). The search's process has a copy that only the
hub's lines write (`index/deny`): the first one comes before any question, and each change after it. For each question the
process asks its hub for a look (`index/deny-look`), because the user can have saved the file since the last line. The
search has one door for its answers (`Hub::steady`). A question has one look, for all that it asks on its way. The look
runs at the same time as the first questions to the hub, so it adds no way there and back over the link. The answer goes
out only when the list of the look was in force from the begin of the question to its end; else the question is asked
again, three times at most, then it is an error. `search/read` looks at the list after it has the text, because a read is
noted in the agent's ledger and must not run twice. A new method that shows a file goes through the door in
`search::methods::answer`.

A project holds the list that it was opened under. When the list in force differs about a path under its checkout, its
base or one of its worktrees (`DenyList::moved_under`), the project ends and opens again, in one turn of its slot, so
other questions wait. `Project::open` first takes out what the list names (`project/denied.rs`): the rows of the base and
of each worktree, the hunks of the history, then the vectors that no other holder has. A mark in the store
(`deny.forget-vectors`), set in the same transaction as the rows, lets an open that was cut end the work the next time.

The index of a project whose root the list refuses is deleted (`Hub::delete_refused`), at each change of the list and at the
start of the search's process. The folder of an index can be another checkout than the root of its project, so the hub is asked which project
it is of. When it cannot say (`muninn::host::Unknown`), the index stays, the log says so, and the next change of the list or
the next start tries again: nothing is deleted on a guess. An index that stays answers nothing, because each question asks
for the project first and a refused root does not open. In the same way, a project does not open while the hub cannot say
whether `search.base` names a checkout of it; the question is an error, and the next one asks again.

While the user's deny file has a problem, `Looked::search` is an error, so the door answers nothing and no project
opens. The task that follows the list ends each open project, keeps their roots in memory, and opens them again when the
file is right. A pass that still runs before that end holds to the last list that had no problem
(`After::last_whole`). A look that gave no answer refuses the question and ends no project. A file that is gone is a problem
too when the list before it had entries or a problem (`SharedDeny::put`): an editor that removes the file and writes it new
gives a moment with no file, and the hub can look in that moment. There is no wait for the new file: its write is an event,
and it ends the stop.

**The user's bypass of a problem** (`search/bypass-deny`). A problem has a mark: a hash of the file's bytes, or of what the
system said when it could not be read, and of the reason. `SharedDeny::bypass(mark)` holds for that problem only, so the user
bypasses what they saw, and a change of the file ends it. The bypass is in the shared value, never in a store: a hub that
starts again starts without it. Its list (`DenyList::bypassed`) is the good entries, or the last list that had no problem
when no entry can be read, or else the built-in entries, and never an opt-in. It is another list than the correct one, so
its end opens again each project that it touched, and that open takes out what the correct list names. In that time tier 2
and a question's fresh step give no text to a model (`Wait::DenyList`, also for `index now`), and an export is refused,
because neither can be taken back. The door puts the notice into each answer that shows files (`Told`).

**A store under pressure and the answer.** Tier 1 never pauses for the pressure of its disk: an answer is exact or says
that it lags. When the code store's reading is `saturated` (fresh) and tier 1 is behind (files owed, or a git or base
pass that waits), the answer's lag carries `store-busy` (`LagWhy::StoreBusy`) with the owed files. The pressure of each
store file also goes out on the change bus as `store-pressure/<folder>/<file>`; see [bus.md](bus.md).

**Grammars and the answer.** A hub whose built-in packs are not built (`drgnx packs sync --builtin`) reads their
files as text, so `symbols`, `outline`, `map` and `usages` find no definitions in them. Such an answer is never `exact`:
its lag carries `no-grammar` (`LagWhy::NoGrammar`) and names each pack whose grammar is missing and that the view has files
of; an outline names only the language of its file. A grammar that no file needs is no lag.

**An answer that found nothing** says "no results", "no definitions" or "no usages" only when the index can know it. With a
grammar missing or rows that are not complete, its first line is "not known: " and why (`runstav::methods::search::not_known`,
the one owner of these words). A `read` of a symbol that is not found says the same.

**Can the index answer?** `muninn::index::Index::can_answer` says whether a question would have a complete answer now, with
the same words when not. It is for a caller that sends an agent here in place of the files, before each tool call, so it
reads the state alone (`project/standing.rs`): the rows that are held (`hrafn::held`), the passes' state and the record of
the checkout. It lists nothing and waits for no pass. A user's pause is no reason for a "no": it holds the
vectors, and the rows go on. One thing it starts, after a "no": a project that has an index and is not open, and a worktree
that is not open, are opened in the background (a worktree with its first rows, or the check of the rows of an earlier run).
Who gets a "no" goes to the files, so no question would ever come and open them; the same question then has a "yes" later. A
repository without an index and an index that the user stopped stay closed ([hub.md](hub.md), "Open projects").

**The main checkout in place of a worktree.** While a worktree has no rows of its own, the main checkout answers. Every
tool's text then begins with a line `CAUTION: this is the main checkout's text, not your worktree's`, the view line says `in
place of worktree KEY`, and no line carries a handle: a change through one would go by lines that the answer does not show.
`read` is not concerned: it reads the worktree's own file.

**The editor's unsaved text and the answer.** A query asks the host for the texts that the editor holds and has not saved
(`muninn::host::Host::unsaved_texts`; see [hub.md](hub.md), "Texts that are not on disk"). A read that fails, or that does
not end in a second (`EDITOR_WAIT`), never fails the query. The texts are always the ones of the checkout that is asked about
(`ViewOf::checkout`), and so is a session's overlay: while the index of a worktree is made, the main checkout's files answer
for it, but never the unsaved text of the main checkout. After a failed read, the saved text answers, and the lag `editor-unread`
(`LagWhy::EditorUnread`) says so. The answer does not repeat the error, because the error names a file, which the deny-list
can keep out; the hub's log has it. An editor's journal that cannot be read and that names no file cannot be shown:
`view.unplaced` is the number of them. It is no lag, because nothing removes such a journal, and each answer of
that checkout would else never be exact again.

## The read lane and one version per query

A planned read (`CodeStore::snapshot_planned`) runs on the store's read lane (`reads.rs`, `urdr::Handle::read_tx`: a
reader thread's read-only connection). It needs the store thread for nothing, so a long write does not
hold a query. Every other read of a question is on the readers too. A store has three (`READERS`), because each has a page
cache of its own: the reads of the index's own work (a pass, a worktree's job, what has no vector yet) take one place among
them and no more (`CodeStore::work`), so two are always left for questions. Inside one transaction of that connection it reads the epoch `e`, takes the published snapshot of epoch
`e` (the current one or the previous one; a commit not published yet is waited for while a write is in flight, an
event, no poll), and plans against the index of that transaction. A merge drops only blobs no file names, and a
transaction of epoch `e` sees no later commit, so every blob `e`'s snapshot names is in the index it reads (P4). When both
kept values are newer than `e`, the read begins again.

## The scan

`exact.rs` reads the candidates in path order with up to eight threads: each worker takes a run of 16 files from one
cursor and finishes it, so the runs taken are a prefix of the files; once more hits than the limit are found no new run
is taken, and the first `limit` hits of the prefix are the answer. A first hit reads the files it needs and what the
workers had in flight, not the tree.

**Bytes by status.** A file's bytes count only when their git blob id is the snapshot's. A row whose file's status
(device, inode, size, mtime, ctime) is the status the row was written with, before and after the read, is trusted with no
hash. A status is kept only when it is clean by git's rule: the newest of mtime and ctime is at least two seconds older
than the write that recorded it (a later write in the same tick would leave the status as it was). `save::restamp` reads
the rows without a status once the window has passed and stamps the ones whose bytes still are the row's blob; a file that
differs is marked dirty.

## The save path

A watcher's `File` event of the main checkout becomes `save::saved`: the saver reads the file on the CPU (never in the
store thread), takes its blob id and grams, and sends `Change::Saved` (one small commit for 32 saves at most): the
row, its fresh row of the index, the dirty row and the **owed parse** in one transaction. The next query finds it with no
pass; the parse modes (names, keywords, meaning) do not have it yet and say so (`pending`). The next pass writes the
chunks, symbols and references and clears `owed`.

What the fast path cannot vouch for goes to the pass: a path git converts (`core.autocrlf`, a filter, `eol`, `ident`),
a file over 256 KiB or with over 16 Ki grams, a file the rules list unparsed, a path no row names that git does not list,
and a burst's overflow (256 saves). A change of `.gitattributes`, `.gitignore`, `.drgnx/search.toml`, `info/exclude` or git's own
config makes a pass over everything due, and the tree joins its watcher again (runtime.md, "The gate").

**A folder that goes away.** The kernel tells of a folder that moved by one event and names none of its files. The
watcher sends `FolderGone`, and the step that writes the events makes of it a change of each file that the rows have below
that folder, in the main checkout and in a worktree; each is read as it is now, so its row goes.

**A file that cannot be read.** Only an error that says that no regular file is there (nothing, a link, a FIFO, a folder) is a
deletion. Each other error (a permission, the disk) is a row of the table `unreadable` with its reason (`hrafn::Unread`),
and the file keeps the rows of its last read. A pass and a worktree's diff write this set for all that they listed, a save
for its one path; a later save outranks an older listing by the watcher's sequence, as for the file's row. The path is
neither dirty nor due. It goes out when it is read or gone. There are two limits. A rebuild (a new chunker or grammar) drops
the rows of such a file, because only its bytes can make new ones; the answers still name it. And a file that git does not
track, below a folder that cannot be opened, counts as gone: git does not name it.

**Taken means written.** The step that takes the watcher's events out of the project's queue and writes them to the
store (`Inner::take_events`) is one job of its own ordered owner: one step at a time, each to its end, also when its
caller stops waiting (a query's gate at its limit). A query that comes meanwhile waits for the step within the gate's
wait, and past it the answer's lag says `base-pass`; it never reads the store without a save that another caller took.
A step that fails keeps what it took in memory (past the queue's cap, as one overflow), and the next event or query writes
it first, or the driver after 30 s; until then each answer lags. After a restart the pass that each open makes due finds
those files.

**The end of a pass is told.** The batches of a pass or of a step publish before the records say that they are in
(`Tracks::listed`, `Tracks::took`), so a question in between names `base-pass` although no batch is left to come. After
the records, one change with no file (`CodeStore::tell`) goes out on `hrafn/<id>` when an answer named that lag
(`Inner::settle`). A pass that fails is told the same way, once for a run of failures.

**Order.** The watcher's sequence is the save's `seq`, kept in the row (`file.seq`). A save no newer than the row's is
refused, and a pass carries the sequence its listing began at (`Pass::mark`, `Change::Guard`): a row whose save is
newer is left as the save wrote it. A row whose parse is owed keeps its dirty row until the pass writes it.

**A pass takes away only what it can have seen.** Each mark (a dirty row, or a pass over everything that is due) has an
edit stamp from one count in the store that only grows (`tier1_stamp`). A pass reads the count before its listing begins
(`state::ticket`) and at its end removes the marks up to that ticket. A mark that came during the listing or the writes
stays for the next pass, also when it is due for everything. No clock takes part in the order.

## Merges

Size-tiered, in steps (`ngram::merge::step`), each one transaction: `begin` picks eight segments of one tier and makes a
`building` segment; each chunk copies the next grams of the inputs, leaving out the ids of blobs no file names (and
deleting those blobs' rows in the same transaction, so a blob that comes back is indexed afresh under a new id); the swap
makes it `live` and the inputs `dropped`; later chunks delete the dropped rows. A step that copies or deletes ends after
2 MiB, counted in pages, because each posting row is a page of the log: so no step holds the store's writer for long, and
the log stays below its limit. No epoch moves. A `building` segment a
kill left is deleted at open.

The fresh blobs become a segment by the same steps: their `building` segment has no inputs.

**Who runs the merge.** Every write adds to the index: a pass, a save, and each job of a worktree's overlay (seed, re-diff,
re-check). So the owner runs `hrafn::maintain` as an effect after each of these commits. For an overlay job
(`Project::start`) it runs in the job's task after the tree's job count fell to zero and the gate was told, not inside
the job: a query's gate (`tree_gate`, `wait_idle`) waits for that count only, so a merge never makes an answer wait or
lag in `Checking`. Without this, a project whose main checkout stays detached (no saves, few passes) kept one segment
per overlay write, and every plan and write cost more with each.

**Why a merge keeps the answers.** A plan reads the live segments, the posting rows and the blob total in one read
transaction, so it sees a merge either before or after its swap, never in between; a `building` segment is read by no
query. Each step is one command of the one writer, so a save or an overlay write waits for one step at most, never the
whole merge; several `maintain` loops at once are safe, since each step reads the state in its own transaction (one
`building` segment at a time). A chunk deletes the `ngram_blob` row of a blob that no `file` row of any view names. A
blob that comes back later (a worktree writes the same content again, or the base reverts) is indexed afresh under a new
id and a new segment, or, when the write brings no grams, read as a blob the index does not hold; either way a search
finds it (`tests/overlay.rs`, the merge tests at its end; `tests/merges.rs` for the base).

## A project's end and its one handle

A project's store file has one thread and one handle in the process while it is open.
- The state's `Caches` owns a `hrafn::CodeStores` and `Caches::open_store` is the opener the project and the manager use:
  while a store of the file is open, a second open gets that store. A closed store is never handed out again. (The packs'
  sweep opens and shuts down its own short-lived store for the key report; it never ends a project's.)
- `Project::close` is the one place that ends a project (a reinstall's reopen, `search/delete`, a replaced base). It ends
  tier 2, the trees' work and the project's own tasks and waits for them (each ends after the step it is in), then ends the
  store's thread (`CodeStore::closer`) on the blocking pool and waits for it.
  When it returns, the file is free, whoever still holds a clone of the project or of its store: every call on such a
  clone answers `Closed`, and the project opened next has the only connection. A second call finds nothing to do.
- `Store::drop` does not join (a drop on an async worker must not block); only `Closer::close` joins.

A start that finds a store file held by another connection gets `urdr::Error::Busy`, which names the store and the wait.
It is not tried again: the hub lock lets one hub run, the hub waits for the end of the search's process before it starts
the next one, and the locks of an ended process are gone, so the start ends with that error.
