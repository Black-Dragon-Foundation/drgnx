# Type in a file

Open a file ([read a file](reading-files.md)), click in its text and type. The text on the screen changes at once. The file
on the disk changes only when you save.

## The keys

| To | VS Code | Emacs |
|---|---|---|
| start a new line | `enter` | `RET` |
| delete the character before the cursor | `backspace` | `backspace` |
| delete the character after the cursor | `delete` | `delete`, `C-d` |
| cut the selection | `ctrl+x` | `C-w` |
| copy the selection | `ctrl+c` | `M-w` |
| paste | `ctrl+v` | `C-y` |
| undo | `ctrl+z` | `C-/`, `C-x u` |
| redo | `ctrl+y`, `ctrl+shift+z` | `C-?` |
| save | `ctrl+s` | `C-x C-s` |

Each of these is a command too: look in [the palette](palette.md) for `edit.undo`, `edit.redo`, `edit.cut`,
`edit.paste`, `edit.newline`, `edit.delete-backward`, `edit.delete-forward` and `file.save`.

- Text that you type or paste takes the place of the selection. With a selection, a delete key deletes the selection.
- A key such as `C-x C-s` is two keys, one after the other. Press the second one within 2 seconds.
- A new line has the line ends of the file. The editor does not change the other line ends.
- `tab` moves to the next part of the window. It types no tab character yet.
- A new line starts at the first column: the editor does not indent it yet.

## Undo

- A run of typing is one step. The step ends when you move the cursor, start a new line, paste, save or run another
  command. A run of deletes in one direction is one step too.
- An undo takes back your own changes only. What an agent or a different program changed in the file stays.
- After an undo, a redo brings the change back, until you type again.
- Undo works after a restart too, for the text that is not saved.

## Input methods

Text that an input method composes shows underlined at the cursor. It is not in the file until you accept it. A move of
the cursor or a click ends it.

## What is not saved

| Where | Mark |
|---|---|
| the tab | a dot in the place of the close button; the button shows when the pointer is on the tab |
| the Explorer | a dot on the file's row, and a ring on a closed folder that has such a file in it |
| the status bar | "Not saved", for the file of the active pane |

You can close a tab, a window or the editor at any time: it asks nothing, and your text is kept.

- When you close a window that has such files, a notice in another window of the project says how many. "Open them"
  opens them there.
- When you start the editor again, the files are open, with your text and your cursor. One notice says so.
- After a crash it is the same. At most the last keys before the crash are lost.

## When you cannot type

A notice says why, one time for each tab:

| The notice says | Why |
|---|---|
| "You do not have the permission to write this file." | the system refuses it |
| "This file is not UTF-8 text." | an edit could change bytes that you did not type |
| "The file has N MB, and that is too large to edit." | the limit is 64 MB |
| "Another drgnx has text of this file that is not saved." | save it there first |

## When a different program changes the file

- With no unsaved text of yours, the editor shows the new text.
- With unsaved text, your text stays, and a notice says that the file changed. A save is refused then, so that nothing
  is lost. You cannot choose between the two texts yet.
