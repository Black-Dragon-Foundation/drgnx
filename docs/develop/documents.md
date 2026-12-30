# Documents and views (`skjal`)

`skjal` holds the editor's documents and the views of them. It depends on `vefr` (the text), `skra` (the journal),
`skipan` (settings) and the standards crates, and on no store, no SQLite and no hub crate: the UI never waits.

## Documents and views

A `Document` is a `vefr::Buffer`, the editor's journal of its edits and, once the hub answers, its stream. It is live
state held by the editor's document set; its restart story is the journal. It is not a store.

- `Document::open_file(path, read_only)` maps the file (a huge file costs no copy). Its id is a hash of the path, so
  the same file has the same id and the same journal after a restart. It has no stream yet.
- `edit(by, Edit)` is a step with one edit. `step(NewStep)` makes all the edits of one step or none: one record of the
  journal, one version. It never calls the hub. A replacement is two
  events (the delete, then the insert). The journal opens at the first edit, under the root the port gave at start
  (`with_journal_root`). A read-only document refuses `edit` with `Kind::Refused` and has no journal.
- `apply_remote(events)` applies others' changes from the bus; their positions are against this document's text now. An event that the document has (typed here, applied before, or set aside at a restart) is skipped, so the hub may send an event again. The document's version is the frontier of its events: the next typed event names each head.
  They are not journaled: the hub has them.
- `undo` takes back the last step of one writer, with no hub ("Undo", below).
- A document knows no language of its own. Whoever opens a file asks the packs' manifests (`skald::builtin::language_of`,
  by the file's name and extension, with a small table for Markdown and Luau, which no pack claims) and sets it; a choice
  of the user is saved as the document-level setting `language`.

A `View` is one pane's look at a document: cursors, scroll, folds, wrap and the writer it follows. Two panes on one
document are two views. Cursors and folds are held as anchors, so an edit by anyone moves every writer's cursors;
call `View::rebase` after each batch of edits so no anchor gets older than the window.

## What survives a restart

