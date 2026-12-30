# The history of your files

drgnx keeps what you typed, pasted and deleted in your files for 90 days, on this computer only. So undo goes on after a
save, a close and a restart ([type in a file](typing.md)). A private file has no history: one on your deny list, one with
the name of a secret file, and one that git ignores. When a file becomes private, its history is deleted, and the History of
the project does not list it. If drgnx cannot delete it, it tells you.

## Look at the older changes

`Ctrl+Alt+Z` (Emacs keys, [which you can turn on](typing.md#turn-on-the-emacs-keys): `C-c h`), or **Show history** in the palette, shows the changes of the file in the place of its text.
The newest one is at the top of the list. The text beside the list shows what is different: a line with `−` is in the text of
now and goes, a line with `+` comes back. Your file does not change while you look. `Esc` goes back to the text.

The list has your changes and those of agents and other programs, and between them the moments: a save, a commit, tests that
ran, another branch. What you typed in one place is one row; the right arrow shows its single changes. A change that you
undid is there too: `undone: you typed 3 lines`.

- **Selection**, **File**, **Project** say whose changes the list has. With lines selected, the History starts with the changes
  of these lines only.
- **Open the History of the project** (`history.open-project`) shows the newest changes of all files, also of deleted ones, in a
  tab. On a deleted file, `Enter` makes it again with its last text. On another change it opens the History of the file.
- Type to search a text that came in or went. `@14:30`, `@10m`, `@2h` and `@yesterday` go to a time.

Three words under the text say what to do with the selected change:

| | What you see | What `Enter` does |
|---|---|---|
| **Go back** | the text as it was before the change | gives this text |
| **Take out** | the text without this one change, with all later ones | takes only this change out |
| **Compare** | what is different between then and now | nothing |

With lines of the older text selected, `Enter` takes only these lines. All of it is one step: one undo takes it back.

**Take out** asks at a place that a later change touched too. **Leave this place** keeps the text of now there, **Take the old
text** gives the one from before. It writes nothing before each place has an answer. drgnx finds the lines of an agent or of
another program by a comparison of the texts, so look at each place.

When the text changes while you look, at a place that the picture shows, the first `Enter` only shows the new state.

| To | VS Code | Emacs |
|---|---|---|
| open the History; again: the next older change | `ctrl+alt+z` | `C-c h`, `C-M-z` |
| the next older or newer change | `down`, `up`, `ctrl+z`, `ctrl+shift+z` | `C-n`, `C-p`, `C-/` |
| the next older or newer moment (a save, a commit, tests) | `alt+down`, `alt+up` | `M-n`, `M-p` |
| the next or the previous place that is different | `f7`, `shift+f7` | `f7`, `S-f7` |
| show or hide the single changes of a row | `right`, `left` | `right`, `left` |
| choose Go back, Take out or Compare | `shift+right`, `shift+left` | `S-right`, `S-left` |
| do it | `enter` | `RET` |
| search, then close | `escape` | `C-g`, `escape` |

In a narrow tile one row over the text has the change, and `…` shows the rest.

Two more commands work on the text without the list:

- **Go back to the last save** (`history.last-save`) gives the text of the last save.
- **Undo in the selection** (`edit.undo-in-selection`; Emacs keys: `C-/` with a region) takes your newest change in the selected
  lines back, and leaves all other text. The key again goes further back.

## Where the history has a hole

The list says when nothing was kept: a pause, a time when the history was off, a change that was too large. The text from before
such a time is not known. You see only what each older change took out and put in, and you can copy it. A secret that was not
kept shows as dots.

**Delete the history of this file** (`history.forget-file`) and **of this project** (`history.forget-project`) delete the older
changes after one question, which says how many go. There is no way back. The files and their unsaved text stay.

## Delete a text everywhere

You pasted a key into a file and deleted it again. It is still in the history of the file, and perhaps among the pieces of
the [Clipboard](clipboard.md). The command **Delete a text everywhere** (`history.forget-text`, in the palette) finds it:

- Select the text in the file first, or start the command with nothing selected and type the text.
- In the Clipboard, select the piece. When a file has it too, the piece says `It is still in the history of config.rs.`
  with the link **Delete it everywhere…**.

The page shows each place that has the text, before it deletes anything:

- **drgnx deletes it here**: the Clipboard, the history of each file, and what the hub has. Only the changes with the text go.
  Some places go only as a whole: the text of a file that was set aside, a damaged history, a kept text, a copy from before
  a save or before an undo of an agent's work, and a message to an agent that is not sent. Their rows say so (`the whole text goes`), and they are not selected at first, because more is lost there than the
  text that you look for.
- **It stays here**: a text that is not saved yet (delete it in the window), the file itself (with the line), a commit of
  git, the work of an agent, and the backups that drgnx made before an update. **Delete the whole set** deletes such a
  backup after a question: all that drgnx kept before that update goes. drgnx does not look into them.

| To | VS Code | Emacs |
|---|---|---|
| the next or the previous place | `down`, `up` | `C-n`, `C-p` |
| select a place, or not | `space` | `space` |
| delete the whole set of the row | `enter` | `enter` |
| delete the text at the selected places | `ctrl+enter` | `C-RET` |
| go back | `escape` | `C-g` |

There is no way back. After the delete, drgnx looks at all places again and shows what is left. When one place fails, the
page names the places that were cleaned and the ones that were not, and you can delete again. The undo of a file does not give
the text back: its steps that had the text are gone, and so are all steps before them.

drgnx does not look in the conversations with agents. Other programs and the backups of this computer can also have the text. If it is a key or a password, change it.

## Your own backup

drgnx makes no backup of the history. When you make one of your home folder, leave these two folders out, or a deleted
text can come back from it:

- `~/.local/state/drgnx/text-history`: the history of your files and the pieces of the Clipboard;
- `~/.local/state/drgnx/streams`: what is not saved yet, and what the hub knows of it.

With another profile, or with `XDG_STATE_HOME`, they are in [that folder](folders.md).
