# drgnx opens as it was left

How the editor remembers its window, its tabs and your places in them, and how it brings them back. For users:
[Remembered places](../guide/remembered-places.md).

## One editor

One editor process runs for each state folder, and each profile has a state folder of its own (`app/src/single.rs`).

- The editor holds the lock `<state>/windows/lock` until it ends. The same lock lets it be the one writer of the remembered
  places.
- It listens on `editor-HASH.sock`, beside the hub's socket (`runstav::paths::editor_socket`). HASH comes from the state folder.
- A second start finds the lock taken. It makes its path full, writes one line of JSON on the socket (`runstav::editor::Call`)
  and waits for the line `taken`. With `--wait` it stays for the line `closed`, which comes when the tab of its file is gone
  and no file is being written.
- The number `call` in the line is the form of the call. An editor that does not know the number answers `no`.
- Between the lock and the first `listen`, a start holds the *door*: the lock file beside the socket. So a start that finds
  the lock taken always finds the socket too, and two starts at the same moment need no clock.
- An editor that is killed lets the lock go. A start that asked it and got no answer waits for the lock and is the next
  editor.
- The one limit is 5 seconds for an editor that has the lock and says nothing. No event tells that a program hangs.

`App::run_calls` does what the calls ask, in the turn, in the window that has the keyboard. When no window of the editor
has it (the command was typed in a terminal), it is the window that had it last. A path that needs a project waits for the open before it, so two calls
at one time both get their path.

## The store

`skra::places` is the store of the remembered places. All of them are one value, `Whole`: the windows, the projects that no
window shows, and a few facts of the editor. A window has a size and a shape (`Frame`), and what goes with its project
(`Inside`): the layout, the tabs with a place in each, the closed tabs, and what the panels keep.

The folder is `<state>/windows/`, for the user only (`0700`, files `0600`). It has the file `lock` and one file
`NNNNNNNN.places`:

| Frame | What is in it |
|---|---|
| 1 | the head: the word `drgnx-places` and the number of the format |
| 2 | a `Whole` |
| each other | a group of `Change`s |

A frame has its length and a checksum (`skra::frame`). A group is one frame, so changes that belong together are all there
after a crash, or none is. A `Change` holds the whole new value of its key, so the last one counts. `Whole::apply` is the only
code that says what a change does, for the writer and for the reader.

- **A new file** comes at each start, when the groups are longer than 256 KiB and longer than the `Whole`, and after a write
  that failed. It is written as `NNNNNNNN.new`, synced and named, then the older files go. A write that failed leaves a torn
  end; nothing is written behind it, and the new file has the changes that did not get to the disk.
- **At a start** the highest number with a whole `Whole` counts, and its groups up to the first one that is not whole. When no
  file can be read, they get the ending `.damaged` and the editor says it.
- **Another version.** The editor reads its own format and the one before. A file of a newer format is not read and not
  changed. The last file of the format before stays, as it was at the update, so an update that goes back finds its windows and
  tabs, also after many starts of the newer one. It has names of files and ids, never text. A forget of places (one
  project, all, or those over the set count) takes it away too; "Delete a text" and the private files do not look into
  it, as they do not look into the file of now. Forward again, the older version's newer file has the higher number and
  is read. Text that was not saved does not depend on these files: it is in its journals, which are read when the
  project opens.

The Work view keeps the board, the open branches and the chosen task, as ids of tasks: in the view of its tab, and
for the left panel in the window (`Inside::work`). Format 3 added it: a byte that no kind of view has stands before the
Explorer when the panel has something, so that a file of format 2 is read.

The store has names of files, ids and numbers. It never has the text of a file, a search or a message. What an extension
keeps is a number, a yes or no, an id or a file; an id has 64 letters at most and no spaces.

### Change the format

Add a field in `places/record.rs`, in the type and in its `fields!` or `kinds!`. Then raise `places::FORMAT`, and keep the
reader of the number before it.

## The writer

`app/src/restore/writer.rs`. The UI thread gives changes and never waits; the thread `app:places` writes them.

- **Marks.** Each owner of a place says that it changed (`App::mark_places`). At the end of the turn `App::keep_places` compares
  the owners with what is remembered and gives the difference. With no mark it does nothing, so an idle editor writes nothing.
