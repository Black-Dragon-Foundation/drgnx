# drgnx opens as it was left

How the editor remembers its window, its tabs and your places in them, and how it brings them back.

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

`App::run_calls` does what the calls ask, in the turn. A path that needs a project waits for the open before it, so two calls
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
  changed. The last file of the format before stays until the first normal end, so an update that goes back finds the places.

The store has names of files, ids and numbers. It never has the text of a file, a search or a message. What an extension
keeps is a number, a yes or no, an id or a file; an id has 64 letters at most and no spaces.

### Change the format

Add a field in `places/record.rs`, in the type and in its `fields!` or `kinds!`. Then raise `places::FORMAT`, and keep the
reader of the number before it.

## The numbers

`TabNo` and `WindowNo` are the ids of `smidja`. An id is never given again to another tab or window, also after a restart: the
store has the next free one. So a place that is kept for a tab can never show in another tab. A closed tab that opens again
has its old id, and with it its old place.

`smidja::Draft::keep_layout` gives the arrangement of a window, and `put_layout` makes a window so. Nothing else reads or makes
it.