- **Unsaved and untitled text** come back from the editor's own journal; no hub is asked. `Document::restore(root, id,
  binding)` opens the file at `binding` (an empty text for an untitled document) and replays the journal's events since
  the last save point on it. `Document::untitled(id)` makes a document with no file.
- **An event is replayed only on the text it was made on.** The journal says what that is: a `Base` record holds the
  content hash of the text the document opened and its file, written before its first event, and the journal has the text
  itself (`skra::Record::Text`). After a save it is the hash of the `Saving` record. When the file has another text now, the
  events are replayed on the text of the journal, so the user's text shows, and then the document looks at the file ("The file
  changed", below). Events with no such record are replayed on nothing: they stay in the journal, and no `retire` removes
  them. To take the hash, a load reads every byte of the file once more on its own thread.
- **The hub does not give a text it cannot know.** Its text of such a document holds, or would get, edits that were not
  made on the file. When the intake reads a journal that says so (a `Base` record that sets unsaved events aside, or one of
  another text than before it with an edit after it), it writes a quarantine row `diverged` first; from then on a read of
  that document's text (a reader of the store, `streams/text`, an agent's edit) is an error that says why.
  The unsaved texts that search and commits use do not come from the store: they are the whole text that the journal says the
  editor shows (`skra::Unsaved::draft`). Where the journal does not say it, or the file is not a normal one
  (`Hooks::private`: denied, a secret name, ignored by git, or nobody can tell), they still give every other file and name
  that one with its reason: a search answers for it from the saved text and says so (the lag `text-not-known`), and a commit
  is refused only when it writes that file. The lag does not name a file on the deny list or with the name of a secret: it
  stays out of search in full. It names a file that git ignores only when the question asks for such files.
  `history/compare` and `history/hunks` leave the file out and
  name it in `unknown`, a session's diff names it in a comment line, and a take of its hunks is refused. An operation that
  needs the file's text (a read, an edit, a commit or a snapshot of the whole stream, a rebuilt worktree) gives the error. Nothing ends this yet: the hub has no event for a change outside the editor.
- **The journal is the one store of the text since the file** (spec 4.7.1). The document's journal handle is its one
  writer; the hub only reads it. A record is one of: `Event` (a local edit), `Applied` (an event from the bus that the
  buffer took: `apply_remote` writes it first, so a replay has every position against the text it was made on),
  `Saving`, `Saved`, `Base`, and `End` (the last record of a segment the writer has left).
- **A local edit goes to the journal first, then to the buffer.** If the journal refuses the event, the text, the writer's
  number and the version are as they were.
- **Event numbers never repeat.** The `Saving` and `Saved` records hold each writer's next number; a restart takes the larger
  of that and one more than any number in the events it reads. The hub drops an event whose number it already has, so a
  repeated number would lose the edit.
- **The save point** is a `Record::Saved { doc, upto, seqs }` in the journal itself: the file holds the text up to the
  event `upto`. A save has three steps, so the UI thread never writes a file:
  1. `Document::save_job()` (on the owner) takes the file's path, the text now, the event it reaches, the writers' next
     numbers and a handle to the journal (`Refused` on a read-only document, `Invalid` on one with no file). It hashes
     nothing, writes nothing and waits for nothing: the owner is the UI's thread. The job is `Send`.
  2. `SaveJob::run()` does all the work, on any thread (the work pool): it hashes the bytes, queues a `Saving { upto,
     hash, seqs }` record (the intent) and waits until it is on disk, writes the file by the safe write
     (`docs/develop/standards/files.md`, bytes as they are, the file's mode kept), then queues the `Saved` record and
     starts the next segment. It gives a `SaveReceipt`, which has no
     public constructor.
  3. `Document::saved(receipt)` (on the document's owner) only checks that the receipt is of this document.

  Then `Document::after_save()` gives what the journal does with the saved text (`AfterSave`). The owner runs it off its
  thread when it knows what may be kept of the file (the next point).

  A restart replays the events after `upto`: an edit made while the job ran is replayed once, and none twice. A crash
  inside step 2, after the file write and before the `Saved` record, leaves a `Saving` with no `Saved`: the restart hashes the file, and if it is the record's bytes
  the save counts (and the missing `Saved` is written), else the file is the old one and the whole journal is replayed.
  `Document::save()` is the three steps in a row, for a caller that may wait on the disk (`save_on(port)` with the hub
  ask). Nothing else writes a document's file.
- **A save never replaces a text that the document did not read.** The document holds the hash of the text on the
  disk as it last read or wrote it (`None` for an untitled document, which must then meet no file). The safe write
  refuses when the file holds another text or is gone. Then the document looks at the file ("The file changed", below), and
  the text stays in the editor and in its journal. The save does not run again by itself. A file that already holds the
  bytes of the save counts as saved.
- **The journal of a private file has its text only while something is not saved.** Private is a file that the user's
  deny list or git keeps out, or whose name is one of a secret. Only the hub knows that, so the editor asks it
  (`files/private`, `app/src/private.rs`) at each save, at each new connection, when a text is the file's again with no
  save, when a file closes, and for the journals that a start finds. The word is used once and never kept, because the lists
  change. The word that a file is a normal one counts only for the text that it was asked for: a later save can be on the disk
  before the editor's thread hears of it, and then the file is asked for again. The word that it is private counts at once, also
  for a journal that has kept its text as the one of a normal file. With no hub or no answer nothing is removed, and the file is asked for again at the next of these. Neither the
  save nor a key waits for the answer. For a normal file the editor also asks how far the hub has read the journals
  (`streams/journal`), and drops what the hub has.
- **The hub's reader moves past a segment only at its `End`.** At a rotation the writer queues `End` and then makes the next
  segment; the syncer is one FIFO, so an idle editor still gives the hub every event. A writer that opens a journal ends
  the segment a crash left open.
- **Scratch documents** (`Document::scratch(user)`) are untitled, with a new id each, and belong to the per-user stream
  named by `scratch_stream(user)` (`scratch:<user>`), so they survive and sync like any other document.
- **Views** are saved per window preset by the editor, as one file `<state>/views/<preset>.toml` (`restore::write`, an
  atomic write; `restore::read` gives no views for a preset never saved). Per view: the document (its file's path, or
  its id when it has no file), each writer's selections in chars, the scroll, the folds in chars, the wrap and the
  followed writer. `restore::save` and `restore::load` are the text of the file; `load` needs the documents open first,
  and anchors the cursors and folds in them.

## Where typed text lands

The hub takes a document's typing from the editor's journal and puts it on the version that has the text it was typed on
(`laekr::streams`, the intake).

- A `Base` record says the hash of that text. The version is: the newest one when it has the text; else, when the file has
  the text, the last version that was on disk (a change outside comes in as one change of the disk writer); else an older
  version that was on disk with the text; else the file without the events of a later save.
- With no such version, the typed events stay out of the stream, each whole in a quarantine row, and the document's text
  is not known. A reader gets an error, never another text.
- A `Base` alone marks nothing for a text that the hub does not have: nothing is lost until typing stands on it. The
  file's text comes in at once as the disk's change.
- A journal's typing goes to the branch of its `Base`: the branch that the checkout was on when the hub read the `Base`.
- Typing that the stream has and a newer `Base` does not hold marks the text as not known too.
- The mark is of the journal and its document (`unknown`). A save of that journal whose text the hub gets ends it; a
  later `Base` alone does not. A claim, a git merge and a runner's patch leave a marked file out and name it in a notice.
- A typed event with no parent and no `Base` under it, at another place than the start or one that deletes, fits no text:
  it goes to a quarantine row and the journal's position moves on.
- A file above the limit, or on the deny list, is not read: the hub asks its one deny list before it reads. While the
  list has a problem no file is read, the document says why it is not known, the journal stays where it is, and the
  change that ends the problem runs the intake again.
- The files are read on the caller's thread, not on the store's: the store's thread says which files it needs, and the
  intake runs again when they are read.
- **One document for one path.** The editor names a document by a hash of its full path; a tool's new file has another
  id. At each `Base` record the intake takes the stream's document at that path, or the editor's id when the stream has
  none, and keeps the choice in the row of that record (`journal_base.doc` is the editor's id, `stream_doc` the
  stream's). That row is the way back from a stream's document to the editor's: quarantine rows and notices already
  carry the editor's id.
- A journal with no `Base` is taken as it is.

## The extension API's view of documents

`surface::Surface` is what the extension API (`sattr`) needs from the editor's document owner: read text, language and
writers of a document by number, edit as a writer, read a view's cursors and projection. The owner (`mynd::DocStore`,
below) implements it, so it needs no dependency on the extension host. `sattr` calls through it and keeps no list of
documents. A document's number is its id; a view's is the number the store gave it (`Documents::view_number`).

## The document store

`mynd::DocStore` is the one owner of the app's open documents (`skjal::Docs`), the views' `skjal::View`s and the
excerpt sets. It is `Send` and `Sync`, and a cheap handle (a clone shares it): the UI thread and an extension's thread
both edit through it, and neither waits on the other's thread.

- **One lock, short holds.** The state is behind one `saman::lock`, held for one edit or one read, never for a wait on
  the disk. A frame's read of a view (its buffer and cursors, for the visible rows) is one read.
- **One writer.** `DocStore::edit` (and its body `write`, which the UI's `Documents::edit`, the IME's commit and the
  excerpts' edits call) edits the document, moves every view's cursors and every excerpt set over it through the edit,
  and publishes the change, all under the lock. Nothing else edits a document. A view's cursors and the user's writer
  change through `update`, which is no edit.
- **One version on a bus.** The store owns a `straumr::Bus` with one `Volatile` store `docs`. Each edit is one more
  version, published under the lock as a `Delta::Docs` naming the document, so the versions are strictly ordered. A
  publish never waits: a full ring joins or drops its oldest entries. `DocStore::version` is the last edit's.
- **The UI follows.** `Documents` holds the store's handle and one subscription. `Documents::follow` (at the start of
  each frame, and after the UI's own edit) drains it without waiting and gives the version of the last change to every
  `ViewModel` and `ExcerptsModel` over a changed document. After a lag the ring could not serve (a resync), it gives
  the store's version to every view. The UI keeps only its own parts: each pane's display map and the IME's preedit.
- **Saves.** A save takes its job under the lock (`DocStore::save_job`), writes the file on the work pool off it
  (`SaveJob::run`, on a file thread), and lands the receipt under it (`DocStore::saved`). An edit made while the file
  is written comes after the save point, and a restart replays it once. `file.save` is this path.
- **Restart story.** The store is live state. A document's restart story is its journal (`Document::restore`);
  `DocStore::sync_journals` takes the journals' handles under the lock and waits for the disk off it. A new store is a
  new instance on its bus, so a follower of an earlier one resyncs once.

## The document state

A document's state is one enum, `skjal::DocState`, in one place: the `Document`. Its one pure function is
`DocState::next(&DocEvent)`; its one writer is `Document::transition` (the store's is `DocStore::transition`, under the
lock). A constructor gives the first state; nothing else assigns it. An event that a state does not take is
`Kind::Refused`, names the state, and changes nothing (and publishes no version).

| State | Data | Moves on |
|---|---|---|
| `Opening` | the path | `Loaded` gives `Clean` or `ReadOnly`; `Restored` gives `Clean`, `Dirty` or `Conflicted` |
| `Clean` | `v`: the last event the file holds | `Edited` gives `Dirty`; `SaveStarted` gives `Saving`; `Outside` of a file that is gone gives `Conflicted` |
| `Dirty` | `since`: the first unsaved event | `BackToSaved` (an undo to the text of the file) and `Reloaded` give `Clean`; `TookIn` stays; `SaveStarted` gives `Saving`; `Outside` gives `Conflicted` |
| `Saving` | `since`, `upto` (the event the save reaches), `edited` (the first edit made meanwhile), `changed` (what the file was seen with) | `Saved` gives `Clean`, `Dirty` since `edited`, or `Conflicted` when the file was seen with another content than the save wrote; `SaveFailed` gives `Conflicted` |
| `Conflicted` | `why` (`DiskChanged`, `Gone`, `BranchChanged`, `Unreadable` or `SaveFailed`), `since` | `Reloaded` gives `Clean`; `KeepMine` and `TookIn` give `Dirty`; `DiskSame` (the file has the known text again) ends a change from outside; `SaveStarted` retries a failed save, and is refused after a change from outside |
| `ReadOnly` | `why` (`Mapped`, `Perm`, `Large`, `NotText`, `Elsewhere`) | refuses `Edited` and `SaveStarted` |
| `Closed` | `why` (`User`, `OpenFailed`, `Deleted`) | ends: it takes no event |

`Close` works from every state but `Closed`. Every edit path (`edit`, `stage` and `commit`, `apply_remote`) goes through
the state, so an edit and its state change are one step. `Document::save_job` is the `SaveStarted` event; `saved` and
`save_failed` end the save. The store publishes one version of `docs` for each change of state, so a view of the state
(a tab's dot, the status line, the strip) follows the bus. The strip tells of a failed save ([text pane](text-pane.md)). A save that finds no file, or no
folder of it, where the document had one gives `Gone`, not `SaveFailed`.

**Restart.** The journal is the story: `Document::restore` gives `Dirty` since the first unsaved event, and `Clean`
when nothing is unsaved. Then the document looks at its file as at any other time, so a question that waited comes again. A
choice "keep mine" is a record, so it is not asked again, but after an undo of it. A property test
(`any_order_of_typing_saves_switches_and_crashes_loses_no_text`) runs random typing, saves, changes of the branch and crashes.

## The file changed

`Document::look` is the one decision for each source: a watch, a restart, a save that was refused, a new `HEAD`. It gets what
the file has (`OnDisk`) and what git had at that moment (`skjal::head`; it reads git's files, and no git runs).

| The document | The file | What happens |
|---|---|---|
| any | the text that it knows | nothing; on another branch, only the branch is new |
| nothing unsaved | another text | the text comes in as one step by the disk; undo and the cursors stay |
| unsaved text | other lines changed | they come in as one step by the disk; an undo of the user leaves them |
| unsaved text | the same lines changed, or lines that touch | the user chooses |
| unsaved text | another branch, another text | the user chooses: no text goes from one branch into another |
| unsaved text | gone, or no text any more | the user chooses |

- **The work is off the lock.** A look that must compare gives a `Merge`, which holds the texts and no document. `Merge::run`
  is for the thread that read the file. `take_in` takes the result only when the document is still the same, else the look
  starts again.
- **The step by the disk** is a `Disk` record in the journal before the text shows it, with only the changed parts. Its writer
  is the disk, so no undo of the user takes it back.
- **git writes the files first and `HEAD` last.** So a text that came in before `HEAD` changed can be of the new branch. Then
  the document takes that step out again and looks once more (`Took::LookAgain`). **Limit:** a crash between the two writes of
  git, after the text came in, leaves the lines of the other branch in the text with no question. No text of the user is lost.
- **"Keep mine"** for the same lines (`Document::mine`, `document/choice.rs`) is the merge of the three texts with the user's
  side at each conflict: the lines that only the file changed come in. They are one step of the user in the `Disk` record,
  made by the command `file.keep-mine`. The file's text is the new base, and nothing is written until a save.
- **One undo takes the choice back.** First a `Disk` record says that the file is known as before the choice, then the step
  goes out, and the document asks again. A crash between the two leaves the question. A choice that brought no lines has no
  step: the undo at the text of the choice takes it back. **Limit:** after a restart only a choice with a step can be taken
  back. A save ends the choice.
- **The two texts cannot be joined** when nobody knows the base, when it was empty, or when the comparison came to its bound (`hlidskjalf::Merge3::coarse`)
  with a conflict (`Document::keeps_whole`). Then, and for a branch, a file that is gone and one that cannot be read,
  `keep_mine_in` keeps the whole text and makes the other text the one that the next save may replace, and no other one.
- **The file's text**: `DocStore::take_file` puts the user's text in a file of its own first (`skra::KeptText`; not for a
  private file, [text pane](text-pane.md), "The strip"), then takes the
  file's. A text that was kept because of a branch comes back with that branch (`DocStore::give_back`) when the file is open
  and has nothing unsaved.

## Undo

`skjal::History` holds the undo steps of a document: those of the person at this editor, and those of each other writer. It
is worked out from the steps in the journal alone, live and at a restart by the same call (`History::record`).

- An undo writes the inverse of a step as a new step (`StepKind`), so the journal only grows, and a restart keeps the undo.
  A redo is the undo of that step. A new edit of the writer ends the redo.
- What others wrote after a step stays: the inverse goes through their changes (`Delta::cross`). When they took away all
  that the step did, the undo answers `Undone::Gone` and the text stays.
- `NewStep` says whether the step goes on with the run before it (`Grow`). A run ends at a word: a letter after a blank starts
  a new step. `Document::seal` ends the run too.
- Each step has the cursors before and after it, so an undo puts the cursor back.
- The undo steps of a writer take at most 64 MiB of memory in a document, and the redo steps too (`UNDO_BYTES`). Above that
  the oldest steps go first. The newest step always stays. The text and the journal are not touched by this.
- The steps of saved text that the journal dropped come back from the history ([history.md](history.md)).
- `Document::deletions` reads the texts that the user deleted out of these steps, for a list of deleted texts. No copy is
  kept. A step that was taken back is not in it, and a restart gives the same list. Deletes that touch each other are one
  text, also when an undo takes them back word by word. A text is in the list when it was selected, when a paste took its
  place, when it is a whole line, or when it has 20 characters or more. A secret text, a text of blanks only, and what a
  command, an undo or another writer took away are not in it.

## Event numbers

The hub drops an event whose `(writer, seq)` its stream already has, so two documents of one writer must not draw the same
number. `Docs` holds one `SeqSpace`: one counter for each writer, shared by every document of the set (a document gets it
when it joins with `Docs::insert`). An edit draws its number under the counter's lock and sets the next one when its journal
append and buffer change have succeeded. The counters start above every journal under the journal root (read once for each
root, at a document's first journal open). Each editor run is a writer of its own (`skra::WriterId::new_run`, set when the app opens; the hub
registers it with the first edit it takes), so no other process draws its numbers.

## Excerpts and the text projection

`Excerpts` are live ranges of real documents (search hits, diagnostics, a review). An excerpt holds a pair of anchors,
never a copy of the text, so it follows edits above it; an edit in an excerpt (`Excerpts::edit`, with `e.at` counting
from the excerpt's start) lands in its document, written by the writer you name. `Docs` is the editor's set of open
documents. Call `Excerpts::rebase` after each batch of edits, as for views.

`TextProjection` (`text(rows)`, `len_rows()`) is what search, copy, selection and the accessibility tree read. A
`Document`, an `ExcerptsView` (excerpts with their documents) and an `Output` (live lines) each implement it. A list
that is not a document's text is not a view here: it is a document over a model, built by `mynd` ([the UI's
documents](ui.md); its sample is the file list there, at most 25 lines of plain Rust).

## Settings scopes, key contexts and features

- `scope_of(doc, pane, project)` is the `skipan::Scope` of a document in a pane: its project, stream, language,
  document and pane. `Settings::get_in` reads for it.
- A stream's settings come from the stream, never from a file: `load_stream_level` writes them into skipan's in-memory
  stream level on each `streams` change. It keeps the version it loaded (`stream.settings-version`) and ignores an
  older or equal one. Provenance then names the stream level.
- `context_of(doc, view, pane, features)` is the `lykill::KeyContext` for key presses: the terms `language`, `view`
  (`document`, `excerpts`, `output`) and `pane`, the flag `readonly`, and a flag for each feature that is on.
- A `Feature` is a named switch with an owner. It is the skipan setting `feature.<name>` (a bool, on by default), so it
  is on or off at any level, with provenance. `Features::sync` tells the owner when the value changes, so a feature
  that turns off cleans up through its owner.

## The port

`StreamPort` is how a document reaches the hub. Every call returns at once, except `taken(doc)`, which asks the hub how far
it has taken the document's journal (the `taken` rows of the `streams/journal` answer) and waits: only
`Document::save_on` calls it, for a caller that may wait. The editor asks with a call of its own (`app/src/private.rs`).
