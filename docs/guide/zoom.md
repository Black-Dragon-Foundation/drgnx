# Zoom

drgnx has four zoom levels. They multiply with the scale of your display:

| Level | Range | What it changes |
|---|---|---|
| App | 100 % to 200 % | everything, in every window |
| Window | 50 % to 300 % | everything in one window, on one display |
| Pane | 50 % to 300 % | the text of the focused pane |
| Panel | 50 % to 300 % | one side panel |

A step is 10 %. 125 % zoomed in is 130 %, zoomed out is 120 %.

## Commands

Each level has three commands, in the palette:

- `zoom.pane-in`, `zoom.pane-out`, `zoom.pane-reset`
- `zoom.window-in`, `zoom.window-out`, `zoom.window-reset`
- `zoom.app-in`, `zoom.app-out`, `zoom.app-reset`

Reset puts the level back at 100 %.

## Several displays

Each display has its own scale. A window takes the scale of the display that holds most of it, and lays out once when you
move it to another display. A pane's zoom goes with the window. The window's zoom is kept for each display: when you move
the window back to a display, it has the zoom you left there.

## The setting

The app zoom is the setting `ui.zoom`, a number from 1.0 (100 %) to 2.0 (200 %). The zoom commands change it for the running
editor. A change of the setting shows at once, with one new layout. A saved zoom counts from the first frame of each window.

The key bindings for the zoom commands are in the key profiles (`keys/vscode.toml`, `keys/emacs.toml`).
