# The palette and quick open

The palette runs any command by name. Quick open opens a file by part of its name. Both are one card over the window, with
a field and a list.

| Key | What it does |
|---|---|
| `Ctrl+Shift+P`, `F1` | opens the palette with the commands (`palette.open`) |
| `Ctrl+P` | opens quick open with the project's files (`palette.quick-open`) |
| `Up`, `Down` | moves the selected row; the focus stays in the field |
| `Enter` | runs the selected row (the first one when none is selected) |
| `Esc` | closes the card |

A click outside the card closes it too, and does nothing else. While the card is open, Tab stays in it, and the focus
goes back to where it was when it closes.

The start page has an "All commands" row that opens the palette too.

## Commands

With nothing typed, the list shows the commands you ran since the editor started, the newest first, and then the others by
name. Type letters that are in the title in the same order (`opproj` finds "Open a project"): the filter runs in the
editor, so a list of ten thousand commands stays quick. A title that starts with what you typed comes first. Each row
shows the chord of its command when it has one. The list has the commands for you; those for agents are not in it.

A command that needs a file (it has a required `path`) closes the card and lights every file you can see; click the file
to give it as the path. A command that fails says why in a notice.

## Files

Quick open lists the files the Explorer has listed for the project; open a folder in the Explorer to add its files. The
field filters by the name of the file. Enter opens the file, and its project opens with it.

## Keys on the start page

`1` to `9` open the recent projects of the start page, and `Ctrl+O` asks for a folder. Enter runs the row that has the
focus: when the page shows, that is the first recent project whose folder is there, else the first action. Tab moves it.
A digit you type in the palette's field is text.
