# Jupyter notebooks

`hrafn::notebook` reads and writes `.ipynb` files (nbformat 4.x) **without changing a byte nobody edited**, gives the editor
the one text a notebook buffer holds, and chunks each cell by its language's pack. The kernel and the view come later (the
design is in the org folder: `docs/specs/drgnx/2026-11-14-jupyter-tier1-design.md`).

## The model: byte spans, not a parsed value

Re-serialising a parsed `serde_json::Value` changes bytes (`1e-05` becomes `1e-5`, an integer above 2^53 becomes a float,
escapes are normalised, key order is lost). So `Notebook::parse` keeps the file's text and each cell's byte span in it (the
`cells` array is read as `&RawValue` elements):

- Untouched: `render()` returns the original bytes.
- Edited: the `cells` array is spliced. An untouched cell is its span, copied. An edited cell is re-emitted in nbformat's layout
  (`indent=1`, sorted keys, `(",", ": ")`, no ASCII escaping, a multiline string as a list of lines by Python's
  `splitlines(True)`; the file's own indent unit when it has another) with its unedited fields' values copied from their raw
  text. An added cell is a new element; a removed one leaves with its separator.
- Ids (a 4.5 cell needs one) are minted in memory on load. The first saving edit writes an id for every cell that lacks one and
  moves `nbformat_minor` to 5. A repeated id is not the file's: the later cell gets a fresh one.
- A file that is not a notebook (not JSON, not an object, no `cells`, `nbformat` below 4, a cell that is not a cell) is a
  `NotANotebook`: the caller opens it as text and never rewrites it.
- New outputs are written by `serde_json` with their keys sorted (what `sort_keys` does); a float a kernel sent is printed as
  Rust prints it.

`minimal.edited.ipynb` in the tests' fixtures is nbformat's own writer's output for an edit (`test/notebooks/make-goldens.py`,
run with nbformat installed): the test compares bytes.

## The view

`Notebook::view()` is the text of the editor's buffer: for each cell a head boundary newline, the source, a tail boundary newline
(the editor puts the cell's header and output strings on the boundaries). Its lines are the buffer's lines.

## The chunker

`Lang::Notebook` (`.ipynb`): each non-empty cell is chunked by its language (a code cell by the notebook's
`kernelspec.language`, markdown by Markdown, raw as text), the chunks and symbols are put in the view's offsets and lines, and a
chunk's FTS path and header say `file.ipynb#CELL-ID`. Outputs are not indexed. A file that is not a notebook reads as text.

## Saving

The hub writes a notebook the way every hub write goes: to a temporary file in the same folder, then a rename over the notebook. A
notebook that is a symbolic link is therefore replaced by a regular file with the same name; the file the link pointed at is not
changed. (Keep a notebook that must stay a link in the folder the link points into, or save it from a tool that follows links.)

Outputs are written the way nbformat's writer writes them: multiline text as a list of lines, one output object per output, keys
sorted. A cell that was not run in this session keeps the outputs the file had, byte for byte. A notebook file is read up to 32 MiB;
the outputs read from it go through the same limits as a kernel's (64 outputs and 1 MiB of text per cell, 16 MiB of images, 200
traceback entries, an output larger than 8 MiB shown as a line saying so).

## The buffer (Lisp)

`modules/lang/drgnx-notebook.el` (module `lang/notebook`) is the editor's side. A cell in the buffer is a head, the source and a
tail; the head and the tail are each one read-only newline carrying the text property `drgnx-cell` `(ID . head|tail)` and
`drgnx-cell-type`, so undo, kill and yank move cells as text, and the cell ranges are read back from the property (a binary
search over the cached ranges; a rescan walks the property's changes, never the text, after a quiet moment, never on a
keystroke). The chrome is overlays on the boundary characters: the head's `before-string` (the header strip) and the tail's
`after-string` (the output the hub built: `notebook-tail`, put as it came, its runs' roles as the faces
`drgnx-notebook-fg-ROLE`/`-bg-ROLE`, with `overlay-put`, which writes no undo entry, sets no modified flag and runs no change
function). A boundary that comes back by undo or yank has no overlay, and the rescan asks the hub for that cell's tail by id.

