# Projects and files

Open a folder or a file from the command line (`drgnx PATH`) or with a command. The editor does not wait for the hub to
open either one.

`drgnx PATH` returns when the editor's window is open. A window that starts hidden counts as open. The editor runs in a
session of its own: Ctrl+C in the terminal and a closed terminal do not end it. Ctrl+C before the window is open ends
only `drgnx`: the editor still opens. An error before the window is open goes to the terminal, and `drgnx` ends with
the editor's code. After that the editor's output goes to `/dev/null`, so it and the programs it starts write nothing
to the terminal; a panic is written to its log (`log/drgnx.log` in its state folder).

**One drgnx runs.** When drgnx is open already, `drgnx PATH` opens the path there and its window comes to the front; a file is a
tab, and a folder is the window's project. `drgnx` with no path only brings the window to the front. A path that is not
there is an error in your terminal. If drgnx runs but does not take the path in 5 seconds, the command says "drgnx runs, but it
does not answer." and ends with an error. Each profile (`--profile`) has an editor of its own.

`drgnx PATH --wait` is for a program that waits for you, as `EDITOR="drgnx --wait"` for a commit message. When drgnx is open
already, the command ends when the tab of the file closes, or when that drgnx ends.

When no drgnx is open, `drgnx PATH --wait` keeps the terminal until the editor ends, with the editor's errors in it, and ends with its code.
The editor then stays in the terminal's session and foreground group: Ctrl+C ends `drgnx` and the editor, and a closed
terminal ends both. When a signal ends the editor, `drgnx` says so and ends with 128 plus the signal's number.
`drgnx scene`, `drgnx --self-check` and `drgnx-editor` stay in the terminal.

## What a project is

- A folder is its own project.
- A file opens its project: the nearest folder above the file that has a `.git`. When no folder above it has one, the
  project is the file's own folder.
- The project's root is the real path. A link to a folder and the folder are the same project.
- The project's name is the name of its folder. The window's title has the file that shows before it.

The window does not wait for the disk when you open a folder or forget a recent project: the project shows when the
editor has found it. When you ask to open another folder in the same window before that, the newer request counts. When
you close a window, its requests end with it. A folder that cannot be opened is a notice.

A drive or a network folder that does not answer does not freeze the window. The editor does not ask for the same path
a second time while it still waits for it. Four opens can run at one time; a further open says that it has not started
and waits for its turn. A new file that you make in such a folder holds the file changes that come after it,
until the folder answers.

While a window waits, it says what it opens: in the status bar ("Opening billing…"), or on the start page in the row or
the action that asked. "Cancel" there (command `open.cancel`) ends the wait. An answer that comes later changes nothing,
and you can ask again.

## Commands

| Command | What it does |
|---|---|
| `file.open-folder` | Asks for a folder and opens it ("Open folder…", also on the start page). |
| `file.new` | Asks for the name and place of a new file and makes it, empty. |
| `file.open` | Opens a file in a tab; the project stays (in the palette, you then click the file). |
| `project.list` | Opens the list of projects under the project's name. |
| `project.open` | Opens the folder in `path` (not in the palette). |
| `project.open-recent` | Opens the recent project at `index`, 0 is the newest (not in the palette). |

An agent cannot run them.

**The file chooser.** "Open folder…" and "New file" use your desktop's own file chooser (on Linux, the
`xdg-desktop-portal` FileChooser). A window has one chooser at a time: a second "Open folder…" or "New file" in it
says that a file dialog is open already. Another window can open its own. When no portal answers, a notice says so: install
`xdg-desktop-portal` and a backend for your desktop, or open a folder with `drgnx PATH`. On macOS the chooser is not
built yet.

**Files.** A click on a file in the Explorer shows it in the preview tab. The tab shows the file's text with line numbers and
syntax colour. You can only read it: the editor does not change files yet. `drgnx PATH` with a file opens that file's tab.

**Filter.** The filter button of the Explorer (or `explorer.filter`) opens a field over the rows. The rows follow what
you type, the first file that matches is selected, and `Enter` shows it. `Up` and `Down` move the selection. `Esc` ends
the filter.

**Keys.** `explorer.focus` gives the keys to the Explorer (the left dock shows if you hid it). It has no key yet. In a
window that is too narrow for the dock, it says so.

## The list of projects

Click the project's name in the title row, or run `project.list`. The list has the open project with its folder, the
recent projects with theirs, and "Open folder…".

