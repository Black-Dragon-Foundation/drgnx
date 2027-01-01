# Read a file

The editor shows the text of a file with line numbers and syntax colours. To change the text, see
[type in a file](typing.md).

## Open a file

- Click a file in the Explorer, or press `Enter` on it.
- Pick a file in quick open ([the palette](palette.md)).
- Give its path on the command line: `drgnx PATH` ([projects and files](projects.md)).

A click in the Explorer shows the file in the preview tab, which the next file replaces. `view.keep` in the palette
keeps the tab. With the setting `tabs.preview` off, each file has a tab of its own.

## Move in a file

| To | Do this |
|---|---|
| scroll | turn the wheel, drag the scroll bar, or press `ctrl+up` and `ctrl+down` |
| move the cursor | press the arrow keys; with `ctrl` it moves by words |
| go to the start or the end of a line | press `home` and `end` |
| move one page | press `pageup` and `pagedown` |
| go to the start or the end of the file | press `ctrl+home` and `ctrl+end` |
| go to a line | press `ctrl+g`, type the number, and press `Enter` |
| put the cursor | click in the text |

A file scrolls by single pixels. A notch of the wheel moves as far as in other programs of your desktop, and glides
there in a short time. A touchpad follows your fingers as far as in those programs, and the text runs on after you
lift them; a new touch, a click or a key stops it. These settings change this for files, lists and all other views,
and a change works at once, in all windows:

- `ui.scroll.wheel-lines` (0 to 30): the lines of a notch; 0 is the desktop's way.
- `ui.scroll.touchpad-speed` (0.1 to 10): 1.0 is the desktop's way, 2.0 twice as far.
- `ui.scroll.glide`: off makes a notch jump and the text stop with your fingers.
- `ui.scroll.glide-time` (0 to 1000 ms): how long a notch glides.

Press `shift` with any of these keys to select. You can also drag in the text. Click two times to select a word, and
three times to select a line. `ctrl+a` selects all, and `ctrl+c` copies the selection. One copy takes at most 8 MiB.

The pointer is a text cursor over text that you can select or change, an arrow over rows, buttons and tabs, and a double
arrow over a divider that you can drag.

## Long lines

A Markdown file and a plain text file wrap their long lines: a line that is wider than the view goes on in the next
rows, and a row of code keeps the indent of its line. Code does not wrap.

`Wrap long lines` (in the View menu and the palette) turns the wrap of the open file on or off, and the editor keeps
that choice for the file. The setting `editor.wrap` wraps every file. The setting `editor.wrap-languages` names the
languages that wrap when `editor.wrap` is off (at first `markdown` and `text`). A change works at once.

A line that is wider than the view of a file that does not wrap has a bar at the lower edge: drag its thumb, click its
track, or move the touchpad to the side.

These are the keys of the VS Code profile. The Emacs profile has its own keys ([turn it on](typing.md#turn-on-the-emacs-keys);
[text pane](../develop/text-pane.md)).

## Colours

A file has syntax colours when the pack of its language is installed. `drgnx packs install` installs the usual ones: the
languages that the code search knows, and TOML, YAML, JSON, Markdown and Dockerfile. The colours come at once, with no
restart. In Markdown, a paragraph longer than 2 KiB shows no bold, links or code marks; all its text is there. Rows of a
text that is badly broken, such as thousands of open brackets, or too large to colour at once show without colours.
A YAML file with more than about 250 levels of blocks can have wrong colours below that depth.
After an update of drgnx that brings a newer grammar, the strip asks to install that language again.
A CSV or TSV file shows each column in its own colour, with no grammar: the first column has the colour of plain text,
and the others take the theme's syntax colours in turn. In a CSV file, a field in quotes can hold commas, line ends and
doubled quotes; a quote that is not closed within 4 KiB is read as text. A line that is longer than 64 KiB has no colour
past that.

When you open a file whose pack is not installed, a strip over the text asks "Install Markdown support?" (or the name of
another language). Nothing is downloaded before you answer.

| Button | What it does |
|---|---|
| Install | drgnx downloads the grammar from github.com and builds it. The strip says that it works, then the colours come. |
| Not for this project | the strip does not ask again for this language in this project. It is the setting `packs.do-not-ask`. For a file outside the project the answer counts until you close drgnx. |
| the close sign ("Not now") | the strip goes. It asks again the next time that you start drgnx. |

The buttons have no key while the text has the keys. To use them with the keyboard, run "Go to the strip", press `Tab` to
the button and press `Enter`.

The install builds the grammar on your computer, so it needs a C compiler (and git and the network). If it fails, the
strip says what is missing and has "Try again"; the log of drgnx has the full reason. To install after a No, run "Install
the language support of this file" in the palette. The strip does not ask about a pack that you removed, for a file too
large for colours, or while the hub is not running.
## What you see in special cases

| What you see | Why |
|---|---|
| "This file is not text." | the file has bytes that are not text |
| "You do not have permission to read this file." | the system refuses the read |
| "The file is not there." | the path has no file |
| "NAME was deleted. The editor shows the last text that it read." | the file was deleted while its tab showed it |
| "The file is shorter now. It was read again." | a different program cut the file |
| an empty row with the number 1 | the file is empty |
| "Waiting for PATH", with "Try again" and "Cancel" | the editor still reads the file. "Try again" starts a new read; "Cancel" closes the tab |
| a line that stops a little before the right edge | the line is longer than the pane is wide |
| "Read only" after the path over the text | the file takes no change |
| "This file is read only" | you pressed a key that changes text, and the file takes none ([why](typing.md)) |

A very large file shows its first lines before the editor has read all of it ([large files](large-files.md)).

When a file is a link and the folder of its target is removed and made again, the pane does not see it: close the tab and
open the file again.

The Explorer marks the file of the active tab. When that file is in a closed folder, the folder has a soft mark and stays
closed; open it and the mark goes to the file.

When a file that shows is deleted, its name in the tab is crossed out, a warning says so, and the last text stays. The
line goes away when the file is there again.

To find text in a file, see [type in a file](typing.md#find-in-a-file).
