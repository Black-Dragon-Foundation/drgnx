# Documents and views (`skjal`)

`skjal` holds the editor's documents and the views of them. It depends on `vefr` (the text), `skra` (the journal),
`skipan` (settings) and the standards crates, and on no store, no SQLite and no hub crate: the UI never waits.

## Documents and views

A `Document` is a `vefr::Buffer`, the editor's journal of its edits and, once the hub answers, its stream. It is live
state held by the editor's document set; its restart story is the journal. It is not a store.

- `Document::open_file(path, read_only)` maps the file (a huge file costs no copy). Its id is a hash of the path, so
  the same file has the same id and the same journal after a restart. It has no stream yet.
- `edit(by, Edit)` changes the buffer and appends events to the journal. It never calls the hub. A replacement is two
  events (the delete, then the insert). The journal opens at the first edit, under the root the port gave at start
  (`with_journal_root`). A read-only document refuses `edit` with `Kind::Refused` and has no journal.
- `apply_remote(events)` applies others' changes from the bus; their positions are against this document's text now.
  They are not journaled: the hub has them.
- `undo(by, port)` sends the request through `StreamPort` and returns a `ReqId` at once. The inverse events come back
  later through `apply_remote`, and undo only that writer's changes.
- The language is detected from the file name and saved as the document-level setting `language`.

A `View` is one pane's look at a document: cursors, scroll, folds, wrap and the writer it follows. Two panes on one
document are two views. Cursors and folds are held as anchors, so an edit by anyone moves every writer's cursors;
call `View::rebase` after each batch of edits so no anchor gets older than the window.

## The port

`StreamPort` is how a document reaches the hub. Every call returns at once. The wire implementation belongs to the
viewer's hub link; tests use a stub.
