# Remembered places

drgnx opens as you left it. After a quit, a restart of the computer, an update or a crash you get back:

- the window with its size, also when it filled the screen;
- the project, the tiles, the tabs and which tab shows;
- your place in each file: the lines that show, the cursors, the selections and the folds;
- the Explorer: the open folders, the selected row and "Changed files only";
- the Agents panel: the selected agent, the open groups, and your place in each conversation, also in a tab;
- the Clipboard page and the History views, with their filters and the selected row;
- the last 20 tabs that you closed, and the last 20 commands of the palette.

Text that you did not save and messages that you did not send come back too; they are kept apart from the places ([Projects and files](projects.md)).

A search, a filter, a question, a menu, the card of the search field and the page "Delete a text" do not come back.

## Each project has its own tabs

When you open another folder in a window, the tabs of the first project go away with it. They come back when you open it again.
A file of another project opens as a tab, and the project stays: the tab then belongs to the project of the window.

If text of the first project is not saved, one notice says so. The text is kept.

## What a start shows

The setting `start.show` says what comes when drgnx starts:

| Value | What comes |
|---|---|
| `"as-left"` (as I left it) | The window, files and places of the last time. This is the default. |
| `"start-page"` | Only the start page. A project that you open there comes with its tabs. |

`drgnx FOLDER` opens that folder as you left it. `drgnx FILE` opens the window as you left it, with the file as one more tab.

## When something is not there

- **A file is gone.** Its tab stays, with the name crossed out, and says at which line you were. When the file comes back, it opens
  there. "Find" looks for its name with quick open.
- **You have no right to read a file.** The tab says so. "Try again" reads it again.
- **A file has changed.** You are at the same line, or at the last one if the file is shorter now. Folds are open.
- **The project's folder is gone.** The Explorer says "Folder not found". The project comes back with the folder. If you moved
  it, "Open folder…" takes the new place, and all tabs come along.
- **The places cannot be read.** The start page says so. Your files and your unsaved text are safe.

## When drgnx stops at its start

A file can make drgnx stop. If that happens two times in a row, the next start reads no file. Each tab then says that its file is not
open yet:

- "Open NAME" opens this file only. If drgnx stops again, this file is the cause, and it waits at the next start too.
- "Open all as before" opens all of them. This can make drgnx stop again.

## Closed tabs

`tab.open-closed` ("Open the closed tab again") opens the tab that you closed last in this window, at its place. Each use opens the
one before.

## Forget them

`places.forget` ("Forget all remembered places…") forgets the tabs and places of closed projects, the closed tabs and the last
commands of the palette. It asks first. What is open now stays, and your files do not change.

To forget one project, take it out of the recent list ("Forget").

## Your privacy

drgnx keeps the names of the files that were open and where you were in them, for 50 projects. The names of private files are in
it too. It does not keep the text of your files, your searches or your messages.

The places are in the folder `windows` of drgnx's state folder, on this computer only. Other users cannot read the folder, and
neither can an agent that drgnx runs. An agent that you start outside drgnx, for example in a terminal, runs as you and can read it.