| Key | What it does |
|---|---|
| `Up`, `Down` | moves the mark; it starts at the first recent project |
| `Enter`, a click | opens the project |
| `Esc`, a click outside the list or on the name | closes the list |

With more than eight recent projects the list has a filter: type a part of a name or of a folder. A project whose folder
is gone is grey and says "Folder not found". It stays in the list, because the folder can come back.

The list, the card of the search field, the menus and the other cards over a window take each other's place: a window has one
at a time. A long list ends above the status bar and scrolls.

## A folder from a terminal

`drgnx FOLDER`, while the editor runs, goes to the window that has the keyboard, else to the one that had it last.

- A window with no project takes the folder, when no window shows it.
- Else the window asks: "This window", "New window" or "Cancel". When a window shows the folder already, the first
  button is "Go to the open window". Enter takes the first button; Tab moves to the others; Esc is "Cancel". With
  `window.open-folder` = `this-window`, that window comes to the front.

"Do not ask again" keeps the answer in the setting `window.open-folder` (`ask`, `this-window`, `new-window`), which you
can change on the settings page. A command with `--wait` ends at once after "Cancel", and else when the editor ends. A
second window with another project does not come back after a restart: only the windows of the project that you worked
in last do.

Folders that you open from inside the editor ("Open folder…", the recent projects) do not ask.

## The recent list

The editor keeps the recent projects in `recent.toml` in its state folder (`schema = 1`, one `[[project]]` row with a
`path` per project, the newest first, at most 50). The editor is the only program that writes it. In a `path`, a byte of
a name that is not UTF-8 is a NUL and two hex digits, which the file writes as `\u0000E9`.

- Opening a project puts it first. A project that is in the list moves to the front.
- The editor keeps a copy of the last good list in `recent.toml.good`. When `recent.toml` is not TOML any more, the
  editor reads the copy, and the next open writes the list again.
- A file with another `schema` is not changed. The editor says the file and the line, and does not write the list.

The recent list is not the runners' project list (`drgnx jobs`).

## The project's index

The hub keeps a search index of the open project (see [Search](search.md)). The editor reads its state once when the
project opens, and again each time the hub says that the state changed. The state is one of four: `idle`, `running`,
`paused` (with the reason: you paused it, the machine is on battery, the machine is busy, the disk is near its floor,
no embedder answers, the engine waits, or the last pass failed) and `stopped`. When the editor has no state to show, it
says why: no project is open, or the hub link is not ready and says what it waits on.

| Command | What it does |
|---|---|
| `index.pause` | Pauses filling the index with vectors. The text search stays current. |
| `index.resume` | Lets the index fill again. |
| `index.stop` | Stops the index until the next change of a file. |
| `index.delete` | Asks, then deletes the index. The files of the project stay. |

A pause, a resume or a stop is done when its answer comes. While the project still opens (the first open of a large
folder takes some time), the command waits, and a notice says for which project and for what.

The editor starts a hub when none runs. `drgnx --no-ensure` does not: the editor then uses a hub that already runs, and
waits for one while none does.

The four are in the palette. An agent cannot run them. `index.delete` asks you first and sends the delete only when you
say yes. Until the editor has a window for questions, it answers every question with its default, so `index.delete` keeps
the index.

The `index` part of the window draws the state, the reason when the index waits (also when a store's disk is slow), and the
buttons that fit: pause while it is idle or running, resume while it is paused or stopped, stop while it is not stopped,
and delete always. A button runs the same command as the palette, so the delete still asks. The Search view shows this
part above its results.

## The start page

A window with no project and no file in a tab shows the start page in its editor area, and only then: once you open a
project the page is gone and does not come back on its own. It lists the recent projects, the newest first, numbered `1` to `9` for the first nine,
and an "Open folder" action. Each row shows the project's folder, with your home folder as `~`; a long path is cut in the
middle. A folder that is gone stays in the list, says "Folder not found" and has an X that takes it out of the list
(`project.forget-recent`), with its [remembered places](remembered-places.md). When the hub is away, one line at the foot of the page says why. When the hub answers, one line says what indexing runs on
("Indexing runs on the GPU (NVIDIA RTX 4090)."), or why there is no GPU for it: indexing never falls back to the CPU in
silence. The editor reads this once, when it connects; it does not change on the page until the next connection. A click on a
project opens it. Opening is local, so the page works when the hub is not there. The `welcome` part draws the page (see
[customising](customising.md)).
