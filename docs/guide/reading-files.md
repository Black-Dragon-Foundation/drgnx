# Read a file

The editor shows the text of a file with line numbers and syntax colours. In this version you can read a file. You cannot
change it.

## Open a file

- Click a file in the Explorer, or press `Enter` on it.
- Pick a file in quick open ([the palette](palette.md)).
- Give its path on the command line: `drgnx PATH` ([projects and files](projects.md)).

A click in the Explorer shows the file in the preview tab, which the next file replaces. `view.keep` in the palette
keeps the tab.

## Move in a file

| To | Do this |
|---|---|
| scroll | turn the wheel, or press `Up` and `Down` |
| move one page | press `PageUp` and `PageDown` |
| go to the start or the end | press `ctrl+home` and `ctrl+end` |
| go to a line | press `ctrl+g`, type the number, and press `Enter` |
| put the cursor | click in the text |
| show a different part | click on the scroll bar |

These are the keys of the VS Code profile. The Emacs profile has its own keys ([text pane](../develop/text-pane.md)).
The arrow keys scroll the file. They do not move the cursor.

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
| "This file is read only" | you pressed a key that changes text |

A very large file shows its first lines before the editor has read all of it ([large files](large-files.md)).

When a file is a link and the folder of its target is removed and made again, the pane does not see it: close the tab and
open the file again.

The Explorer marks the file of the active tab. When that file is in a closed folder, the folder has a soft mark and stays
closed; open it and the mark goes to the file.

When a file that shows is deleted, its name in the tab is crossed out, a warning says so, and the last text stays. The
line goes away when the file is there again.

## Not built yet

These come in later versions:

- typing and saving;
- a drag of the scroll bar's thumb;
- selection and copy with the pointer;
- find in a file;
- scroll to the side for a long line;
- cursor movement with the arrow keys.
