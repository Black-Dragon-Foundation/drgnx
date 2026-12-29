# The editor's text (`vefr`)

`crates/core/vefr` holds the text of one document. It is a pure model: no thread, no store, and no I/O except the open
of a mapped file (through `eitri`). It runs on the UI thread, so nothing in it waits.

## The buffer

`vefr::Buffer` is a rope plus the bookkeeping of its edits.

- **Positions are chars** everywhere (the events of `skra` use chars too). `len_chars`, `len_bytes` and `lines` give the
  size; `char_to_byte` and `line_of_char` convert; `slice(chars)` gives the text.
- **The rope** is on the text tree (`vefr/src/text_tree.rs`): a B+ tree whose nodes are shared between copies, so a
  copy of the text costs one counter. An entry of a leaf is a byte range of the mapped file (no RAM for text that no
  edit touched) or a page of typed text. Pages have fixed sizes (256, 512, 1,024 or 2,048 bytes), so freed pages are
  used again. An edit changes a page in place; if a copy holds the page, only the page and its path are copied. A full
  page gives text to a neighbour page before it becomes more pages. A long text that is loaded fills each page to 15/16,
  so the first edits cut no page. One thread makes these pages: glibc gives a freed block back only to the arena that made
  it, and the thread that edits cannot use the arenas of worker threads. An entry never splits a UTF-8 sequence. Each node
  holds the bytes, chars and newlines of its children in three flat arrays.
- **Huge files:** `Buffer::open_mapped(path)` maps the file read-only (`memmap2`, opened through `eitri`) and keeps the
  map as the base. The first 1,000 edits to a 64 MiB file copy under 1 MiB of it. A truncation under the map (SIGBUS) or
  a write in place (inotify on Linux; the length and time elsewhere) is a `Conflict` on the next read or edit, never a
  crash. The SIGBUS guard reads the system page size once (`sysconf`) before its handler is installed, keeps `errno` as
  it found it, and every caller of `install_guard` gets the install outcome, not only the first.
- **The index of a mapped file:** `Rope::first_paint` indexes the start of the file; `Rope::index_rest` indexes the
  rest on several threads. Between the two, the indexed part can be edited, and `is_pending` says that the lengths and
  the number of lines are not final. An edit past the indexed part is `Kind::Unavailable`.

## Stamps, emit and apply

`Buffer::apply(Edit { at, del, ins }, Stamp { writer, seq })` replaces `del` chars at `at` with `ins`. It returns an
`Applied`: the stamp, the edit, the text it removed (what `skra`'s `Delete` carries) and the buffer's local version,
which counts the applied edits. An edit past the end is `Kind::Invalid` and changes nothing. Applying the emitted edits
to a copy in order gives the same text.

## Anchors across versions

`Buffer::anchor(at, bias)` takes an anchor at the buffer's version now; `resolve(&anchor)` gives its char offset now.
The buffer keeps its last `ANCHOR_WINDOW` (4096) edits as `(at, del, ins_len)`, 24 bytes each, and moves the anchor
through the edits made since.

- An edit before the anchor moves it by the edit's size change; an edit after it does not.
- An anchor at the start of a deleted range, inside it, or at its end goes to the range's start.
- At an insertion point, `Bias::Left` stays before the new text and `Bias::Right` moves after it.
- An anchor older than the window is `Kind::Conflict`, never a wrong position: the caller takes a new anchor through
  the hub. An anchor from a version the buffer has not reached is `Kind::Invalid`.
- `Buffer::edits_since` gives the edits since a version, so that a thousand places are moved in one walk.

The window is keyed by the local version, so an old anchor is a miss and never a stale answer.

`reads()` is the number of pieces of text (pages, parts of a mapped file) that the thread has read. A test takes it before and
after a key press: the difference may not grow with the length of the file.

## Compare and merge

`hlidskjalf::compare::compare(a, b)` is the line diff of two texts: the `Hunk`s (line ranges `a` of the first text that
became `b` of the second), by the shortest edit script. Equal texts have none. A line that only one of the texts has is
taken out before the search, so a large file that is written new costs one pass. The search among the same lines in another
order has a bound of steps (`compare::WORK`), and no clock: the same two texts give the same hunks on each machine. A stretch
that the search does not end in the bound is one coarse hunk. A merge with a coarse hunk says so (`Merge3::coarse`): where
the other side changed something in it too, it is a conflict and not a merge.

`hlidskjalf::merge3::merge3(base, ours, theirs)` walks the base. A stretch that no side changed is `Same`. A stretch that
one side changed, or that both changed to the same text, is `Clean` (with the side). Changes that overlap or touch and
differ are one `Conflict`, and the result holds git's diff3 markers for it (`<<<<<<< ours`, the base after
`||||||| base`, `=======`, `>>>>>>> theirs`).

The markers are text in a document, so a hand edit can move or end a conflict. `conflicts(text)` finds the marker
regions in the text as it is now (char ranges), and `take(text, n, side)` is the one `vefr::Edit` that replaces conflict
`n` with ours, theirs or both. A conflict whose markers are gone is refused (`Kind::Refused`). The edit goes through the
document's one writer, so a take is one undo step.

## Measured

`cargo bench -p vefr --bench vefr_huge` (through `drgnx-check.sh`, `measure=vefr_huge`) opens a 1 GiB file and makes
10,000 edits; it writes a `vag::Report` with the open time, the edits' time and the PSS. The numbers are recorded, not a
bar.

`cargo bench -p spor --bench text_tree -- ROW` measures the trees under the text and under a merge: `memory` (the heap
of 100 MB through 1M random edits), `far-edit` (one insert far into a 2 GB mapped file), `open` (first paint, full
index, first edit near the screen), `regex` (the search over the buffer's runs against flat text), `merge` (the recorded
traces) and `display` (the rows of 1M lines with wrap on). It uses public calls only, so it compares one tree with
another. The job pack's `bench-text` stage runs every row on the timing lane.
