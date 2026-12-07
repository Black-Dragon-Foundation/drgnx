# Projects and files

Open a folder or a file from the command line (`drgnx PATH`) or with a command. The editor does not wait for the hub to
open either one.

## What a project is

- A folder is its own project.
- A file opens its project: the nearest folder above the file that has a `.git`. When no folder above it has one, the
  project is the file's own folder.
- The project's root is the real path. A link to a folder and the folder are the same project.
- The window's title is the project's name: the name of its folder.

## Commands

| Command | What it does |
|---|---|
| `project.open` | Opens the folder in `path`. |
| `project.open-recent` | Opens the recent project at `index` (0 is the newest). |
| `file.open` | Opens the file in `path`, read only. |

All three are in the palette. An agent cannot run them.

## The recent list

The editor keeps the recent projects in `recent.toml` in its state folder (`schema = 1`, one `[[project]]` row with a
`path` per project, the newest first, at most 50). The editor is the only program that writes it.

- Opening a project puts it first. A project that is in the list moves to the front.
- The editor keeps a copy of the last good list in `recent.toml.good`. When `recent.toml` is not TOML any more, the
  editor reads the copy, and the next open writes the list again.
- A file with another `schema` is not changed. The editor says the file and the line, and does not write the list.

The recent list is not the runners' project list (`ratatoskr jobs`).
