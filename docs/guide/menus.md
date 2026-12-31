# The menus

A right click opens a menu for the thing under the pointer. Each row acts on that thing, also when another one is selected.
The menu of a file's text begins with what the language knows of the name there: Go to definition, Find references,
Rename symbol… and Fix….
`Shift+F10` and the Menu key open the menu of the thing that has the keys: the text at its cursor, the selected row, the tab.

All commands, in groups such as File, Edit and View, are in the card of the search field ([the palette](palette.md)).

## Where there is a menu

| Place | What its rows do |
|---|---|
| the text of a file | cut, copy, paste, paste an older piece, select all matches, show the history |
| a line number | fold here, fold all, unfold all |
| a tab | close it, keep it open, copy its path, show its history |
| a file or a folder of the Explorer | open it, show its history, copy its path, make a new file there |
| the empty part of the Explorer | new file, open a folder, collapse all folders, only the changed files |
| a part of the path above a text, the project's name | copy the path; for the project also open another folder |
| the index and the cursor's line in the status bar | pause, resume or stop the index; go to a line |
| a piece of the [Clipboard](clipboard.md) | paste, replace, copy, edit, name, pin, show where it is from, delete |
| a step of the [history](history.md) | go back to it, take it out, compare |
| the file's name at the head of its history | forget the history of the file |
| an [agent](agents-panel.md), also at the head of its conversation in the panel or in a tab | read its conversation, stop, take over, give back, undo its work, end |
| a step of a conversation that changed files | undo the step, its turn, or all work of the agent; copy it ([review](review.md)) |
| a change in a [review](review.md) | keep it, undo it, take that back |
| a file in the list of a review | show its changes, keep or undo the file, copy its path |
| an earlier conversation, in the list or at its head | open it, go on with it, delete it |
| the head of the list of agents, and of the earlier conversations | the earlier conversations; delete all of them |
| the agent and the folder in "New agent" | the agents and the folders that you can choose |
| a message to an agent | cut, copy, paste, paste an older piece, select all matches |
| the filter of a view and the other one-line fields | cut, copy, paste, paste an older piece, select all. The fields of the palette and of the small list of older pieces have no menu |
| a notice | its button, copy its path, close it |

The last row, "All commands…", opens the card of the search field with the commands of the same thing. The choices of "New
agent" and a text field do not have it.

A click in the selected text keeps the selection. A click beside it puts the cursor there first. A row of a list and a
tab have a line round them while their menu is open. A click on a row of the Explorer or on a tab opens and selects nothing.

A row that cannot run now is grey, and the menu says why: "Nothing is selected", "This file is read only."
A row does what it says. When its words are others by the time you click it, such as "Pin" that is now "Unpin", it does
nothing and a notice says so.

## With the pointer

- Click the right button, then click a row. Or hold the button, move to a row, and let it go there.
- A small move of the hand does nothing: the button must go up at least 26 pixels from where it went down.
- A red row deletes something for good. It runs only on a click of its own, or on `Enter`.
- A click beside the menu closes it and does nothing else. A right click beside it opens the menu of that place.

## With the keys

| Key | What it does |
|---|---|
| `Shift+F10`, `Menu` | opens the menu, with its first row marked |
| `Up`, `Down` | goes to the next row; after the last one comes the first one |
| `Home`, `End` | goes to the first or the last row |
| a letter | goes to the next row that starts with it |
| `Enter`, `Space` | runs the row |
| `Esc`, `Left`, `Tab` | closes the menu |

A button with three dots opens the menu of what it stands on.

When the menu closes, the keys go back to where they were. A window has one menu at a time. It is not there again after a
restart. The menu closes when its thing
goes away, when its window loses the keys, and when the window changes its size.
