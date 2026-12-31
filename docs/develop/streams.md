# Streams: the event record (`skra`)

`skra` is the record of every edit: the event format, the framing, the append-only segment log, the editor's
per-document journal, checkpoints and the open path. It depends on no SQLite and no hub crate, so the UI side may use
it. (The streams service itself, `spor`, builds on it; its merge engine is the last section.)

## Format

Format 1. A record is a payload in a frame.

**Frame:** `len: u32 LE | crc32(payload): u32 LE | payload | len: u32 LE`. The trailing length lets a reader walk a
log backwards. A frame that is cut short, whose two lengths differ or whose CRC fails ends the log: it is a torn tail.

**Payload:** a varint format version (`FORMAT_VERSION = 1`), a kind byte (`1` event, `2` snapshot, `3` seal, `4` saved, `5` applied event, `6` saving, `7` end), a flags
byte (bit 0: redacted), then the fields. Integers are LEB128 varints; strings and paths are a varint byte length and
the bytes. A payload of another version is `Kind::Invalid`: there is never a second reader.

**Event:** `id` (a 16-byte writer and a varint seq), the task (none, or the id), `time_ms`, the parents (a tag: same
writer as the event, or another writer and its 16 bytes; then the seq), and the op:

| Tag | Op | Fields |
|---|---|---|
| 1 | `Insert` | doc, char pos, text |
| 2 | `Delete` | doc, char pos, char len, the deleted text (for undo) |
| 3 | `Rename` | from, to |
| 4 | `Create` | doc, path, bytes flag |
| 5 | `Remove` | doc |
| 6 | `Redact` | target event |
| 7 | `Conflict` | doc, base version, the two sides' events, the line range |
| 8 | `Resolve` | the conflict, the events kept |

An event with no task goes to the trunk. A conflict is data in the log, kept until a `Resolve`.

**Snapshot:** the version and the documents' text at it (checkpoints). **Seal:** the hub's Ed25519 signature over a run
of events.

**Redaction:** text fields carry their char count first. `redact_payload` zeroes the text bytes in place and sets the
flag, so the frame keeps its length and the CRC is the only thing to rewrite; a redacted text decodes as that many
U+FFFD chars.

`decode` never panics: bytes that are no record are `Kind::Invalid`.

## The segment log and the journal

A `Segment` is one file of framed records, opened by `eitri::open_append` (a link at its path is refused). `append`
returns the record's offset at once. The frame goes to the process's one syncer thread (`skra-syncer`), which writes
and `fdatasync`s when `BATCH` (256) records are waiting or `BATCH_WAIT` (4 ms) after the first. It blocks on its queue
when idle: no idle wakeups. A crash loses at most the last batch. `Segment::open` cuts a torn tail. `sync` waits until
everything queued is on disk (shutdown, a save, tests; the editing path never calls it). A restore of a journal waits in
the same way (`skra::flush_queued`), so a document that was closed a moment ago is read with all that was typed.

The `Journal` is the editor's per-document journal: `<root>/<doc as 16 hex digits>/NNNN.seg`. **The editor is its one
writer**: it appends, rotates (at 8 MiB) and removes. The hub only reads it (`Journal::read_from`) and keeps the
position it took in its own store. The journal's records are `Event`, `Applied` (a remote event the buffer took),
`Saving` and `Saved` (the save intent with the file's SHA-256, and the save point; both hold each writer's next event
number) and `End`. `End` is the last record of a segment: a rotation queues it before the next segment is made, and
`Journal::open` ends the segment a crash left open. `read_from` moves past a segment only at its `End`; a segment with no
`End` is the live tail. `retire(taken)` works from the journal's newest `Saved` record: it keeps the segment that holds the
save point's event and every later one, removes only segments before both the hub's position and that save point, and never
the segment being written. With no save point it removes nothing. A reader that holds the file open and reads nothing never
slows the writer. The hub's position comes from its `streams/journal` answer.

**What a record says beside the text.** A step says how it was made (`Made`: one byte with a fixed number, and the name of
a command; a number that is not known is read as `Other`), the group of the steps that one command made in several files,
the line of its main change, and for each of its texts whether that is a secret (`StepEdit::secret`). `Base`, `Saving` and
`Whole` say the time and the git head (`Head`: the branch and the commit; none without git). A text that the disk brought is a
`Disk` record (kind 12): only the changed parts, the hash of the file that it brings, and no person as its maker. A restart
does not show it as not saved.

**Compaction and redaction** write their new segment files under a temporary name (`events.NNNN.seg.new`), commit the
store transaction (new seals, index, folded numbers), and only then rename and remove files. `Log::load` finishes a crash anywhere
in between: it keeps the new files if the committed seals check over their events, and removes them if not. A redaction
processes the target's own stream last, so a repeat of the call finishes what a crash left, and it refuses a text shorter
than 8 chars.

