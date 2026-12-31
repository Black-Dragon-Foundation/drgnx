# The clipboard's pieces (`skra::pieces`)

A piece is a text that the user copied, cut or killed, or that came in with a paste from another program. `PieceLog` keeps
the list of the pieces and their files. It is the one writer of both, and it belongs to one thread that may wait for the
disk. The user is the only reader: no agent, extension or wire method gets a piece.

## One piece

Each piece has an id that is used once: 12 random bytes of the program's run and a number. Its state is one of `Kept`
(the limits can take it), `Pinned` (only the user can take it) and `Gone` (with the reason: you, age or size).
`PieceState::transition` is the only way from one state to another, and `Gone` has no way out. A deleted piece that is
brought back is a new piece with a new id, at its old place, with its name and its pin.

No text is in the list twice. A copy of a known text gives its piece a new use (time, place) and puts it on top. A paste
of a known text changes the time only: it is the editor's own clipboard that comes back, and it says nothing about where
the text is from or if the disk may have it.

`Keep::Memory` is for a text that the disk may not have, or not yet: a copy from a file that git ignores, or from a file
whose private state nobody knows. `PieceLog::keep` writes it when the answer is that it is not private.

## The files

The folder (`<state>/text-history/pieces`, mode 0700) has a `lock` and the parts `00000001.pieces` and on (mode 0600),
each about 4 MB. A larger piece has a part of its own. A part is a sequence of frames, as in the journal
([streams](streams.md#format)). The first is the head (`drgnx-pieces`, the version, the number of the part). The others are
records:

| Kind | Record | Fields |
|---|---|---|
| 1 | `Added` | id, use, text |
| 2 | `Top` | id, use |
| 3 | `Gone` | id, why |
| 4, 5 | `Pinned`, `Unpinned` | id |
| 6 | `Named` | id, name (empty: no name) |

A use is the time, how the text was taken, where it is from, and the bytes that each cursor gave. A record of an unknown
kind is skipped and kept. A new kind that holds text of the user needs a new version, because an older drgnx could not
delete it. A log of a higher version is not read and not written.

A new record goes to the end of the last part, with one sync. These rules keep a deleted text deleted:

1. An id has one `Added` record, ever.
2. **The user deletes a piece.** Each part with its text or one of its names is written again without them. An earlier
   piece with the same text, which a limit took, goes in the same step. Only then the delete answers. When it fails, the
   piece stays in the list and the error says why.
3. **A limit takes a piece.** The log gets a `Gone` record. A part is written again when half of it is dead; the last part
   only when it has more than 64 KB of dead bytes. A start takes each text above its age out of the files at once. A
   `Gone` record leaves its part only when no part has the text of that id, else the piece would come back.

A part is written again in four steps: write `N.new`, sync it, rename it over the part, sync the folder. All new files of
one delete are whole before the first rename, so a full disk changes nothing. A crash leaves the old part or the new one.

## The limits

1,000 pieces, 64 MB of text and 30 days since the last use; one piece has at most 16 MB. They are looked at when a piece
comes, when they change, and at a start. There is no timer. A pinned piece has no age and no limit takes it, but it counts.
The newest piece stays also when the pinned ones alone are above a limit.

## When the disk does not take a piece

The list always has it, and `PieceLog::no_disk` says why the disk has not:

- `Trouble`: a write failed, for example on a full disk. The records wait in memory, and the next write begins with them.
- `OtherProgram`: another drgnx has the lock. This one keeps its pieces in memory until it ends.
- `Newer`: a newer drgnx wrote the log.

At a start a half-written record at the end of a part is cut off (`cut_bytes` says how much), and a left `N.new` is removed.

## The owner in the editor (`app/src/clipboard/owner.rs`)

`Pieces` is the one list for all windows and projects. Each act of the user goes in by one door, `Pieces::take`. The log is
on a thread of its own (`app:pieces`), and the UI thread never waits for it:

1. An act goes to the thread with a number. The thread does the acts in their order.
2. The answer has the number and the whole list after that act. `Msg::Pieces` wakes the UI thread for it.
3. `Pieces::rows` is the list of the last answer, with the acts that have no answer yet done on top. So a copy shows in the
   same frame. When a copy has a text that the list knows, both rows show until the answer, for some milliseconds.

There is no second list that could drift from the log. A copy that is made before the log is read goes on top of it.

**Private or not.** A copy says if its file is normal, ignored by git, or denied. When that is not known, the piece is in
memory (`Keep::Memory`), and `Act::Answered` brings the word: the log writes it, leaves it in memory, or takes it out. A
denied text is never sent to the thread, and neither is one above the limit of one piece. While the clipboard has such a
text, `Pieces::not_kept` says it.

**A delete** leaves the row in the list until the disk has it out of its bytes. Then the text is in memory for the view of
that window only, and `Act::BringBack` makes a new piece of it. The end of the view drops it. When the delete fails, the
piece stays, and `Pieces::could_not_delete` says why.

**The pause** is for the whole editor and ends with it. It takes no new text. A delete and a use of a piece go on.

The settings `clipboard.pieces`, `clipboard.days` and `clipboard.limit-mib` are the limits; a change counts at once. At the
end of the editor the run loop waits for the acts that are left (`App::end_pieces`).

## How a text gets to the pieces (`app/src/clipboard/copies.rs`)

**A copy or a cut** goes to the clipboard and to the pieces in the same turn. Two questions about its file have two answers:

- *May the disk have the text?* The hub is asked for each copy (`files/private`), off the UI thread. The piece is in memory
  until the word comes. With no word it waits for the question of the next copy or of the next connection.
- *Does the text on the clipboard get the mark of a secret?* This cannot wait. It goes by the hub's last word for the open file,
  and before the first one by the file's name (`stig::secret::named`). A new word is for the next copy.

A copy from the list of kept texts goes the same way, as a text of its file (`App::copied_text`).

**A kill** (`edit.kill-*`, the Emacs keys) does not touch the clipboard, but the next `edit.paste` takes it. Kills one after
the other at the same place are one text: each makes a new piece with all of it, and the one before goes. The hub is asked
when something else follows the last of them.

**Which is newer, the kill or the clipboard?** A copy of this editor ends the kill. For other programs the desktop says that
there is a new offer (`ShellEvent::Selection`), but it says so also when a window gets the keyboard and nothing was copied. So:

1. At a kill, what another program has on the clipboard is read on a thread, and only its hash is kept.
2. With no new offer since the kill, a paste takes the kill and reads nothing.
3. With one, the paste reads the clipboard and compares. The same hash: the kill is newer. Another one: the kill is over.

A platform whose shell does not send this event must send it when its clipboard is built, else the kill stays the newest.

**The text of another program** is read when the user pastes, when the Clipboard opens, and with the setting
`clipboard.outside` at each new offer. A text with the mark of a secret is not read, except for a paste. A text that goes into
a secret file makes no piece. A text that is pasted into a file has no word for the disk of its own: the hub is asked about
that file, as for a copy from it, and the piece is in memory until the word comes. A text that was in the list before goes by
that file too: after a paste into a private file it is no piece any more, and after one into a file that git ignores it is in
memory only. One with a pin stays. In the pause only a paste reads.

**What a text holds** is judged at the one door, `Pieces::take`: a text in which `stig::secret::content` finds a key or a
token is `NotKept::Secret`, whatever its file.

**A deleted piece** also leaves the clipboard, when this editor put its text there, and it is not the next kill any more.

## A one-line field

`app/src/field_edit.rs` is the one place that takes the edit commands for every field (the palette, the filters of the
views, the names): the keys come through `App::field_edit_key`, a chord or a menu row through `App::run_id`. A field's
value, cursor, selection and undo steps are `mynd`'s (`field.rs`, with the moves in `line.rs`), keyed by the value, so a
value that the program wrote since has its cursor at the end and no steps. The pointer finds a place in a field by the
stops that the last frame drew (`layout::Layout::stops`).

- **Paste** takes what a paste into a file takes (the chosen piece, a newer kill, else the clipboard) as one line
  (`one_line`, `FIELD_MAX` characters). Another program's text is read on a thread, and goes in only while the same field
  has the keys. It is a piece as any pasted text of another program.
- **Copy and cut** go by `App::copied_field`, with the origin "a field": the piece is in memory only, because nothing says
  that the disk may have the text. The field of the page that deletes a text is private: what it copies has the mark of a
  secret and is no piece, and what is pasted into it is no piece.

## The view (`app/src/clipboard/`)

The Clipboard is a page of the workbench (`Ref::Page`, kind `clipboard`). A window has at most one; another window has its
own, with its own search and filter, over the one list of pieces. Its parts:

| File | What it has |
|---|---|
| `rows.rs` | What a row is, made of a piece or of a deletion; the filters and the search. No UI. |
| `page.rs` | The models of the page and its document (Rust, never Luau: a chrome part cannot read a piece). |
| `view.rs` | `Views`: what the user chose in each view. `App::sync_clipboard` brings what is drawn to the pieces of now. |
| `target.rs` | Where a paste goes: the text that had the keys last, one for each window. |
| `act.rs` | The commands `clipboard.*` and `history.pause`, and the keys of the view. |
| `marks.rs` | The marks of a window, and `App::goes`: what a paste puts in. |
| `change.rs` | A pin, a name and an edited text. |
| `closed.rs` | The deletions of the files that are not open. |
| `copies.rs` | `Copies`: how copies, kills and the texts of other programs reach the pieces, the last kill and the last paste. |
| `small.rs`, `small_page.rs` | The small list over a text, and what it draws. |

`App::sync_clipboard` runs at the end of each turn, and before each command of the view. It compares numbers (the revision
of the pieces, of the deletions, of the words) and does nothing when none changed. There is no timer. A search through more
than 256 KiB of text, and the text of a large piece, are made on a thread of their own; `Msg::Clipboard` says that one is
ready, and an Enter waits for it.

**Deletions** are read, never handed over. Those of an open text are in its undo steps (`Document::deletions`); those of a
closed file are in its history (`closed.rs`: `skjal::deletions_of`, on a thread of its own). All files are read when the first
view opens. A file is read again when its text closes and when its history goes. With no view open nothing is kept. They are
not pieces: a delete never touches the clipboard. What came from the disk, and the choice "Keep mine", are no deletions of
the user. A text with a secret inside is no row, and a file with the name of a secret has none. When the hub says that a file
is private, its history goes and so do its rows.

A deletion is not deleted alone: it is a part of the history. The row says so, and the link `Delete it everywhere…` opens the
page of [history.md](history.md) (`clipboard.delete-everywhere`).

**The selection is an id, not a row number,** so a new piece does not move it. Only while the text of another program is
still read after the open, and the user did nothing yet, the newest row is selected (`View::opened`).

**The preview** in the target is no change of its text (`mynd::Documents::show_preview`). When the text at its place changed
since, Enter pastes nothing and the view says so.

**The text of the piece** is a view on a part of a file (`line_numbers_from`): it has the smaller letters of the code in a
list, and a line that does not fit ends in dots. In a tile that is 720 wide and 420 high or more it is below the list. In a
smaller one it takes the place of the list, with a way back and a ring that says that it has the keys.

**A question** (`Asks`: a pinned piece, all pieces, or an edit goes) says what goes and if there is a way back. It takes the
keys to the answer that changes nothing, so Enter changes nothing. The arrows and Tab go to the other one.

**A click** waits in `Views::presses` until the turn, because a paste needs the token of a thread that may wait. A click that
came before a key is done before it.

**Privacy.** No type of the page is exposed to Luau, no command of the view is one for agents, and the rows and the text of
a piece are `user_only` in the agent API.

## Marks, and changes of a piece (`marks.rs`, `change.rs`)

**The marks** belong to the window (`Views::marks`), not to a view, so they stay when the Clipboard closes. They are ids of rows;
a row that goes takes its mark with it. `App::goes` is the one answer to "what does a paste put in": the text that is edited,
else the marked rows, else the selected one. The paste, the preview, the copy and the words of the button ask it. The small list
pastes one marked row at a time and counts those that are done.

**A pin or a name of a deletion** makes a piece of it first (`App::keep_piece`), because a deletion is only in the history of
its file. The clipboard stays as it is.

**An edit** is a document with no file and no journal (`View::edit`), so nothing of it is on the disk before it is a piece. While
it has the keys, the keymap has the flag `clipboardEdit` in the place of `clipboard`: all keys are those of a text, but
`Ctrl+Enter` and `Esc`. The edit ends with a paste, with Esc, when another row is selected, or with the view. Only Esc drops a
changed text, and it asks first (`Asks::Edit`), because the text is nowhere else. The disk may have the result only when it may
have the piece that it was made of.

## The small list (`app/src/clipboard/small.rs`, `small_page.rs`)

`edit.paste-older` opens a Clipboard view over the text of a window. It is one of `Views` too, with the number `small_of(os)`
in the place of a tab, so its rows, its search, its preview and its acts are the ones of the view. What is different:

- It is a document of its own over the window (`ChromeDocs::open_small`), at the row of the cursor: above it, or in the lower
  right corner of the pane when there is no room. It is an overlay, so the end of it gives the focus back.
- Its rows are in the order of the time, with no headings, and it starts at the second one: the first one is what a paste
  takes.
- While the text of another program is on its way (`View::opened`), no row is final: it shows no preview, and an Enter waits.
- Each command that is not one of the list closes it before it runs (`App::small_for`). It does not open over the palette.

**The last paste** (`Copies::pasted`) is there until something else is done: any other command, or a change of the text or of
its cursors. `clipboard.replace` and `edit.yank-older` undo it and paste, and do nothing when it does not stand any more.

**`edit.yank-older`** is a command of its own, because a keymap does not know which profile it is. Directly after a paste it
puts the next older piece in, and the list is passive: it has no keys, and goes at the next command, click or Esc
(`App::end_yanks`). The piece is then what the next pastes take (`Copies::chosen`), until a copy, a kill or a new offer.

**The indent of a place** (`mynd::Documents::fitted`): the lines after the first one move so that the piece stands at the
indent of the line of each cursor. The preview, the paste and `edit.paste-indented` use the one function.

**The scenes** (`drgnx scene`, `app/src/scene/clipboard.rs`) make the pieces by hand (`Pieces::hold_made`) and give the view
real keys. The end of a name is the theme, and each scene can be drawn in each one. `clipboard-`, `-narrow-`, `-empty-` and
`-deleted-` (the keys on a filter) are drawn by the tests in all three, the others in one:
a search with marked words, the text in the place of the list (`text`), and each state: `nohit`, `secret`, `large`,
`asked` (not known yet if the file is private), `ignored` (git ignores the file), `failed` (could not be deleted), `asks` (a
pinned piece), `full` (the disk), `other` (another drgnx has the log), `newer` (a newer drgnx wrote it), `alone` (no text for
a paste), `many` (1,000 pieces), `on` (empty, with the switch for outside copies on), `nodeleted`, `nocopied`, `nooutside`
and `nohere` (a filter with no row), `heredeleted` (two filters with no row), `deletednohit` (a search with no hit in the deletions), `undo` (a deletion of the open
file, which cannot go), `open` (a narrow tile with its filters and its `…` open), `here` (a narrow tile that shows only this
project), `medium` (450 wide: two rows of choices), `low` (300 high, below the file: no text below the list), `bottom` (the
preview at the lower edge of the file's pane), `long` (a piece of 24 lines, more than the list's text and the preview show),
`rtl` (a line from right to left that is cut), `readonly` (the file takes no paste) and `name` (a long file name on the
button).

The scenes of the small list start with `small`: `small` (as the approved picture), `smalllines` (a piece of several lines),
`smallreplace` (directly after a paste), `smallwait` (an Enter that waits for another program), `smalldeleted`, `smallpinned`,
`smallasks`, `smallnohit`, `smallsearch`, `smallindent`, `smalllow` (no room over the row of the cursor), `smallfield` (over a
field) and `smallyank` (`M-y` directly after a paste).

Marks and changes: `marks` (three marks for three cursors, as the approved picture), `unequal` (two marks, one cursor),
`pinned`, `naming` (the field for a name), `edit` and `narrowedit` (the text of a piece is edited), `editasks` and
`narroweditasks` (the question before an edit is dropped), `smallmarks` (the small list starts at the first of three marks) and
`smallnaming`.
