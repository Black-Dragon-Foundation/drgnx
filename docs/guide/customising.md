# Customising the window

The window's chrome is made of parts. Each part is a small Luau file that drgnx ships inside itself:

| Part | What it draws |
|---|---|
| `window` | the whole window: the title row, the cards, the status bar |
| `title_row` | the project's name, the search field, the chips, the window buttons |
| `tabs` | the tabs of a group |
| `breadcrumb` | the path above a document |
| `strip` | the line above a text that asks what to do when its file changed ([type in a file](typing.md)) |
| `status_bar` | the segments at the bottom |
| `dock_header` | the header of the left and right docks |
| `notices` | the notices at the lower right |
| `index` | the open project's index: its state, why it waits, and the pause, resume, stop and delete buttons |
| `welcome` | the start page: the recent projects and the actions that get you into a project |
| `palette` | the palette and quick open: the field and the list over the window ([the palette](palette.md)) |

## Override a part

Put a file with the part's name in the `chrome` folder of your config folder (see [drgnx's folders](folders.md)):
`chrome/title_row.luau`. The file replaces the shipped part of the same name.

- An edit applies at once. drgnx watches the folder, so there is nothing to restart. While the `chrome` folder does not
  exist, drgnx watches the nearest folder above it that does, and takes only the folders on the way to `chrome` from
  there: other files made in that folder do not wake the editor.
- A file that does not load changes nothing. The part that ran before keeps running (an older good file, or the shipped
  part), and one notice gives the Luau error with its line. When the next edit loads, the notice goes away.
- Before a part runs, drgnx tries it once on an empty model, in a scratch copy of the UI, for at most a quarter of a
  second. A part that fails there, runs too long, or has an icon button with no name (`ui.icon_button` needs a label,
  because a screen reader reads it) does not load: the notice says which button.
- A problem that shows only when the part runs on real data (a segment that fails, a label that is empty only later)
  does not stop the part. The failing block is skipped, an unnamed button gets the title of its command as its name,
  and one notice says what went wrong.
- In a `title_row` of yours, the tags say what moves the window ([the window](window.md)): `tag = "title"` on the row,
  `title-name` and `title-field` on a button that moves it too. With no `title` tag, nothing in the row moves the window.
- A file whose name is no part is not loaded. One notice says so.
- The folder does not need to exist when drgnx starts. When you make it, the files in it load.

## Go back to the shipped part

`chrome.reset PART` (the palette has it) renames your file to `PART.luau.bak-<time>` in the same folder and runs the
shipped part. drgnx never deletes your file.

## See how a part is made

- `ui.show-markup DOCUMENT` (the palette has it) opens the Luau source of a document in a tab beside the focused group.
  `DOCUMENT` is a document's name, such as `title_row`, `status_bar` or `notices`. If you have an override, the tab
  shows your file. If not, it shows a copy of the part drgnx ships, in `chrome/shipped/PART.luau`. drgnx writes this
  copy again each time, and never loads it: to change a part, copy it to `chrome/PART.luau`. Edits you make to a file
  from another editor apply at once, as for any override.
- A document that is written in Rust has no Luau source. One notice says that its look changes with a rebuild, and
  that a Luau override of its type changes it at once.
- `ui.why X Y` says why the window draws what it draws at the point X, Y (logical pixels): the chain of cells from that
  block back to the state and the model fields it read, for example `TitleRow.project`. The chain is the graph that
  drew the block, so it is never out of date.

## Start with no overrides

`drgnx --default-chrome` runs only the shipped parts. It does not read the `chrome` folder.

How the parts work, and which model each one reads: [develop/workbench.md](../develop/workbench.md).