`streams/journal {root, paths}` is the editor's door to what it cannot know alone: the journals' folder, how far each
document of the project is taken and, for each
path asked, **its document**: the trunk's own document when a tool made the file (with the ids of its text events now, the
parents of the editor's next text event), else the editor's id `skra::doc_id_of(path)` (FNV-1a of the path bytes; `skjal` and
the hub share it) with no parents, so the editor's first event is a create. The conformance step `journal` types as the
editor does through this answer.

**One writer for each editor run.** The editor makes its writer itself, with no hub: 16 random bytes, sent as 32 hex
digits in text. It numbers from 0, with one counter for all files of the run, and a run that starts again makes a new
writer. The intake registers a writer that it does not know (kind `person`, machine `editor`, the name is the id in hex)
in the transaction of the first take that has a whole event of it; a damaged or empty journal makes no row. A journal that
names a writer of another kind (an agent, a tool, the hub) is not taken: it keeps its file and place, and one notice
tells the user. A run that only reads leaves nothing in the store.

**Two persons' agents are two writers.** The id of any other writer is a hash of five things: the person, the hub, the
kind, the name and the folder. Two persons can each have an agent with the same name in the same folder; with one id for
both, a hub that has the text of one refuses the text of the other. The caller of `Store::writer` gives the last three; the
store adds the person and the hub, so an agent cannot say whom it acts for. Both ids come from the public half of the key
that signs the hub's seals: a hub has one key for its whole life, and it belongs to one person. They stand in the registry
in `writers.machine`, behind the folder and the character U+001F, and `Store::writer_of` leaves them out. A row of an older
version has only the folder: it still says who wrote its events, and no new event gets its id.
**Intake skips what it cannot take, and says so.** A record that is whole but does not decode (`Journal::read_checked`)
is skipped with a typed reason (`BadWhy::Undecodable`). An event whose parent the stream lacks waits (the parent can come
later from another writer) while the other events are taken; the position stays before it, so the next pass reads it
again, and past the wait's bound (events for each document, and a time limit on `stund`'s wall clock; `Service::set_hold`)
it is skipped as `BadWhy::MissingParent`. No typed text leaves the hub with a skipped record: the row keeps the whole
event (`Clash`, `Unanchored`, `MissingParent`), or the payload of a record that does not decode. A row that an older
version wrote has the reason only. A skipped record is a row of the `quarantine` table (`streams.db` step 4:
journal folder, document, segment, offset, reason, time), written by the take that moves the position past it; the same
commit puts one notice for the document in the outbox (`quarantine:<folder>:<doc>`) and names the document in its change
on the bus. `Store::quarantined(root, doc)` reads the rows, and `Hooks::quarantined` is called once for each new row. A
position that is past the end of its segment, or inside a frame (a power cut cut the file), restarts that segment at 0, and
the store drops the events it has by id. A job that panics on the store's thread fails its own caller; the thread goes on.

**Files that the hub keeps no text of.** Before the intake takes anything of a journal, it asks what the file is
(`Hooks::private`, the same function as `files/private`, [hub.md](hub.md), "Private files"), anew at each pass.

- `denied` and `ignored`: it moves the position past the events and puts no event into a stream: the typing is in the
  editor's journal until the save, and then in the file. One quarantine row (`BadWhy::Private`) says why, with no text;
  it is no loss and raises no notice. A `journal_base` row with the same reason (`spor::WITHHELD`) stands for the text.
  The stream's text of the file is then never known (`Store::why_not_known`, the one place that decides it) until a
  version of the file stands after the row: a `Base` or a take of the disk, from a time when the file was normal. The
  row's `unsaved` says only if the file on the disk is the full truth. While it is, a take of the disk is that version
  (`Store::not_known_for_disk`). While it is not, the take is refused too, and a save brings the file's text in. Typing
  that stands on such a row has no version and stays out, and it sets `unsaved`. A file that becomes private later
  keeps what the stream had; nothing of it is removed. The store never prunes such a row while no version stands
  after it; of those rows it keeps the newest one only, so typing does not make them grow.
  After a change of `.gitignore` or of the deny list the stream's text does not come back by itself: open the file,
  save it, or let an agent's take of the disk bring it. Until then it is "not known", and a new branch from the history
  does not get the file: its stream gets a notice that names the file.
  While the disk has the full truth, a read of the stream's history says that drgnx keeps no history of the file, and
  `streams/text` of a trunk answers from the file on the disk, unless the file, or the file that its links lead to, is
  denied or secret. It keeps no copy.
  A walk over all the files of a stream (`Store::walk`, the one place) leaves such a file out and does not fail. To
  leave a file out is not to delete it or to empty it: a snapshot keeps the entry that the parent commit has, a
  restore and a take of a commit do not change the file, a worktree keeps the file that it has, its check takes
  nothing from it and does not put it back, and a materialise names it in `unknown`. The other walks write one log
  line.