The hub calls it makes (`drgnx-notebook--call`): `notebook/open {path, text}`, `/sync {id, cells}` then `/execute {id, cells}`
(the cells to run), `/save {id, cells}`, `/kernels`, `/start {id, kernel}`, `/restart`, `/shutdown`, `/interrupt`, `/input`,
`/clear`, `/tail {id, cell}`, `/output {id, cell}`, `/view {id, kind}`, `/focus`, `/log {id, since?}`, `/close`; it listens to `notebook-tail`, `notebook-status` and `notebook-input-request`.

The header strip is a `before-string` on the head boundary (an `after-string` of a one-character head would land on the source's
first row, so the strip would have no row of its own); the output is an `after-string` on the tail boundary, ending in the newline
Lisp adds. The hub builds the head as it builds the tail, as **parts**, and the editor draws each as the part it is (below); it decides
nothing about a head.

**Tree-sitter** (`drgnx-notebook--sync-parsers`): one parser per language for the buffer, its included ranges the union of the
cells of that language (the notebook's language for code cells, `markdown` for markdown cells); the same rescan that finds the
boundaries moves the ranges. Font-lock comes from the languages' `LANG-ts-mode` settings, read once from a scratch buffer and
joined (`drgnx-notebook--setup-treesit`). **Order matters:** `treesit-major-mode-setup` deletes the buffer's overlays, so it runs
on the inserted text before the first rescan makes the chrome.

**Images**: a tail marks each image with one character (U+FFFC) and carries its output index, MIME type and size; Lisp fetches
`notebook/output` once per cell (the cache is dropped when the cell runs again) and draws PNG and JPEG as an `image` display
spec, a label until then.

## The card

On a graphical frame with Glitnir's blocks (`glitnir--block-vector` bound) each cell is a `ring` block (`glitnir-blocks` window
parameter, `drgnx-notebook--blocks-update`): START the head boundary, END one past the tail boundary, radius 10, `:beneath` `default`,
the rows' own fill carved by the corners. The fringes (16 px) are the card's side inset. The ring face is `drgnx-border-subtle`, the
selected cell's `drgnx-border-strong`, and `drgnx-focus-line` for the selected cell of the selected window. The parameter is a list
kept per focus state with markers, the same object while nothing changed; it is updated after a rescan, when the selection moves and
on the state store's `windows-changed` and `selected-changed` events (idle lane), and cleared with the buffer. The head has no overline on
a card. A block takes the rows whose start position lies in START..END, and a tail's `after-string` rows start where the next cell's
header does, so the output rows are outside the ring until Glitnir counts the overlay-string rows at END (an `after-string` stays: with
the output as the tail's `before-string` the cursor at the end of the source draws after the output, and the `cursor` property is not
honoured for a before-string).

## The views in Lisp

`drgnx-notebook-outline`, `drgnx-notebook-open-output` and `drgnx-notebook-kernel-log` ask `notebook/view {id, kind, cell?}` and get `{view}`.
The editor makes a buffer (`*Notebook outline: NAME*`, `*Notebook output: NAME CELL*`, `*Notebook log: NAME*`; asking again shows the one
there is) in `drgnx-notebook-outline-mode`, `-output-mode` or `-log-mode`, attaches it with `drgnx-view-patch-attach` (class `unshown`, a
twin per display class), registers its env (`drgnx-view-env-register`), and sends `view/close` when it is killed. Rows are the hub's; the
editor has registry commands for them, keys in the profiles: Go to Cell on the outline (the row's `drgnx-notebook-cell` property is the cell's id), Output: Later and Earlier Lines on the output
(`view/window {view, list: "lines", from}`, half a window, from the `drgnx-notebook-line` property of the rows shown). The faces are Lisp's:
`drgnx-notebook-prompt`, `-stale`, `-inverse`, the role faces and, from the hub's rows, `drgnx-notebook-cut` (the ▲ ▼ rows), `-error-row` (an error's rows, an error tint) and `-current-row` (the outline's row of the cell point is in: the selected row's look), all `:extend`, none with a colour of its own; a view's text carries them, never a colour. The editor sends `notebook/focus {id, cell?}` when the cell point is in changes (`drgnx-notebook--select-at`; no `cell` for none) and again after a reopen. The status line reads the rows' integer properties (`drgnx-notebook-more`, `-above`, `-below`, `-lost`), never their text. A view is asked for again, its
old id unregistered, when the notebook is opened again on a new hub (`drgnx-notebook--reask-views`), and killed with the notebook.

