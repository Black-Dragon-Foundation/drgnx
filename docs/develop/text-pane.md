# The text pane

A file's tab shows the file's text with line numbers and syntax colour. The user can only read it: open a file, scroll it,
go to a line, and see why a file has no text ([read a file](../guide/reading-files.md)). Typing and saving come later.

## Who owns what

| State | Owner | Writer |
|---|---|---|
| which files the tabs show, and each tab's place | the table in `app/src/pane.rs` | the UI thread |
| a file's text, its views, their scroll and cursors | `mynd::DocStore` | `DocStore` |
| a file's colours | one `skuggsja::Highlighter` for each document, in `mynd` | the draw of a view |
| the grammars | loaded once, on a thread (`App::load_grammars`) | nothing: read only |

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

`app/src/nav.rs` holds the commands. They act on the file that shows in the focused group.

| Command | VS Code | Emacs |
|---|---|---|
| `view.scroll-up`, `view.scroll-down` | `up`, `down`, `ctrl+up`, `ctrl+down` | `up`, `down`, `C-p`, `C-n` |
| `view.page-up`, `view.page-down` | `pageup`, `pagedown` | `M-v`, `C-v` |
| `view.top`, `view.bottom` | `ctrl+home`, `ctrl+end` | `M-<`, `M->` |
| `view.goto-line` | `ctrl+g` | `M-g g` |
| `view.keep` | `ctrl+k enter` | no key |

The editor takes one key at a time now, so a chord of two keys does not work yet: use the palette.

The editor uses the `vscode` profile; nothing in it chooses the other one yet.

The key rows have `when = "fileView"`: they work when no field takes the keys. A focused list takes its own keys first.

`view.goto-line` with no number opens quick open with `:` typed; `:42` shows one row, "Go to line 42"
(`app/src/quick.rs`, `quick_sync`).

The caret of a view that only reads does not blink, so it takes no timer. The UI thread has no runtime: the engine's
clock sleeps on the engine's pool (`app/src/displays.rs`, `UiClock`).

A press in the text puts the cursor at the nearest character. A file that fits its view has no scroll bar. The cursor
does not move with the arrow keys: they scroll. A key that would change the text says that the file is read only, one
time for each tab.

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

A row's text is one item for each piece of one colour (`skuggsja::highlight::segments`), with 254 pieces at most.

## Rows

A view shows one row for each line of the text. The empty place after a last newline is not a line, so it has no row
and no number. An empty file has one row, number 1.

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
| The file changes | the new text |
| The file is cut short | the new text and one notice |
| The file is deleted | the last text stays, one warning, and the tab's name crossed out; it is read again when the file comes back |
| A first read finds no text to show (no permission, not text, links in a circle) | an empty state with the reason |
| A later read of a file that shows fails | the last text stays, and one notice says why |

The end of a watch or of a file's mapping can wait for a folder that does not answer, so a closed file is let go on a
thread of its own. A tab that closes stops its read.

`App::mark_file_tabs` is the one writer of a file tab's icon and of its `deleted` mark. A notice is dismissed by its close
button (`notices.dismiss`).

## Huge files

A jump to a line that the start of a file does not have yet is kept by the view (`Documents::goto_line`): the cursor goes
to the last line that is there, and to the wanted line when the whole text comes. A scroll, a click or another jump ends it.

A file above 64 MB is mapped and shows its first 2,000 lines while the whole file is indexed. The first part ends with a whole line (`vefr::Buffer::open_mapped_head`), so its last row
does not change when the whole is there; a part with no line end at all stays as it is. The index gives back the
memory of each part it has read (`vefr::Original::release`). A command that goes to the end goes to the end of what is
indexed.