- `not-known`, or nobody to ask: it takes nothing and does not move the position. A `journal_base` row
  (`spor::UNASKED`) makes the unsaved text "not known", with the reason. The next typing, save or agent claim
  asks again and drops the row, and so does a change of the deny list or a look at it that has an answer
  again. There is no timer. An answer from git that comes again gives no event, so a view that only reads does not ask.
  The row has segment `u32::MAX`, which no record has, so it never replaces the row of a record and it is the newest row
  while it stands. It is no place in the journal: the readers of a row's place look only below the position of the store
  (the `Base` that the events stand on) or at a record's own place, and the pass that has an answer drops the row before
  it does either.
The warning for a skipped record names the reason, the event and its length, never the text
(`BadWhy::without_text`): a log is a copy that nobody removes. The typing of agents' tools does not ask this yet.

**One event for each id.** The store drops an event that it has already, so a journal or a request can send it again. It
first compares the content. Another event under an id that the stream holds is an error that names the writer and the
number: nothing of that batch is taken. The intake of a journal does not stop at it: the event goes to the quarantine
(`BadWhy::Clash`, a row with its id and its text), and so does each later event of that journal that stands on it (it has
it as a parent, or has no parent: the new file did not land); the others are taken, the position moves on, and the
document's quarantine notice tells the user. The journal keeps the text too. A number of 2^53 or more, which JSON does not
hold exactly, is set aside as well. An event that the store redacted is the
same event as its original. Of an event that a compaction folded away only its number is left, so it cannot be
compared and counts as the same.

**Event numbers.** An id is `(writer, number)`, one in the whole store, because a merge takes events from one stream into
another. So a writer has one top for all streams (`writer_top`): the take that uses a number raises it in its own
transaction, and `Store::next_seq` reads it. A number that was given and not taken may stay unused; a number that was taken
never comes again. A compaction writes the runs of numbers that it folded (`seq_folded`: stream, writer, first, last), so
a number in a gap between them, which the writer used in another stream, is still taken. A stream also counts what the
streams above it have folded. Schema step 6 starts each writer that is there at 2^40, far above its used numbers, and
keeps an old floor as a run that is not exact.

**One writer per journal.** `Journal::open` holds `flock` on `<doc dir>/lock`: a second process that opens the same
journal gets `Conflict`.

**When the journal cannot be written** (`skra::Trouble`: the disk is full, or another error). The segment that failed is left
as it is, and it takes no more records. The next step or save tries to start a new segment, and no timer does. The first
record of the new segment is `Whole` (kind 11): the text of the document as it is now, so that a restart does not need the
records that were lost. Until then typing goes on in memory, a save writes the file as always, and `Document::trouble` says
that the text is not protected.

**What stays after a save.** The file has the text, so the journal needs its old segments no more. What it may keep depends
on the file (`Journal::settle`, `Keep`):

- `Text`, a normal file: the segments that the hub has not read stay, the segment that holds the event of the newest save
  point, the segment that is written, and typed text that was set aside. The text of a small file is written again at each
  save. That of a large one is not: up to 32 small segments stay then (`SAVES_WITH_NO_TEXT`), and the next save drops them.
- `Nothing`, a private file: the journal holds none of the file's text. The next segment names the file and the hash of
  its text (`Base`) and the event numbers. That goes to the disk first, then all older segments go, also those that the
  hub has not read. A crash between the two leaves more text, never less. The first step after it writes the text of the
  base again, on the journal's own thread, and the next save removes it. So the hub's stream has none of the typing in such
  a file that it did not read before the save. Typed text that was set aside stays: it is nowhere else.
- `NotKnown`: nothing is removed.

`Journal::forget_left` does the same for a journal that nobody has open. Each file that was edited once keeps one small
folder with its lock. Who knows which file is private is in [the documents](documents.md).

**When the user deletes a text everywhere,** the history takes the saved changes first, and then the journal has none of them:
`Journal::hand_over` when all is saved, `hand_over_older` after a new start with the text that is not saved, and
`hand_over_left` for a journal that nobody has open. A text that was set aside stays (`Aside::Stays`) unless the user selected
it. `Journal::remove_damaged` removes a journal that could not be read, as a whole.