**The notebook's connection.** The hub keeps a notebook, its events and its views per connection, and `view/env` and `view/window` come on the
subscribed connection (`drgnx-view-env--send`). So every notebook call goes on `drgnx-hub--events` (`drgnx-notebook--call`,
`--call-sync`), never the call connection: a notebook opened on the call connection is refused on the events connection ("no open
notebook"), and its events and view rows would go to a connection nobody reads. No subscription yet is an error for the caller's
callback, which a first open treats as no answer and asks again at the next connect.

## A hub that came back

The hub keeps notebooks in memory, so a restarted hub holds none, and the ids of the old one mean nothing (the editor never builds or
parses an id; it keeps the one it was given). `drgnx-hub-connected-functions` runs `drgnx-notebook--reconnect-all`: each notebook
buffer that visits a file asks `notebook/open` by its path (no text: the file is the hub's), takes the new id (the buffer table, the
status, no kernel), forgets the tails' versions (the new hub counts from the start), then sends `notebook/sync` with its cells as they
are at the time the answer arrives and puts the tails the open returned. The buffer's text is never replaced, so unsaved edits stay and
are the hub's after the sync. An open the hub refuses leaves the buffer and its id as they are, with a message.

An open that got no answer because there was no hub, or it went away first (the error is this side's string; a refusal is the hub's
plist, asked for with `:full`), leaves the buffer a read-only notebook buffer holding the file's text, marked `drgnx-notebook--retry`;
the same hook asks that open again, with the text, at the next connect. Only a refusal turns the buffer into plain text.

## The hub's notebooks and kernels

`notebook/*` (the table in `hub.md`) is the editor's door; every method is the user's (an agent cannot start a kernel), and a kernel is
refused in a sealed session (`kernel::refuse_when_sealed`). The editor owns what the user types: it calls `notebook/open` (the buffer's
text, else the file; the answer carries the tails of the first 200 cells with output, within 1 MiB, and `more_tails`, how many cells
with output have none yet: `notebook/tail` gives those; cell sources over 8 MiB in all are refused), `notebook/sync` with all its cells when it wants the hub to have them, then `notebook/execute` with the cells to
run (their text becomes the notebook's first) and `notebook/save` (which takes the cells again when given). `notebook/start` starts the
kernel (the notebook's `metadata.kernelspec.name`, else its language's, else the name given); `notebook/restart` ends it (asked, its
process group killed after the grace) and starts a new one with a new connection file and key; `notebook/shutdown`,
`notebook/interrupt`, `notebook/input`, `notebook/clear`, `notebook/tail`, `notebook/output` (the whole output as nbformat objects)
and `notebook/close` are what they say.

**How the hub reaches a kernel.** Over ipc by default: the connection file (0600, in the session's 0700 folder) names socket files
beside it, and they go with the kernel (the hub removes any a kernel leaves; ipykernel leaves them). A kernel that cannot use ipc is
started once more over loopback tcp, and the error, if that fails too, names both attempts; a kernelspec can say it only works over
tcp (`"metadata": {"drgnx_transport": "tcp"}` in its `kernel.json`; `"ipc"` is the default and any other value makes the kernelspec
unusable). Only a start whose process ended before it made any socket counts as a refusal: a kernel that started and was not ready is
not tried again. Over tcp the hub claims a block of ports (`debug::ports`, held for the kernel's life), writes `127.0.0.1` and those
ports into the connection file, and before it connects to a port it asks `debug::ports::exclusively_owned` whether the kernel's own
process (or its children) listens there: a listener that is someone else's is an error naming the port, and nothing is sent to it.
A same-user process that binds the port after that check could share a listener that set SO_REUSEPORT and take its connections, so a
listener that set it is refused too (a second socket asks to bind the port with SO_REUSEPORT: the system grants that only when every
listener on it set the option, on Linux and macOS alike, and the socket is dropped at once), and the check is made again once the hub
is connected. A listener without the option cannot be joined, so a kernel that does not set it (ipykernel and libzmq do not) is safe
from that race. The HMAC key signs every message either way. The heartbeat channel is not used; the process's end is the death signal.

The hub sends the editor that opened a notebook these events, only for what changed:

- `notebook-tail`: a cell's tail, built whole (text, style runs as terminal face roles, images, `more_lines`, `version`, `stale`,
  `execution_count`) with the cell's head (below; `state` `idle`, `queued` or `running`); at most 20 a second per cell. The editor only puts what it is sent.
- `notebook-status`: `state` (`starting`, `idle`, `busy`, `dead`), the running `cell` and the length of the `queue`.
- `notebook-log`: `{id, seq}`, the kernel logged something that answers no cell (below); one is kept, the newest, until delivered.
- `notebook-input-request`: a kernel's question (`cell`, `request`, `prompt`, `password`); answer it with `notebook/input`.

A cell is done when its `execute_reply` and its `idle` status have both come (they travel on different sockets). An error aborts the
cells queued behind it (shown "aborted"), an interrupt or a restart cancels them ("cancelled"). Everything a kernel sends is held under
the limits in the output model: 64 outputs and 1 MiB of text per cell, 16 MiB of images, a message of more than 16 MiB is a note, a flood
(64 MiB unread, or 1000 messages that do not verify in 10 s) kills the kernel.

**The head.** Each tail carries a `head`: `text` (the plain `[3]  python`, for titles), `state` and `parts`, each `{role, text, chip?,
action?}`: a code cell's are `run` (the button: `action` `run`, or `stop` while the cell is queued or running; no text), `count`
(`[3]`, `[ ]`, or `[*]` while queued or running) and `language` (the kernelspec's or `code`, at most 64 characters); a markdown or raw
cell's is `kind`. `chip` says which chip the text is in, `quiet`, or `accent` for the count while the cell is queued or running. The
editor draws the button with the icon `play` (`square` for `stop`; a click runs the cell or interrupts the kernel) and each chip with
`drgnx-kit-chip-neutral-soft` or `drgnx-kit-chip-accent-soft`, in that order, and a cell with no head yet (new) shows its type as a quiet chip. On the
**selected cell** the editor adds a right-aligned toolbar of icons, each a registry command (`drgnx-notebook--tools`): `chevron-up`
Move Cell Up, `chevron-down` Move Cell Down, `trash-2` Delete Cell and `ellipsis` Cell Menu (a choice of copy, cut, paste, add
above, split, merge, change type, clear outputs, run above or below); the header is built again when the selection moves.
The add-cell buttons are under the selected cell's output. The picker for `notebook/kernels` lists the skipped kernelspecs with
their reasons and refuses one. The notebook ids are the hub's to make (never parsed or built here), every method is checked against the
buffer's connection, and a notebook ends with that connection.

## The views

A notebook had Sjá views the hub built (`notebook/views.rs`, switched off in the ratatoskr split and deleted): the editor only inserts the rows and binds keys, as for any hub-fed
view. `notebook/view {id, kind}` names the view of that kind for a notebook the connection owns (`{view}`); the editor then sends
`view/env` for it, gets `view-patch` events, and ends it with `view/close`. A view is rebuilt when the notebook changes (a tail, the
kernel's state, `notebook/sync`, `execute`, `save`, `clear`), at most once in 100 ms, and only while the editor shows it in some
display class; a closed notebook, or a gone connection, forgets its views. Nobody but the connection that opened a notebook can ask
for its views.

- **The cell outline** (`kind: "outline"`, view `notebook-outline:ID`): one row per cell, key `cell:CELLID`, text
  `INDEX  type  [n]  first line  state` (`[*]` while queued or running, `[ ]` before a run, nothing for a markdown or raw cell; the
  state word `queued`, `running`, `error`, `aborted` or `cancelled` ends the row). The whole row carries the text property
  `drgnx-notebook-cell` (the cell's id): selecting a row jumps to that cell. The first line is the first one with anything on it,
  without control or direction-changing characters, cut at 80 characters. It shows the cells as the hub has them, which are the
  editor's as of its last `notebook/sync`, `execute` or `save`. At most 2000 cells are listed; a last row `more`, text
  `more: N cells are not listed`, carries N as the property `drgnx-notebook-more`. The type is a chip (`drgnx-kit-chip-neutral-soft`) and so is the
  state word: `running` `drgnx-kit-chip-accent-soft`, `queued` `drgnx-kit-chip-neutral-soft`, `error` `drgnx-kit-chip-error-soft`, `aborted` and `cancelled`
  `drgnx-kit-chip-warn-soft`; the padding after a chip is not in it. **The current cell:** the editor sends `notebook/focus {id, cell?}` when the
  cell it is in changes (no `cell`: it is in none, such as in a view); the row of that cell then carries the property
  `drgnx-notebook-current` (`true`) and, under its other faces, the face `drgnx-notebook-current-row` over the whole row, for the editor to
  draw as the selected row. Other faces: `shadow`, `drgnx-notebook-prompt`, `drgnx-notebook-stale` (the output is the file's own).
- **The full output of one cell** (`kind: "output", cell: ID`, view `notebook-output:ID#N`, N the view's number among at most 16 a
  notebook has; asking again for the same cell gives the same view, `view/close` frees the number): the lines of the cell's output as
  the hub holds them (within the output limits: 1 MiB of text, 64 outputs, a cut says so on a last line), at most 1000 lines at a
  time. Rows `l:I` carry `drgnx-notebook-cell` and `drgnx-notebook-line` (the 1-based line); a row `above` and one `below` count the
  lines outside the window: `▲ N lines above   M-p earlier lines` and `▼ N lines below   M-n later lines` (N is also the property
  `drgnx-notebook-above` or `-below`; the whole row has the face `drgnx-notebook-cut`, the key is a `drgnx-kit-chip-neutral-soft` chip; the
  keys in the text are the default bindings, the hub does not know the user's). The editor moves the window with `view/window {view, list: "lines", from}` (0-based line) and the hub
  builds the rows again; a `from` past the end comes back to the last line. Text carries the terminal roles as faces
  (`drgnx-notebook-fg-NAME`, `drgnx-notebook-bg-NAME`, `bold`, `italic`, `underline`, `drgnx-notebook-inverse`), never colours. An
  image is a row `[image/png image, WxH: save output as file]` and is never drawn; a kernel's SVG is never rendered (its row says
  so, as the inline output does). The lines of an error output (its `ENAME: EVALUE` line and its traceback, an empty line as one
  space) have the face `drgnx-notebook-error-row` over the whole row, under the text's own faces: the error tint, never a solid block.
  While the cell runs the hub copies its output into the notebook once a second, and with every tail while a
  full-output view of the cell is open (a view asked for later gets it at the next tick), so the view follows what the cell prints.
- **The kernel log** (`kind: "log"`, view `notebook-log:ID`): what the kernel sends that answers no cell: a message with an empty
  parent header (its own logging) or one whose request the hub no longer tracks (another client's). They never reach a cell. The hub
  keeps the last 500 entries (a `stream`'s or an `error`'s text, cut at 4096 characters; any other message type is an entry with no
  text) across the kernel's restarts. One row per line of an entry, keys `e:SEQ:K`, text `TYPE  line` (the lines of an entry under
  its type, at most 8, each cut at 400 characters, the rest counted `(N more lines)`), the property `drgnx-notebook-log` (the entry's
  number); a first row `lost  N earlier entries` (property `drgnx-notebook-lost` N) says how many earlier entries were dropped. The type is a
  chip, `drgnx-kit-chip-neutral-soft` (`drgnx-kit-chip-error-soft` for an `error`), and every line of an `error` entry has `drgnx-notebook-error-row`.
  `notebook/log {id, since?}` returns the same as data:
  `{entries: [{seq, type, text}], next?, remaining?, lost}` for the entries after `since` (the `seq` of the last entry
  of a former answer, or of the `notebook-log` event), a page of `limit` (default 100, at most 500) at a time: `next` is
  the cursor of the next page (missing at the end) and `remaining` how many entries follow; `lost` counts the entries
  after `since` the hub no longer holds.

**Bounds of the views** (design bounds, none a security limit; what a kernel sends is held under the output limits above): the
outline lists at most 2000 cells; a notebook has at most 16 full-output views, each built 1000 lines at a time; the kernel log holds
the last 500 entries, each cut at 4096 characters, and its view shows at most 8 lines of an entry, each cut at 400 characters.