- **What marks:** a command, a change of the layout, a press and a release of a key, a release of the pointer, a step of the wheel, the
  end of a touchpad movement. A repeat of a held key and a movement that goes on mark nothing.
- **Sync.** A change of a window, a tab or the layout is synced, and so is the loss of the keyboard. A place alone is not: a crash of the
  editor does not lose it, a loss of power can.
- **A slow disk.** The writer has one waiting change for each key, so the list does not grow. The thread takes all of it as one
  group.
- **A disk that refuses** is one notice. The next write is a new file with the whole of it, and the notice goes.
- **The end.** The editor waits at most 5 seconds for the last write.

## The restore

`Restore` (`app/src/restore/mod.rs`) has only what has no other owner: how far the start is, the places that wait for a view that is not
there yet, the tabs that are held, and the projects whose folder is looked for.

1. `App::start_places` reads the store and says which window the start makes. It comes before the window, so the first picture has
   the size, the panels and the tabs. This is the one file that the first picture waits for.
2. `App::begin_places` looks for the project on a thread of its own. A folder that does not answer stops no window.
3. The file of each tab that shows is read. The others are read when they show. The area of a text stays empty until the text is there.
4. `App::view_comes` puts a new view at its place before its first picture. A place is exact when the text is the one that it was made
   for (`Basis`: the size and the time of the file, or the last event of the journal). For another text the line and the column are cut to
   it, and the folds are dropped.
5. A place that waits is still what is remembered for its tab, so a start that is ended early loses nothing.

What a start and a change of the project make of the store is in `state.rs`, which reads no file and draws nothing. A change of the project
is one group: a crash leaves the one project open or the other, never both.

## The safe start

A file can end the editor each time that it is opened, for example in the parser of its language. So a start proves that it is good:

- Before the first file is read, the store has `Trying`, with a number that is one more. The reads wait for that (`Gate`).
- Each work that can end the process holds a `Token`: the read, the first parse, the first picture, the load of the grammars. The
  drop of the last one writes `Good`. A normal end writes `Ended`. Both set the number to 0.
- A start that finds 2 marks each tab as held, reads no file and loads no grammar.
- A held tab is free when the user opened it and its own token was dropped. A tab whose file ends the editor stays held.

## What a view keeps

Each view says what comes back after a restart, in two places:

1. **The declaration** (`app/src/workbench.rs`) has the field `keeps`: `Keeps::State(kind)`, or `Keeps::Nothing("why")`.
2. **The function `kept`** of the view takes `self` apart with the name of each field and with no `..`. So a new field does not build
   before someone says whether it is kept. The rule `kept-names-each-field` of `cargo xtask standards` refuses a `..` there.

To keep one more thing: add the field in `places/record.rs` ("Change the format"), fill it in `kept`, and use it where the view comes
back. Never keep a text: give an id, a number or a path. The test `each_view_comes_back` (`app/tests/restore.rs`) goes through all declarations;
a new view needs its line in `touches`.

The Agents panel keeps `tops`, the line at the top of each conversation, and `drafts`, the id of each message that is not sent. What
comes back of them waits in `View::left` until the project is followed. A tab of a conversation keeps its one place in the same type,
with one entry in `tops`. A tab whose agent is gone says that the conversation has ended. "New agent" and "Earlier conversations"
keep nothing: the panel opens with its list. The review of an agent's changes keeps the selected file (not a private one), the row at
the top of its changes, the groups that the user opened or closed, whether the reviewed changes show, and whether a narrow pane
shows the text. The card of an undo keeps nothing: the hub has its undo. A page of the guide is `Page` of the kind `guide` in the store.

## The scenes

`restore-held`, `-gone`, `-gone-thin` (a narrow tile), `-right` (no right to read), `-damaged`, `-full` (a full disk), `-forget`, `-folder` (the
project's folder is gone), `-first` (the first picture, before the file of the second tile is read) and `-waiting` (it is still
read), each in the three themes. They are 1100 px wide: at 960 a window folds its Explorer, as the text would be narrower than 800 px.

## The numbers

`TabNo` and `WindowNo` are the ids of `smidja`. An id is never given again to another tab or window, also after a restart: the
store has the next free one. So a place that is kept for a tab can never show in another tab. A closed tab that opens again
has its old id, and with it its old place.

`smidja::Draft::keep_layout` gives the arrangement of a window, and `put_layout` makes a window so. Nothing else reads or makes
it.
