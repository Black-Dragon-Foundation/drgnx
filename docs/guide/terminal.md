# Terminal

A terminal is a shell (or another program) that the hub runs. It shows in a tab, in a tile of the window.

## Start one

- `Ctrl+`` ` goes to the terminal of the window and starts one when there is none (`C-`` ` with the Emacs keys).
- `Ctrl+~` (`C-x p s` in Emacs keys; the command **New terminal**) starts one more.

The first terminal of a window opens in a new tile below. A further one is a tab beside it. It starts in the project's
folder.

## Keys

While a terminal has the keys, every key goes to its program. The keys of the editor's own commands stay the editor's:
the palette, menus, tiles, windows, tabs, focus, zoom and the terminal's commands. The setting `terminal.editor-keys`
names them.

| VS Code keys | Emacs keys | |
|---|---|---|
| `Ctrl+Shift+V` | `C-S-v` | paste (a program that asked for it gets the text as one paste) |
| `Ctrl+Shift+C` | `C-S-c` | copy the marked text |
| `Ctrl+F` | `C-S-f` | find on the screen and in the rows above it; `Enter` goes to older matches, `Shift+Enter` to newer ones, `Esc` leaves |
| `Shift+PageUp` / `Shift+PageDown` | the same | one screen of older or newer rows |
| `Shift+Home` / `Shift+End` | the same | the oldest rows, the end |

## The mouse

Drag to mark text. The wheel scrolls the rows. A program that asks for the mouse gets it; hold `Shift` to keep it for
the editor.

## Close and keep

Closing a terminal's tab ends its program. Closing the window, or the editor, leaves the program running: at the next
start a notice says how many terminals kept running, and **Show the terminals that wait** brings them back.

## Settings

| Setting | Default | |
|---|---|---|
| `terminal.scrollback-lines` | 10000 | rows kept above the screen |
| `terminal.clipboard-write` | on | a program may put text on the clipboard |
| `terminal.close-on-exit` | on | the tab closes when its program ends with no error |
| `terminal.editor-keys` | | the commands whose keys stay the editor's |

Programs cannot read the clipboard. Agents cannot read what a terminal shows.
