# Customising the window

The window's chrome is made of parts. Each part is a small Luau file that drgnx ships inside itself:

| Part | What it draws |
|---|---|
| `window` | the whole window: the title row, the cards, the status bar |
| `title_row` | the project, the branch, the search box, the chips, the window buttons |
| `tabs` | the tabs of a group |
| `breadcrumb` | the path above a document |
| `status_bar` | the segments at the bottom |
| `dock_header` | the header of the left and right docks |
| `notices` | the toasts at the top right |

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
- A file whose name is no part is not loaded. One notice says so.
- The folder does not need to exist when drgnx starts. When you make it, the files in it load.

## Go back to the shipped part

`chrome.reset PART` (the palette has it) renames your file to `PART.luau.bak-<time>` in the same folder and runs the
shipped part. drgnx never deletes your file.

## Start with no overrides

`drgnx --default-chrome` runs only the shipped parts. It does not read the `chrome` folder.

How the parts work, and which model each one reads: [develop/workbench.md](../develop/workbench.md).