**One place for a file.** The journal of a file is in one folder for each user, whichever project opened the file
(`runstav::paths::file_journals_in`). So two projects, or two programs, cannot have two journals of one file.

**Whose text a journal is.** Each journal names its file (`Journal::file_of`: the first `Base`, `Text` or `Whole` that has a
path). The hub takes a journal for an open project when the file is in that project's checkout and not in another
checkout below it (`laekr::streams::journals::is_of`). A journal that names no file is of no project, and nobody gets its
text. `Service::unsaved_texts` reads the same folder, so an agent's search and commit see what the editor has not saved. It
reads the journals only, never a stream: what it gives is the whole text that the editor shows (`skra::Unsaved::draft`).
It asks at each call what the files are (`Hooks::private`), after it has read the journals. A file that is denied, ignored
or not known gives no text, only its name and the reason.

**Kept texts.** A text that the user did not save and that left its window is a file of its own, `kept/<id>.text` beside the
journals (`skra::KeptText`): the file's path, the git head, why and when, how many lines are different, the text that it was
made on, and the text. It is on the disk before its document lets go of it. A list reads only the first frame of each file. A
text that is back in its document gets the ending `.back` and is in no list. Only the user deletes one, on the page that
deletes a text everywhere (`KeptText::with_text`, `KeptText::delete`; [history.md](history.md)).

