# The palette and quick open

The palette runs any command by name. Quick open opens a file by part of its name. Both are one card over the window, with
a field and a list.

| Key | What it does |
|---|---|
| `Ctrl+Shift+P`, `F1` | opens the palette with the commands (`palette.open`) |
| `Ctrl+P` | opens quick open with the project's files (`palette.quick-open`) |
| `Up`, `Down` | moves the selected row; the focus stays in the field |
| `Enter` | runs the selected row (the first one when none is selected) |
| the wheel | scrolls the list under the pointer |
| `Esc` | closes the card |

A new card and a new text start at the first row. A click outside the card closes it too, and does nothing else. While the card is open, Tab stays in it, and the focus
goes back to where it was when it closes.

The search field in the title row opens quick open too. The start page has an "All commands" row that opens the palette.

## Commands

With nothing typed, the list shows the commands you ran since the editor started, the newest first, and then the others by
name. Type letters that are in the title in the same order (`opproj` finds "Open a project"): the filter runs in the
editor, so a list of ten thousand commands stays quick. A title that starts with what you typed comes first. Each row
shows the chord of its command when it has one. The list has the commands for you; those for agents are not in it.

A command that needs a file (it has a required `path`) closes the card and lights every file you can see; click the file
to give it as the path. A command that fails says why in a notice.

## Files

Quick open lists the files of the whole project: the hub ranks their names and folders for the words you type, at most
200 at a time (the card says when there are more). The hub asks one request at a time, so a fast typist waits only for
the last one. Enter before the answer of the typed text waits for it, and then runs the row
that you moved to, when the answer has it, else the first one; `Esc` or another key ends the wait.

Enter opens the file in a tab. The project, the open folders and the Explorer's filter stay as they are.

Without a hub, the card lists only the files that the Explorer holds (the folders you opened), filtered by name, and says
so. With no project open, it says that.

Quick open does not list names that start with a dot, names that look like secrets, and files on the hub's deny list. The
Explorer's list, and so the list without a hub, shows their names.

## Keys on the start page

`1` to `9` open the recent projects of the start page, and `Ctrl+O` asks for a folder. Enter runs the row that has the
focus: when the page shows, that is the first recent project whose folder is there, else the first action. Tab moves it.
A digit you type in the palette's field is text.

**A line.** `ctrl+g` (`view.goto-line`) opens quick open with `:` typed. Type the number: one row says "Go to line 42",
and `Enter` goes there. A number past the end goes to the last line.

## The other lists

The same card shows two more lists: the files that changed on disk while they have text that is not saved
(`file.open-changed`), and the kept texts (`file.show-kept`). See [type in a file](typing.md).
## Input methods

Text from an input method (for Chinese, Japanese, Korean and others) comes into the field that has the focus: the
palette, quick open and the Explorer's filter. The editor lets the input method compose only while such a field has the
focus. While you compose, the field shows the text with a thin underline and the caret after it; it takes the text
when the input method commits it. The window with the choices belongs to your desktop.
