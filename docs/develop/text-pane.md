# The text pane

A file's tab shows the file's text with line numbers and syntax colour ([read a file](../guide/reading-files.md)), and
the user types in it ([type in a file](../guide/typing.md)).

## Who owns what

| State | Owner | Writer |
|---|---|---|
| which files the tabs show, and each tab's place | the table in `app/src/pane.rs` | the UI thread |
| a file's text, its views, their scroll and cursors | `mynd::DocStore` | `DocStore` |
| a file's colours | one `skuggsja::Highlighter` for each document, in `mynd` | the draw of a view |
| the grammars | loaded once, on a thread (`App::load_grammars`) | nothing: read only |
| the text that is not saved, and its undo steps | the document's journal and `skjal::History` | `DocStore` |
| the text that an input method composes | the view's `Editing` (`crates/ui/mynd/src/view/edit.rs`) | the UI thread |
| the files whose text came back and that no tab shows yet | `Unsaved` (`app/src/unsaved.rs`) | the UI thread |

`App::sync_panes` makes the table match the tabs after each change of the workbench. A tab's place is the document
`source:<tab>`; `app/chrome/window.luau` embeds the place of the group's active tab.

## Reading a file

The thread that draws never reads a file. Each read has its own thread, so a folder that does not answer stops no
other file, and the tab of such a file closes as any other. Only the files of the tabs that show are read. The answer
goes to the UI thread through a channel, and `Msg::Pane` wakes it. An answer for a file that no tab shows now is
dropped.

The links of the path are followed on the reading thread; the tab keeps its path as its name. A file of at most 64 MB
is read into memory (`skjal::Document::view_bytes`), so no file stays open for it. A larger one is mapped
(`Document::view_file`). A file with a zero byte in its first 8 KiB is not text, and no more of it is read.

## Keys and the pointer

`app/src/nav.rs` holds the view commands, `app/src/cursor.rs` the cursor, selection and copy commands, and
`app/src/edit.rs` the commands that change the text. They act on the view that has the focus, else on the file that shows
in the focused group.

| Command | VS Code | Emacs |
|---|---|---|
| `cursor.up`, `cursor.down` | `up`, `down` | `up`, `down`, `C-p`, `C-n` |
| `cursor.left`, `cursor.right` | `left`, `right` | `left`, `right`, `C-b`, `C-f` |
| `cursor.word-left`, `cursor.word-right` | `ctrl+left`, `ctrl+right` | `M-b`, `M-f` |
| `cursor.line-start`, `cursor.line-end` | `home`, `end` | `home`, `end`, `C-a`, `C-e` |
| `cursor.doc-start`, `cursor.doc-end` | `ctrl+home`, `ctrl+end` | `M-<`, `M->` |
| `cursor.page-up`, `cursor.page-down` | `pageup`, `pagedown` | `pageup`, `pagedown`, `M-v`, `C-v` |
| `select.*` of each | the same with `shift` | the same with `shift` (the ends of the file: `C-S-home`, `C-S-end`) |
| `select.all` | `ctrl+a` | no key: `C-x h` needs two |
| `select.set-mark` | no key | `C-SPC` |
| `edit.copy` | `ctrl+c` | `M-w` |
| `view.scroll-up`, `view.scroll-down` | `ctrl+up`, `ctrl+down` | no key |
| `view.page-up`, `view.page-down`, `view.top`, `view.bottom` | no key | no key |
| `view.goto-line` | `ctrl+g` | `M-g g` |
| `view.keep` | `ctrl+k enter` | no key |
| `edit.newline` | `enter`, `shift+enter` | `RET` |
| `edit.delete-backward`, `edit.delete-forward` | `backspace`, `delete` | `backspace`; `delete`, `C-d` |
| `edit.cut`, `edit.paste` | `ctrl+x`, `ctrl+v` | `C-w`, `C-y` |
| `edit.undo`, `edit.redo` | `ctrl+z`; `ctrl+y`, `ctrl+shift+z` | `C-/`, `C-x u`; `C-?` |
| `file.save` | `ctrl+s` | `C-x C-s` |

