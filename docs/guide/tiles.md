# Tiles

The middle of a window is a set of tiles. Each tile has its own tabs. A window holds at most eight tiles, and a tile is
at least 320 by 160 logical pixels.

## Commands

The commands are in the palette and in the menu Window. The keys below are those of the VS Code profile, then those of
the Emacs profile.

| What | VS Code | Emacs |
|---|---|---|
| Split to the right, downwards | `Ctrl+\`, `Ctrl+K Ctrl+\` | `C-x 3`, `C-x 2` |
| Close the tile (its tabs can be opened again) | palette | `C-x 0` |
| Go to the tile at a side | `Ctrl+K Ctrl+arrow` | `C-x w <arrow>` |
| Move the tab to the tile at a side | `Ctrl+K arrow` | `C-x w S-<arrow>` |
| Swap with the tile at a side | `Ctrl+K Shift+arrow` | `C-x w M-<arrow>` |
| Stack onto the tile at a side | `Ctrl+K Alt+arrow` | `C-x w C-<arrow>` |
| Give the tab a tile of its own | `Ctrl+K G` | `C-x w g` |
| Full size, and back | `Ctrl+K Ctrl+M` | `C-x 1` |
| Resize mode | `Ctrl+K R` | `C-x w z` |
| The arrangement before | `Ctrl+K Ctrl+Z` | `C-x w u` |
| Go to a tile by its letter | `Esc Esc`, `Ctrl+Esc` | `Esc Esc`, `C-<escape>`, `C-x w w` |

A split shows the file of the tile in both parts. A tab that is not a file's text (a page, a terminal, a conversation)
shows in one place: when it is alone in its tile, the split makes an empty tile at that side and gives it the keys. The
next file or view opens there, and the empty tile has its **Close tile** command. An empty tile is not kept over a
restart.

## Drag a tab

Drag a tab to a side of a tile: the left, the right, the top or the bottom. A mark shows the half that the new tile
gets. Drag it to the tab strip or to the middle of a tile to put it in that tile. The only tab of a tile dragged to a side
of its own tile makes a second tile, as a split does. A mark shows only where the drop works.

## Tabs

Each tab shows its close button under the pointer, and a click of the middle button closes it too. The tab that you work
in does not change. One click in the Explorer shows a file in the preview tab, with its name in italic, which the next
file replaces. Turn the setting `tabs.preview` off to give each file a tab of its own.

## Resize mode

The arrows move the border at the right of the tile, or at its bottom. For the last tile of a row, they move the border
at the other side. One press moves it by the setting `tiles.resize-step` (8 logical pixels). `Esc` or `Enter` ends the
mode. Any other key ends it too, and does what it does.

## Letters

Press `Esc` two times, when the first `Esc` has nothing to close. A letter shows on each tile of each window, also on
the Explorer and the Agents panel. The letter goes there. `Shift` and the letter swaps the two tiles. The arrows choose
a tile and `Enter` goes there. `Esc` closes.

## Saved layouts

"Save the layout of the tiles" keeps the arrangement of the tiles, with no tab in it, as "Layout 1", "Layout 2", and so
on. "Go to the next saved layout" arranges the window so. Your tabs stay: a new tile takes a tab of a stack, and the last
tile takes what has no tile any more. "Delete this saved layout" forgets the one that the window shows. The layouts are
in the setting `tiles.layouts`, so you can give them other names there.

## More windows

"Move the tab to another window" moves the tab into the next window; with one window, into a new one.

You can also drag a tab to another window of the same project. A window of another project shows no mark and takes no
tab.

"New window for this project" opens a second window. The two share the open files and the unsaved text, and each has
its own tiles. When drgnx starts again, the windows that were open on the project come back.
