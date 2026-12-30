# The window

drgnx draws its own title row. From left to right it has the project's name, the search field, a note when an agent needs
you, and the window's buttons.

- **The project's name** opens the list of projects ([projects](projects.md)).
- **The search field** opens the card of files, commands and the groups File, Edit, View and so on
  ([the palette](palette.md)). A narrow window has a shorter field, and in the end only its icon.
- The branch of the project stands in the status bar, with the commits that it is ahead and behind. It follows a switch in
  a terminal, and a linked worktree shows its own branch. A checkout of a commit with no branch shows the start of the
  commit, and a folder with no git shows nothing there.
- A right click on most parts of the window opens [a menu](menus.md).

## Move it, and change its size

| What you do | What the window does |
|---|---|
| press on the title row and move the pointer | it moves; on the project's name and on the search field too |
| click two times on a free part of the title row | it takes the whole display, or goes back to its size (`window.maximise`) |
| right click on a free part of the title row | your desktop shows its menu for the window |
| press on an edge or a corner and move the pointer | its size changes; the pointer shows in which direction |

A part of the title row is always free, also in a narrow window. A window that takes the whole display has no edges to
take, and one that the desktop put at the side of a display has none at that side.

On macOS the system's title bar moves the window, and the edges are the system's.

The desktop's title for the window is the file that shows and the project: `main.rs, aurora`.
