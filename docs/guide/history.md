# The history of your files

drgnx keeps what you typed, pasted and deleted in your files for 90 days, on this computer only. So undo goes on after a
save, a close and a restart ([type in a file](typing.md)). A private file has no history: one on your deny list, one with
the name of a secret file, and one that git ignores.

## Delete a text everywhere

You pasted a key into a file and deleted it again. It is still in the history of the file, and perhaps among the pieces of
the [Clipboard](clipboard.md). The command **Delete a text everywhere** (`history.forget-text`, in the palette) finds it:

- Select the text in the file first, or start the command with nothing selected and type the text.
- In the Clipboard, select the piece. When a file has it too, the piece says `It is still in the history of config.rs.`
  with the link **Delete it everywhere…**.

The page shows each place that has the text, before it deletes anything:

- **drgnx deletes it here**: the Clipboard, the history of each file, the parts of a text that were set aside, a history that
  is damaged, and what the hub has. A kept text and a copy from before a save are here too. They are whole texts, so they
  are not selected at first.
- **It stays here**: a text that is not saved yet (delete it in the window), the file itself (with the line), a commit of
  git, the work of an agent, and the backups that drgnx made before an update. **Delete the whole set** deletes such a
  backup. drgnx does not look into them.

| To | VS Code | Emacs |
|---|---|---|
| the next or the previous place | `down`, `up` | `C-n`, `C-p` |
| select a place, or not | `space` | `space` |
| delete the whole set of the row | `enter` | `enter` |
| delete the text at the selected places | `ctrl+enter` | `C-RET` |
| go back | `escape` | `C-g` |

There is no way back. After the delete, drgnx looks at all places again and shows what is left. When one place fails, the
page names it, and you can delete again. The undo of a file does not give the text back: its steps that had the text are gone,
and so are all steps before them.

Other programs and the backups of this computer can also have the text. If it is a key or a password, change it.

## Your own backup

drgnx makes no backup of the history. When you make one of your home folder, leave these two folders out, or a deleted
text can come back from it:

- `~/.local/state/drgnx/text-history`: the history of your files and the pieces of the Clipboard;
- `~/.local/state/drgnx/streams`: what is not saved yet, and what the hub knows of it.

With another profile, or with `XDG_STATE_HOME`, they are in [that folder](folders.md).