A private file has no kept text: the editor asks `files/private` before it keeps one, and keeps one only for a `normal`
file ([text pane](text-pane.md), "The strip"). So the text that it was made on is that of a normal file. A text with a
secret inside (`stig::secret::content`, its own or the file's) is kept of no file.
## Checkpoints and the open path

Every `CHECKPOINT_EVERY` (128) events of a document a checkpoint is made: a snapshot record in the log (`Text`), or,
for a huge document that was saved, the saved file itself (`File`, with its modification time and length). The index
of checkpoints belongs to the stream store; the open path asks it through `IndexSource`. `open_document` reads the
checkpoint and replays at most 127 events after it. A `File` checkpoint whose file changed since the save opens as
`Kind::Conflict`: the git bridge ingests the change.

## The merge engine (`spor::egwalker`)

Two writers can edit one text at the same time, from different versions of it. The engine moves the ops of one version
to the positions they have in another. It is our own implementation of the Eg-walker (Gentle and Kleppmann, "Collaborative
Text Editing with Eg-walker", EuroSys 2025); no code of another engine is in it.

- **The graph** (`Graph`) holds, for each event, its id, its parents, and the op as a position and a length. It holds no
  text: the text of an insert, and the text a delete removed, are in the `skra` log. A version is a `Frontier` (the last
  local version, `Lv`, of each event of its frontier). An event of n chars covers n consecutive `Lv`s; a delete of n chars
  deletes n times at its position.
- **`transform(from, to, from_len)`** returns the ops of `to` that `from` lacks, at the positions they have in the text of
  `from`, which has `from_len` chars (the caller has the text). A history with no concurrency is returned as it is, with
  no state, and its positions are checked against a running length. Otherwise the merge starts at the most recent
  version that splits the events of both versions (not the common ancestor: that one is not always such a version), with
  the text there as one run. It applies the events both versions share, then those of `from` only, and gives no output;
  then it applies those of `to` only, and returns each op. To apply an event the merge moves its prepare version to the
  event's parents: it retreats the events the version has and the parents lack (newest first), and advances the other way
  (oldest first), over all ancestors. The events of one phase are applied down one branch at a time (among the events that
  are ready, the child of the one applied last goes first), so a history of two long branches leaves each branch once.
- **Placement.** Chars typed at one place at the same time are ordered by the paper's YjsMod rule: two concurrent words at
  one place never interleave. The tie-break is the 16-byte writer key, then the event's seq; never a local version or an
  interned index, which differ on each replica. The walk over the concurrent runs ends at the run that decides the place,
  so an insert does not read the rest of a long concurrent text.
- **The state** is a B+ tree of runs of chars (`spor/src/egwalker/tree.rs`), with a prepare flag and an effect flag on
  each, and an index from a char's id to its run. Each run has a fixed handle and each node a link to its parent, so a
  char's position comes from the path of its run to the root, and the order of two chars from the first node that holds
  both. Each node also sums the chars below it that the prepare version has, deleted ones too, so the first such run
  after a place is found without a walk. The state is a local value of one call: nothing is kept between merges except
  the graph, so nothing can be stale.
- **`locate(ids, at)`** says where chars are at a version: `At(pos)`, `Deleted(pos)` (where the char would stand) or
  `Absent`. Undo reads the log for the text and this for the positions.
- **Limits.** More than 2^32 - 2 char ops in one graph, a char deleted by 65,536 events at once, and a position beyond the
  text, are `villa` errors, not wraps or panics. The start text of a merge is a placeholder of 2^32 chars; the merge notes
  the largest char of it that an op names, and the real length (`from_len` less what the events of `from` changed) must
  be above it, so two replicas with different checkpoints refuse the same bad event. A `from_len` that leaves a real
  length of 2^32 chars or more, or that does not fit a merge from the start of time, is an error.
- **The lines that an edit changes** come from `spor::diff`, the one owner of the differences of two texts for the crates of
  the hub that know the streams. The library `similar` (2.7) gives a wrong place for an insertion that it moved over a
  deletion when it tidied the operations, and an edit made there lands in other lines than its own. `diff::placed` counts the
  places again from the lengths. Never read a place from `TextDiff::ops`, `grouped_ops` or `unified_diff` directly: take
  `line_ops`, `hunks` or `unified`. The order, the lengths and the counts of the library are right.

## A stream's life (`spor::Store`)

`spor::Store` is the one owner of the streams. A stream is a trunk or a fork of a task; its events are in segment files
(`events.NNNN.seg`), and `streams.db` holds the rest: the state, the seals, the causes, each writer's top number, the folded
numbers and the index of documents. `stream_state::transition` is the one writer of that state: one SQL transaction bumps the version, writes the
effects (the outbox) and keeps the request key. The change goes on the bus after the commit.

- **Trunk.** There is one trunk for each branch of each repository (`spor::RepoBranch`): the true path of the common git
  folder, read from the files with no git process, or of a folder with no git its own path, with the branch name. So two
  projects, or two clones, on `main` share nothing, and the worktrees of one repository do. A stream's paths are from the
  top of the checkout (`bru::Top`), not from the folder the editor opened or a session runs in: a path from such a folder
  is joined with the folder's prefix before it reaches a stream. A repository that is moved gets new trunks. A trunk made
  before the key existed has no repository: it stays in the store, no request finds it, and no write to a disk takes a text
  from it.
- **A session's claim.** Before a call that may write runs, the hub takes a tree of the session's folder (at the
  permission question and at `_drgnx/before_tool`; at most 2 s). The claim takes what a file held then as the disk's,
  unless the stream has a later event for it, so a change made outside before the call is not the session's. Editors'
  journals are read and `HEAD` is read first. A file whose journal cannot be read is left out of the claim, also when the
  call has other files: nobody knows which of its lines are the user's.
  A call that asked no permission is measured from the tree after an earlier step. That tree goes with the history's
  place from before its turn's prompt, never with a later one: a later place could cover a write that the tree lacks,
  and the claim would then write the old text back as the disk's and take the agent's write a second time, with no
  reason.
- **Unsure, for each file.** A file is the agent's alone where the edit tool's report is the whole change (the text
  that the stream had, with the report's old and new text put in, is the text on disk; no tree is necessary), or where
  the call named the file, the tree from before the call has it and the stream has not moved. A call names a file with an
  edit tool's path, a returned patch or a write through the hub; no name is taken from the text of a shell command. Every
  other file of the claim is marked `unsure`: keep mine and the revert of a hunk then ask, with both texts.
  Keep mine also asks where the stream's text is neither the text on disk nor the one of the agent's last step. A
  change on disk after that step, with the stream still at it, is the user's: it is merged, with no question.
- **Fork.** A fork copies nothing: its list is its parent's events that are in the past of the fork's base, then its own.
- **Take.** `stage` checks and seals a batch (Ed25519 over the SHA-256 of its encoded events); `commit` writes it. A batch
  never crosses a segment. The commit is the segment number and length in the stream's row; a restart cuts the files to it.
- **Reads.** One engine per stream and document follows the list and answers `text`, `paths` and `transform_pos`; it takes
  the events it lacks before it answers.
- **Merge.** `merge` joins a stream into another by its engine. A conflict is a line cluster of the base, ours and theirs
  (over `similar`); it is an `Op::Conflict` event of the hub writer until `resolve` keeps one side. Above
  `merge.coarse-above` bytes a file is judged by lines only (`MergeMode::Lines`); the report and the notice say so. A merge never leaves an event out without a word: it compares each event that both
  streams have, and two events under one id (streams that an older drgnx wrote) refuse the merge, as does an event that
  only an old floor covers. A stream is also not merged when a compaction folded an event of it, or of a stream above it, that the target
  does not have: the merge would leave it behind.
  Nothing changes on a refusal, and both texts stay readable.
- **The user's undo** (`streams/undo`) takes back the last change of any of the editor's writers in the stream's order,
  also of an earlier run or a second window; `undo_by` writes the inverse as a writer of kind `Hub` named `user`, which
  writes no text that the document did not have. The history shows it as the user.
- **Undo.** `undo_cause` and `undo_writer` write the inverse of a cause's or a writer's events: an insert is deleted, a
  delete is inserted again from the event's `text`, from the end of the text to its start.
- **Takes, hunks and reverts.** `takes` lists each batch with its first place in the list and its cause (`session`,
  `turn`, `step`, `decision`, `task`); `version_at(len)` is the version after the first `len` events, so `fork_at` makes a
  fork at any place and `char_authors` names the event of each char of a file. `undo_group` takes back the events it is
  given as new events of the writer it is given, with the caller's cause (marked `step: "undo"`, with the events it took
  back in `decision`); a take of those inverse events is the redo, and the later undo of the original events works
  again. `undo_preview` is the same dry: the text of each file now and after, and `overlap` when another writer's later
  change met the chars. `take_hunks(take)` gives the lines a take wrote or the text it deleted, whether they are in the
  file, and the takes that took them back.
- **A revert's state.** One row of `reverts` (schema step 3) for each "revert to a step": its card (`plan`), its state
  (`Planned`, `Running { step }`, `Done`, `Failed { reason }`) and the jobs whose returned patches it held (`held`, kept on
  the row, never applied). `revert_next` is the pure table of what each `RevertEvent` does; `Store::revert_event` is its
  one caller, through `StreamEvent::Revert` in `transition`. A restart finds the running reverts with
  `reverts_running` and goes on from `step`.
- **Compaction.** `compact_step` folds whole segments from the start of the log into a snapshot, at most a limit of events
  a step. It keeps every version to keep and the base of every fork, never folds an open conflict, and never splits what an
  event after the fold sees of a document. A fork that is
  open, or has an open fork below it, is refused: a merge reads the events of its list and does not find what was folded
  out of them.
- **Redaction.** `redact` zeroes the text of one event in every event record that holds it (the later deletes' copies, the
  forks' logs) and replaces it in every snapshot; the touched batches are sealed again. The secret is read from a record
  that is still in a log.
- **The deletion of a text at every place** (`spor::forget`): `find_lost` says which files have it, `forget_lost` removes
  it. A stream is played again char by char, so a text of three characters is found, and one that was typed key by key.
  Each char of it becomes U+FFFD in the events, the later deletions, the forks, the snapshots and the rows of the
  quarantine; the lengths stay. What an open stream still shows in a file stays, because the next write of an agent would
  put the U+FFFD into the file: the answer says `live`, and the text goes from the file first. `Lost::Typed` names typing
  by its writer and its first event number in place of a text: for unsaved text that the user let go.

A crash between the file fold and the database commit leaves seals that do not match; `verify` fails, no event is lost.
`streams.retention-days` (90) is the age of a merged or closed stream's log before its compaction.

## Views of a stream (`laekr::streams::views`)

The history's methods read the streams; the old per-file history is not read by them. A **record** is a take, named by the list
index of its first event, and its cause is the take's cause. The stream a request reads is the trunk of the branch the checkout
follows (the branch the editor opened, else the one `.git/HEAD` names), or, when a record or a session names one, the open fork
of a task that holds it. The text the editor holds of a file is the stream's text of it.

- `history/blame`: one span for each run of one take in the document's chars (`char_authors` and `takes_of`); text no take
  wrote (the base) is left out. An author is `{kind: user}`, `{kind: agent, session}` or `{kind: external, source}`, from the
  writer's registry row; a session's writer is named by its session id.
- `history/hunks`: what a stream changed since its first `since` events, as `git diff --unified=0` numbers the hunks. `branch`
  is a trunk's git branch in the repository of the request's `worktree`, or `stream:<id>`.
- `history/op/hunks`, `history/provenance`: `take_hunks` of a record (or of every record of a session), each with its cause and
  the takes that took it back; provenance finds the take that wrote a line and names the session, task and conclusion.
- The hub refuses the methods that write files back (`history/revert/*`, `history/take`, `history/redo`):
  `docs/develop/hub.md`, "Revert to here". An agent's changes are undone from the hub's operation list
  (`docs/develop/review.md`), which does not read the streams.
- `history/revert/hunk`: the inverse of the hunk's events as the user's new take (`undo_group`), then the file written from
  the stream. Refused as stale when the disk is not what the stream holds; a conflict when a later writer's change met the
  chars. A file an editor holds open (its journal folder has the document) is reverted in the stream only, never on disk: the
  answer is `in-buffer`, and the editor takes the new take from its journal.
- `history/revert/preview`, `history/revert/apply`, `history/redo`: one **revert row** (`reverts` of `streams.db`) is the
  revert's one state: planned (the card), running (what the user chose is kept on it; each step is noted), done. The row's
  one writer is `Store::revert_event`. Keep mine is `undo_preview` over the live hunks of the session's takes after the
  step, as the hub's user writer. The revert's takes carry the cause `{session, turn: "revert:<row id>"}` (an undo take
  keeps the turn; its step is `undo`), so a restart
  that finds the row running writes the same takes once; the first take's list index is the revert's record (`op`). A
  runner's patch that returns while the row runs is held on the row (`Hold`), listed in `kept_patches`, never applied. A
  redo puts the files kept under `refs/drgnx/undone/<row id>` back as takes with the cause `redo:<row id>`.
- `history/fork`, `history/fork/drop`, `history/compare`, `history/take` (`streams::branches`): a fork's checkout is opened on
  its own branch, and that branch's trunk starts with the source's texts at the cut (the source's newest take of the session at
  or before the step), written by the `disk` outside writer, so blame leaves them out. That writer
  proves no folder, so the agent's door keeps these files from agents in the new branch: they lose the texts, and nothing
  leaks. Compare is the text of each file in the
  trunk of one branch against the other's, line by line, in characters; the author of a hunk is the writer of the other
  branch's text. Take puts whole hunks across as one take of the user in the target trunk (cause step `take:<branch>`; its
  first list index is the record) and the hub then writes the files; a part of a hunk is refused, and a file whose disk
  differs from the stream is refused as stale. A compare names a checkout and takes both branches from its repository.
  Dropping a fork removes its tree and keeps its stream.
- `work/files`, `work/hunks`, `work/file-at` (`streams::work`): a session's own files are its live takes taken back
  (`undo_preview`) against the text now, so the user's lines are context and never edits; a file at a step is the text after the
  session's newest take at or before the step, else the base commit's file.
- `git/blame`, `git/blame/line`, `git/stage-hunk`, `history/hunks/head`, `history/eol-fit`, `history/line-positions` take the
  trunk's text of the file; the git side is `git_actions::views::Checkout`.

### What an agent gets of a file that the user keeps out

A stream holds the text of files, so the stream methods that an agent may call ask the deny list
([store.md](store.md), "The deny-list"). The user's own editor is not asked about and has its whole view.
`streams/door.rs` is the one place:

- The documents and what the call gives of them are read first. Then one look judges every path that each document ever
  had (a rename does not free a text), and what is kept out is left out.
- `streams/text` and `streams/edit` refuse a document or a path that is kept out (`not-allowed`). `streams/events` and
  `streams/status` leave it out and count what is missing in `kept_out`, without a name. `streams/list`, `streams/fork` and
  the settings give no text and no path.
- A document whose text holds a secret (`stig::secret::content`: now, or in an event of it) is kept out in the same way,
  whatever its name. So is such a text that `streams/text` reads from the disk. `streams/text` and `streams/edit` ask
  the content rule only of the document that the call names; `streams/events` and `streams/status` ask it of each
  document, and keep what was said for that version of the document (its count of text events and the last one).
- While nobody knows what the list says, all four are an error.
- A stream has paths below a project and the name of a branch, no folder, and two projects on one branch name share a
  trunk. So each writer of a document's text must prove its folder, and the document is judged in each of these folders:

  | Writer | Its folder |
  |---|---|
  | An overlay's own event, whoever wrote it | the overlay's worktree |
  | A tool (`outside:disk`, `outside:git`, `outside:runner:<name>`) | the one in its spec (`door::tool_writer`) |
  | An agent session | the one in its spec: where it wrote, not where it works now. It has one writer for each folder |
  | The user's editor | the projects that have a journal position for the document, while an editor has them open |
  | Any other: the user in the hub (a revert, a taken hunk), a commit, the texts that a new branch starts with, the tools and sessions of a store older than this rule, and the text in a worktree that the hub made from a stream | none |

  With one writer that proves no folder, the document is kept from the agent, also in a fork that inherits it, and the
  error says so. The agent reads the file in its checkout instead.

  So a document that a tool or an agent session wrote before its writer named a folder is kept from agents, and no time ends
  that: a writer in the log is not changed later, and a snapshot does not say who wrote its text. It ends for a file when the
  stream that holds it does (a new branch that starts from a trunk has it too). The user's editor shows the document as before.
- A path with no document yet (`streams/edit`) is judged in the folders that are known for the stream: its worktrees, the
  projects that an editor opened on the branch since the hub started, and the agent's own checkout on that branch.

## Worktrees and the disk

A stream's worktree is its text as files under `<streams folder>/worktrees/<stream id>`, made on need (a build, a test, an
index, an agent). Its state is one row of `streams.db`, `stream_worktree`, and `spor::worktree::step` is the one table of
what moves it; nothing asks the disk what the state is.

| State | Meaning | Exits |
|---|---|---|
| `Absent` | none was made | `Materialised` |
| `Materialised { at, writers }` | the files are the stream's text at `at`; `writers` are attached (none: idle) | `Attach`, `Release`, `SawUnlogged`, `Drop` (`Evicted` only when idle; `StreamEnded` always), `Restart` |
| `Unlogged { paths, since }` | the disk has edits the log has not: never evicted | `Settled` (the edits are in the log, or gone) |
| `Dropped { why }` | removed from the disk | `Materialised` |

`Restart` (the hub started) detaches every writer. An agent's direct write in its worktree is seen by the OS watch: a file
inside the task's declared paths becomes the agent's edit; a file outside is put back from the stream, no event is written,
and one notice and one note on the task name the agent and the path.

`StreamsSource` reports each worktree (`stream-worktree`) and the log store (`stream-log`, pinned, never removed) to the
disk register. `items` compares each worktree to the stream's text and tells the store (`SawUnlogged`, `Settled`); `live`
reads the state row (an unlogged worktree is kept; an idle one, or one of a merged or closed stream, is not); `remove` drops
the state first and then removes the files through `eitri`, no link followed.

A stream's own settings (`stream_setting`) travel with a fork (a fork starts with its parent's rows) and are written by the
one `transition`; `merge.coarse-above` is read from the stream's own row first. A command with a request key keeps its outcome
with the change (`urdr::req`); the same key answers the first outcome.

