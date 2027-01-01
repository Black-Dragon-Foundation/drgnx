# The Explorer

The Explorer is a view of the left panel. It shows the folders and files of the open project. The hub lists them, and a
folder is listed when you open it. When files change on disk, the rows change too.

## The left panel

The title of the panel, **Explorer** with a small arrow, is a button. It opens the list of the views, with a check at
the one that shows and each view's key. There is no icon bar.

| What you do | What happens |
|---|---|
| `Ctrl Shift E` (Emacs keys: `C-x d`) | the Explorer shows and gets the keys; the same key again gives them back to the text |
| `Ctrl B` (`C-c b`), the button at the left of the status bar, or "Hide this panel" in the list | the panel shows or hides, with the view it had |
| `Ctrl Alt B` (`C-c B`), the button at the right of the status bar | the [agents panel](agents-panel.md) shows or hides |

## Rows

| What you do | What happens |
|---|---|
| Click a folder, or `Enter` on it | the folder opens or closes |
| Click a file, or `Enter` on it | the file shows in the preview tab, which the next file replaces (setting `tabs.preview`) |
| `Up`, `Down` | moves the selected row, also from a row that `Tab` stands on |
| the wheel | scrolls the rows under the pointer |

The tab shows the file's text ([read a file](reading-files.md)). The row of the file that shows is the marked one, when
its folder is open.

A letter at the end of a row is the file's git state: `M` changed, `A` added, `U` not tracked, `D` deleted, `R`
renamed, `C` in conflict. A folder that holds changes has a dot. A file or a folder that git ignores is dim, and has
neither.

## Buttons and commands

The title row of the Explorer has buttons for a new file and for the filter. These commands are in the palette
([the palette](palette.md)):

- **Filter the Explorer.** A field opens; only the files whose names match what you type are shown, with the folders
  that hold them. It filters the folders that are listed. A click closes or opens a folder as its row shows it. `Enter` shows the first
  match, and `Esc` ends the filter and gives the list the keys. The row
  drawn as selected among the matches stays selected and comes into view.
- **Show only changed files.** Only the files that git marks as changed, and their folders.
- **Collapse all folders.** Closes every folder but the project's own.

"New file" opens the save panel of your desktop in the folder of the row, or in the project's folder.

## What you see when something is missing

| What you see | Why | What to do |
|---|---|---|
| Grey bars under a folder | the folder is being listed | wait |
| A box with "Permission denied" (or another reason) | the folder could not be read | "Copy path" copies the folder's path |
| A note that the hub is not connected | the editor has no link to the hub | the editor connects again when the hub is there |
| "… more" at the end of a folder | the folder has more entries than one window | "Show all" lists the folder, at most 20,000 entries |
| "This folder is empty" | the project's folder has no file | "New file", or open another folder |

Rename, reveal and move are not built yet: they say so.