A chord of two keys waits for its second key in `App::chord` (a `lykill::Session` for the window that has the keys). The
next key looks at the time: after 2 seconds the first key counts for nothing. No timer runs.

The editor uses the `vscode` profile; nothing in it chooses the other one yet.

The rows of the view and the cursor have `when = "fileView"`: they work when no field takes the keys. The rows that change
text have `when = "fileText"`: the focus is in the text. A focused list takes its own keys first.

`view.goto-line` with no number opens quick open with `:` typed; `:42` shows one row, "Go to line 42"
(`app/src/quick.rs`, `quick_sync`).

The caret of a view that only reads does not blink, so it takes no timer. The UI thread has no runtime: the engine's
clock sleeps on the engine's pool (`app/src/displays.rs`, `UiClock`).

A file that fits its view has no scroll bar. A key that would change a text that takes no edit says why, one time for each
tab (`App::refuse_edit`).

## The cursor and the selection

Each view has its own cursors and selections (the view's in the document store), so two panes on one file keep two sets. The
moves are in `crates/ui/mynd/src/view/motion.rs`:

- A step is one grapheme. A line ends before its `\r`. A move never goes past the last line that is drawn.
- Up and Down keep the column that the first of them started at, counted in the cells that the user sees (a tab is up
  to 4, a wide character 2). Any other move and a press forget it. Up on the first line goes to the start of the text,
  Down on the last to its end. Page Up and Down move the cursor and the text by one page.
- A move by words skips blanks, then a run of letters, digits and `_`, or of other signs.
- A move without `shift` ends a selection; Left and Right put the cursor at its start or end.
- The view follows the cursor, down and to the side. The wheel and the thumb do not move the cursor: the next cursor
  key brings the view back to it.
- A file that is read again after it changed on the disk keeps the cursor's line and column, and no selection.
- Copy puts the selected text on the clipboard. With nothing selected it does nothing.
- One copy takes at most 8 MiB. A larger selection is refused with a notice that gives its size. The frame thread makes
  the text and the clipboard takes the bytes at once, so there is no later moment to read a large file.

The pointer acts at the press, not at the release. A press puts the cursor, a second press in the same place within
500 ms selects the word, a third the line. A drag selects from there by the same unit. A drag beyond the top or bottom
edge scrolls one line for each frame callback (`App::drag_tick`), so it takes no timer, and it stops at the ends of the
text; beyond a side edge the view follows the selection along a long line. The release, a leave of the pointer and the
close of the window or view end the drag. A move changes its own window only.

## Several cursors

A view has a list of cursors (`skjal::Sel`), and the first of the list is the main one: the newest. The view, the status
bar and an input method follow the main one only. `crates/ui/mynd/src/view/many.rs` makes them.

- Every move, selection, delete and insert acts at each cursor. The edits of one command are one step of the journal and one
  undo, and the undo gives all the cursors back.
- Cursors that meet, and selections that overlap, become one (`skjal::join`).
- A view has at most 10,000 cursors (`skjal::CURSORS_MOST`): `Documents::set_cursors` refuses more, whoever asks.
- Each cursor keeps the column that it wants for Up and Down.
- `cursor.next-match` with nothing selected selects the word, and then looks for whole words only. With a selection it looks
  for that text as it is. In a file above 256 KiB the look runs on a thread of its own (`app/src/matches.rs`). What it found
  counts only while the text and the cursors are the same; the same keys that come meanwhile wait for it.
- `alt` and a click on a cursor removes it. The last one stays.
- A drag with `alt+shift` selects a column: one selection for each row that reaches the column.
- `cursor.undo` takes back the last change of the cursors, 50 of them. An edit ends that.
- A copy keeps one part for each cursor. A paste gives one part to each cursor when the counts are the same (parts of our
  own copy, or the lines of a text of another program), else each cursor gets all of it.
- `skjal::CURSORS_MOST` (10,000) is the limit. A command that would go over it changes nothing, and a notice says so
  (`App::too_many`).
- An edit in a closed fold opens the fold.

The cost of a key grows with the number of cursors, not with the length of the file. `vefr::reads` counts the pieces of text
that a thread reads, and `app/tests/many.rs` compares that count for files and cursors of two sizes.

## Find in file

`app/src/find.rs` owns the card of each tab and is the one writer of what it shows and of what its view marks. The
design is `docs/specs/drgnx/2026-12-30-find-and-search-design.md`, section 3.

- `mynd` keeps in the view what is looked for (`view::Found`, `Documents::set_found`). The rows mark the places that
  show, so a long list of places costs no object.
- The whole list is made by a `FindScan`: a copy of the text, read in parts of 256 Ki chars, with a stop that is asked
  between two parts. Above 256 KiB it runs on the thread `app:find`, and `Msg::Found` brings it. A new text or a new
  version of the file stops the look before and starts one. It keeps at most 1,000,000 places.
- The cursors move only when the user goes: a close that stays selects the current place, `find.select-all` puts a
  cursor at each place.
- The keys of the card are rows with `when = "find"`: the flag is on while the card's field has the keys.

## Lines

`crates/ui/mynd/src/view/lines.rs` has the edits that know lines: the indent, Enter, and the commands that delete, move, copy,
join and open lines. A line that two cursors are in is changed once.

- The indent of a file is what the status bar says (`indent_of`: the first 200 lines). A file with none gets 4 spaces
  (`Indent::NEW`), and the status bar says so; a file with none that takes no edit says nothing.
- Tab goes to the next level at a cursor. With a selection over more than one line it indents these lines, but not the empty
  ones.
- Enter starts the new line with the blanks of the line before. After an opening bracket with nothing after it, it adds one
  level; between the bracket and its closing one it makes a line of its own for that. A line that has only blanks loses them.
  It knows no other rule of a language.
- `tab` is an indent in a text, so `focus.next` and `focus.previous` (`f6`, `shift+f6`) move the focus out of it, to the
  next part of the window (`App::focus_part`, the ring of `smidja::Draft::cycle_region`).

## Typing

The path of a key: `App::key` gives a typed character to `App::view_input`, which calls `Documents::type_text`. That makes
one `skjal::NewStep`, and `DocStore` writes it to the journal and then changes the text. The hub is not asked. The next
frame draws the rows that changed.

- One press is one step, and one step is one record of the journal: after a crash it is there whole or not at all.
- A run of typing is one undo step for each word (`skjal::Grow`): a new step starts at the first letter after a blank. Deletes
  to one side have the same limit. No clock ends a step. `Documents::end_step` ends it too; `App::run_id` calls that for each
  command that is not a delete.
- An undo writes the inverse as a new step ([documents](documents.md), "Undo").
- The first edit of a file copies the text that was opened to the journal's folder, so that a restart has the text that the
  steps stand on.
- The composed text of an input method is an inlay of the view (`set_inlay`) at the main cursor. It is in no document, no
  journal and no other pane. A press ends it.
- An edit in a preview tab keeps the tab.

**A paste never waits on the UI thread** (`app/src/paste.rs`). The place of the paste is taken at the key
(`mynd::PastePlace`: an anchor for each cursor). Text that the editor itself copied goes in at once. Another program gives its
text when it likes: a thread reads it (`skel`'s `selection_ask`), and a message brings it to the app.

- What the user typed at the place since the key stays after the text of the paste. Two pastes stay in the order of their
  keys, whichever text comes first.
- The paste is one undo step. The cursors stay where the user has them, unless nothing happened since the key.
- What is typed at an end of a selection that a paste is to replace is not part of it.
- The wait ends when the text is there, when the offer is replaced or its program goes away (a notice says so), when the file
  is read again (a notice says so), when the tab closes, with Esc (`cursor.single`), or with an undo when nothing was typed
  since. No timer is used. The status bar says that a paste waits from the first of these events to the last
  (`StatusBar.pasting`).
- One paste takes at most 64 MiB.

**The keys keep their order** (`app/src/held.rs`). A command that changes the text, or saves it, acts on the text with the
paste in it. While a paste waits in the document, such a command is held, and after it every key of that document. A held key
remembers the cursors only when the mouse put them somewhere since the key before it. The keys go on when the last paste before
them has its text or is given up. An undo takes back the last held key. When the tab or the window closes, the pastes are given
up and the held keys are done first, in the same turn: no typed text is lost. Held keys are in no journal, so a crash loses
them.

What is not saved is told by the document's state. `App::mark_file_tabs` reads it for the tabs, the Explorer and the status
bar. A text that is not saved outlives its tab and its window: `App::release` keeps such a document. At a start
`skjal::unsaved_files` finds them in the journals, on a thread of the pool (`App::scan_unsaved`). A journal that cannot be read
is named to the user and kept.

A journal that cannot be written (a full disk) stops neither typing nor a save. The status bar says "Your unsaved text is not
protected" until it can be written again ([streams](streams.md), "When the journal cannot be written").

`ctrl+s` during a save is remembered: the file is saved again when the first save ends. The end of the program waits for the
text to be on the disk (`App::keep_unsaved`).

## The scroll bar

A press on the thumb takes it where the pointer is: nothing moves. A press on the bar beside the thumb puts the middle
of the thumb under the pointer at once, and holds it. While the button is down the view follows the pointer, also
outside the window: the thumb stays at its end. The release runs nothing else.

The drag is one kind of the app's one drag (`App::view_press`, `app/src/drag.rs`). The thumb's size and place are the
rule of the draw (`thumb_high`, `crates/ui/mynd/src/view/rows.rs`). The drag only moves the view's scroll; the next
frame draws all the moves that came before it. It ends at the release, when the pointer leaves the window (no release
comes then), when the window closes, and when the view closes (its tab closed or turned to another file).

The text of a view with line numbers ends 12 px before the edge of its card, also when the file has no scroll bar. The
thumb lies in that strip. The surface of a whole line (the line of the cursor) goes on to the edge. A wrap, a press and
the cursor use the width of the text (`crates/ui/mynd/src/view/rows.rs`). A press past it puts the cursor on the last whole
column, where the caret shows.

While a file is read for the first time, its place says "Waiting for PATH" with two words. "Try again"
(`file.read-again`) starts a new read, for a folder on a drive that was mounted again: the read before is abandoned.
Each tab that waits has a read of its own, and the first answer counts for every tab of the file; from then the reads
are the file's, so that a tab that closes does not cut what the other tabs show. The reads are looks
(`app/src/looks.rs`; see ui.md).
A file's text and its read live together, while a tab of an open window shows the file (`App::release` is the one
rule). When none does, because a tab closed, turned to another file, or its window closed (the tabs of a closed window
stay), both go: the reads are abandoned, the text is closed and the note of a change is dropped. So no file stays with
only its first part, or with a text from before a change. The next tab that shows the file reads it again.
"Cancel" (`file.stop-wait`) closes that tab; a tab of the same file in another window stays. The line shows only after a
frame drawn after the ask was shown (the window's `FrameDone`) and there is still no text: the tab's place is empty
until then, so a fast read never shows the words. No timer is used.

## Colours

The language of a file is what the packs' manifests say of its name (`skald::builtin::language_of`), asked on the thread
that reads it. A test holds that each set of colour rules is reached by some file name.

The grammars come from the same files as the hub's (`skald::registry::grammar_paths`). A parse runs on its own pool
and wakes the UI thread when it ends. A view draws the colours only of the text that the parse read
(`Highlighter::sync` compares the buffer's `local_version`). A file above `view.highlight-above` shows no colour.

A `csv` or `tsv` text takes no grammar (`skuggsja/src/columns.rs`): the highlighter keeps the text of the last version,
and a layout reads the columns of its part from at most 16 KiB before it (a quoted field can hold line ends) and 4 KiB
after it. So the cost does not grow with the file, and an edit shows in the same frame. The CSV pack still names its
grammar, which the colours do not use.

A row's text is one item for each piece of one colour (`skuggsja::highlight::segments`), with 254 pieces at most.

In a high-contrast theme, selected text has the text's colour, because a colour of the code is not clear enough on the
selection. The runs of the row are drawn again, cut to the selection, so no glyph moves. When a row has more than one
selection, the text between them has that colour too.

## Where a column is

`crates/ui/mynd/src/view/columns.rs` is the one owner of "column to x" and "x to column". A row's edges are those of the
shaped runs that are drawn (each glyph tells the byte of its cluster), so a column is where the text shows it, also with
wide characters and on a long line. The cursor, both ends of a selection, the move to the side, the reveal of the
cursor and the pointer use it. A column that a row's text does not reach is one advance of "0", not rounded to a px. A
frame keeps the edges of the rows that show and of one more on each side. A move to the side for the cursor is first
told by these, and the next frame sets it right from the shaped row.

Text that runs from right to left (Hebrew, Arabic) stands on the screen in the other order. A cursor is at the edge where
the next character starts, so before a Hebrew letter it is at the right of it. A selection is the characters between its
two ends in the order of the text: `Row::parts` gives the parts of the row that they take, which can be more than one.
The glyphs tell the order: the bytes of their clusters fall in such a stretch.

## Rows

A view shows one row for each line of the text. The empty place after a last newline is not a line in a file that takes no
text, so it has no row and no number there. In a file that takes text it is a row, so that the cursor can stand there
(`drawn_lines` in `view/mod.rs`). An empty file has one row, number 1.

A scroll by less than the view's height paints only the new rows: the picture of the others moves (render-plan.md, "A
scroll moves the picture"). Each item of a row has the row's number in its name, so an item keeps its name when the text
moves. A new item in a row must keep this rule, or it is painted again at each scroll.

## Changes on the disk

The thread that reads a file also watches its folder (`eitri::watch`, the process's one inotify instance), and the
folder of the file that a link points to. When the folder is not there, it watches the nearest folder above it, so that
a folder that is removed and made again (`git checkout`) is heard. Each read makes the watches again. When the file
changes, it is read again. Each view keeps the line at its top, found again in the new text, and its cursor's line and
column (`mynd::Documents::reload_text`): what the last good draw stood on, so that a file that is written in place and
is empty for a moment keeps the place. Colours of the parts that did not change stay while the new text is parsed.

**Limit:** a link whose target is in a folder that is removed and made again is not heard: only the link's own folder is
watched then. A change of the link itself, or opening the tab again, reads the file again.

After a read the file is left alone for 500 ms, or for as long as the read took when that is more, so a large file that
grows is not indexed all the time. No event says that its writer is done, so the reading thread waits, and it reads
after the pause: the last change shows. A file of a huge size may grow while it is read: what it had at the open is
shown, and the next read has the rest. A file that may grow is taken for the old one with more added when the 64 bytes
before its old end are the same; a log that is cut and written again with those bytes at the same place shows mixed
lines until the next change that differs there.

| What happens | What the user sees |
|---|---|
| The file changes and nothing is unsaved | the new text |
| The file changes on other lines than the unsaved text | the new lines come in, with marks |
| The file changes on the same lines, on another branch, or cannot be compared | the unsaved text stays, and the strip asks |
| The file is cut short | the new text and one notice |
| The file is deleted | the last text stays, and its name is crossed out in the tab and in the Explorer, which keeps its row (`Explorer::lost_in`) while a tab has the text; with nothing unsaved one warning, else the strip; it is read again when the file comes back |
| A first read finds no text to show (no permission, not text, links in a circle) | an empty state with the reason |
| A later read of a file that shows fails, with nothing unsaved | the last text stays, and one notice says why |

What a document does with a new text of its file is in [documents](documents.md), "The file changed". The view draws the
blocks that came in (`Document::came_lines`, `crates/ui/mynd/src/view/rows.rs`): a ground for the lines, a bar where lines
went away, and marks on the scroll bar. A block has no marks any more when the user's main cursor comes to it.

The end of a watch or of a file's mapping can wait for a folder that does not answer, so a closed file is let go on a
thread of its own. A tab that closes stops its read.

`App::mark_file_tabs` is the one writer of a file tab's icon and of its `deleted` mark; `Explorer::set_marks` gives the Explorer
the same truth. A notice is dismissed by its close button (`notices.dismiss`). A notice that names a path has the path as its
last line and the action `notices.copy-path`: the card gives the path one row, whose folder is cut and whose last name is
whole, and the button copies it. A save that set another text aside has one such notice for each file that it kept.

## The strip

`app/src/strip.rs` says what happened to the file of a text that is not saved. The document's state is the only truth:
`ask_of` gives the question from it, and the strip, the words of the status bar and the notice are made from that. The part is
`app/chrome/strip.luau`, between the tabs and the breadcrumb of each group. Its model (`Strip`) is written by
`Chrome::sync_groups`. So each pane of the file has the strip, and one choice ends all of them.

The same strip asks to install the language pack of a file's language when the file itself asks nothing
([packs](packs.md), "The editor").

- **A choice** is a job (`App::choose_text`): it asks for the state first, so a second press does nothing. A text that leaves
  the window is in a file of its own (`skra::KeptText`) before the document lets go of it.
- **A choice that takes the text out** (`file.keep-disk`, `file.close-changed`) asks the hub `files/private` first
  (`App::ask_to_lose`, `App::loses_told`). Only for a `normal` file is the text kept and the choice made. For another word,
  or none, nothing is written: the strip has the word `lose` or `lose-tab`, says that the text is gone then, and its first
  button is `file.go-back`. The same command once more takes the text with no copy, and the journal of the file is asked
  for, so that it lets go of the text too. The choice that waits is in `Told::losing`, by document; it ends with the
  question of the file, with `file.go-back` and with Esc.
- **"Keep mine"** is a merge with the user's side at each conflict ([documents](documents.md), "The file changed"). When the two
  texts cannot be joined (`Document::keeps_whole`), the strip has the word `whole` and other words, as the whole text stays then.
- **A save** while the strip asks writes nothing: `App::save_asks` gives the keys to the strip's first button, and the status
  bar says why (`Told::refused`, for as long as that question stands). A save that failed is another question: there a save
  tries again.
- **The keys.** `strip.focus` goes to the first button. Enter in the text types a new line, always. Esc in the strip goes back
  to the text (`App::leave_strip`). A character that is typed in the strip goes into the text, and the keys with it
  (`App::field_input`).
- **A narrow pane.** `ui.strip` gives way in a fixed order: the buttons go to a second row, the second sentence goes, then the
  names end in an ellipsis. A button is never cut. The warning that a choice replaces the whole file (`Strip::warns`, for
  `whole` and `text`) is never cut and never goes: it has a row of its own when it does not fit beside the first sentence.
- **The compare view** (`app/src/pane/compare.rs`) takes the place of the text in one tab. Its rows are made off the UI thread
  and are of the texts of now: `App::sync_compares` asks again when a text is another one. A change shows one line before it
  and two after it. A line shows 2,000 characters at most, and a view 5,000 rows.
- **Files that no pane shows** have one notice (`App::say_changed`), again for each new question. `file.open-changed` opens the
  file, or a list when there are more. The list takes the notice away; the status bar goes on saying how many there are.
- **Kept texts** (`app/src/kept.rs`) is a list in the palette's card. The folder is read each time the list opens.

## Huge files

A jump to a line that the start of a file does not have yet is kept by the view (`Documents::goto_line`): the cursor goes
to the last line that is there, and to the wanted line when the whole text comes. A scroll, a click or another jump ends it.

A file above 64 MB is mapped and shows its first 2,000 lines while the whole file is indexed. The first part ends with a whole line (`vefr::Buffer::open_mapped_head`), so its last row
does not change when the whole is there; a part with no line end at all stays as it is. The index gives back the
memory of each part it has read (`vefr::Original::release`). A command that goes to the end goes to the end of what is
indexed.