## What replaced the edit history

The per-file Loro history (`verdandi`, `history.db`) is gone; the stream log is the edit history. A record is a take; a
take is named by the list index of its first event.

- **Who wrote it** is the writer of the event: `agent:<session>`, `outside:<tool>` (`outside:git`, `outside:disk`) or the
  user. A session's write is a take with the step's cause (`streams::sessions`).
- **A write and its record are one step.** The bytes of an agent's write are written and synced beside the file first.
  Then one call of the store's thread renames the file and records the take (`history::Landing`). A claim, which gives a
  closed step the files it changed, reads the disk in a call of its own, so it never reads an old file against a newer
  record: a late claim of an earlier step takes nothing back, and a line keeps the reason of the write that made it. A
  rename that fails has no record. A record that fails after the rename leaves the file as it is, and the next claim
  takes it. The store's thread waits for the rename only, never for the bytes or a sync. The temporary file
  (`.drgnx-pair-*`) is no file of the project: claims and the watch of a worktree leave it out.
- **A write made outside the hub** (the agent's own tools, a shell command, a hook's command) has no such step. The claim
  of the step it was made in takes it.
- **The disk's version.** The store notes, for each document, the version whose text was on disk last (`on_disk`, written
  in the same commit as the events: `Store::take_on_disk`). A change of a file (a session's write, a claim, a git merge or
  discard, a runner's patch, a worktree) is the difference from that version (`Store::disk_base`), and not from the newest
  text. So typing that is in no file stays beside the change. When the newest text is the file's text already, there is no
  event. A writer of the disk writes the file and then takes it with its own writer. Before a session's write lands, the
  file as it is is taken as `outside:disk`, so an outside change is not the agent's.
- **Blame, hunks, fork, revert and redo** are `history/*` and `streams/*` methods over `Store::char_authors`, `takes`,
  `take_hunks` and `undo_preview` (`streams::views`, `undo::{revert, branches, tree}`); their wire names did not change.
- **The editor's buffer** is the trunk: its journal is taken into it, and `streams::work::buffer_of` gives the text, the
  version (the length of the event list) and the lines each author wrote. `history/register`, `history/batch`,
  `history/resync` and `history/unregister` are gone.
- **A runner's returned patch** is one take of the stream by `outside:disk` (`streams::returned`); a git merge is one take
  by `outside:git` (`streams::merged`). A patch's secret or ignored file, and one that nobody can say of, is not read
  and not taken: the stream gets one `no-copy` notice for it (`Service::record_returned` asks `Hooks::private` first).
- **The overlay asks the same question** before it reads a file or keeps a text of it, and refuses the whole call.
- **Conflict prediction** and the revert's three-way merge use `spor::coarse` (`line_conflicts`, `merge_clean`).
- **Backups:** the graph's backup copies `work.db` only; the streams' log is its own store.

The trace tests replay the concurrent traces `friendsforever` and `clownschool` of `github.com/josephg/editing-traces`
(CC BY 4.0, attribution in `crates/hub/spor/tests/traces/SOURCE.md`).
