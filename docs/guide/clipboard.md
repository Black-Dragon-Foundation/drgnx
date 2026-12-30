# The Clipboard

The Clipboard has what you copied and cut, in all windows and projects, and what you deleted. The "Emacs key" columns are for the keys of the setting
`keys.profile = "emacs"` ([turn them on](typing.md#turn-on-the-emacs-keys)). Open it with `Ctrl+Alt+V`
(Emacs keys: `C-c v`), or with **Open the Clipboard** in the palette. It opens in a tab of the window.

## Paste a piece

The keys go to the list, and the newest piece is selected. Move with the arrows. The text that you worked in last shows what
a paste would put in, before it is there. `Enter` pastes the piece at the cursors and goes back to your text; `Shift+Enter`
pastes and stays in the Clipboard. A double click pastes too.

| Key | Emacs key | What it does |
|---|---|---|
| `Enter` | `RET` | paste, and go to the text |
| `Shift+Enter` | `S-RET` | paste, and stay |
| `Space` | `SPC` | give the piece a [mark](#paste-several-pieces), or take it away |
| `Ctrl+C` | `M-w` | copy the piece, or the part of its text that you selected |
| `F12` | `M-.` | show the file and the line that it is from |
| `Shift+Delete` | `S-delete` | delete the piece |
| `Esc` | `C-g` | clear the search, then go back to your text |
| `Tab` | `TAB` | go on to the next part: list, text, buttons, search, filters |

When no text can take a paste, `Enter` copies the piece.

If your text changed at the place of the preview, the Clipboard says `The text changed here. Look again.` and pastes
nothing. Press `Enter` again to paste.

## Paste an older piece without leaving the text

`Ctrl+Shift+V` (Emacs keys: `M-y`) opens a small list of the pieces over your text. The first row is what `Ctrl+V` pastes
now, and the second one is selected. Its text shows at the cursors, and is not in the file yet. `Enter` puts it in.

| Key | Emacs key | What it does |
|---|---|---|
| `Ctrl+Shift+V`, `Down` | `M-y`, `C-n` | the next older piece |
| `Up` | `C-p` | the next newer piece |
| `Enter` | `RET` | paste |
| `Alt+R` | `M-r` | directly after a paste: put this piece in the place of it |
| `Alt+I` | `M-i`, `C-c i` | paste the lines with the indent of this place, or as they were copied |
| `Tab`, `Shift+Tab` | `TAB`, `S-TAB` | all pieces, the deleted ones, the pinned ones |
| `Ctrl+Enter` | `C-RET` | open the Clipboard with the same search and the same row |
| `Esc` | `C-g` | close the list; nothing changed |

Type a letter to search. A paste from the list does not change the clipboard of your desktop. When another program copied
last, drgnx asks it for its text first; an `Enter` before the text is there waits for it.

The list opens in a field too. A piece of several lines goes in as one line there. `Ctrl+V` (`C-y`) pastes in a field as
well, and `Ctrl+C` and `Ctrl+X` (`M-w`, `C-w`) copy and cut what is selected there ([in a field](typing.md#in-a-field)).
What you copy or cut in a field is a piece with "a text field" as its place. It stays in memory only, because nothing says
that the disk may have it. The field of the page that deletes a text is different: its copy gets the mark of a secret, and
it is no piece.

`Ctrl+K Ctrl+V` (`C-c y`) pastes with the indent of the place, without the list.

**With Emacs keys**, `M-y` directly after `C-y` puts the next older piece in the place of the one that you pasted. The list
only shows where you are then, and your next key closes it. `C-y` goes on to paste the piece that you chose, until you copy or
kill something. After another command `M-y` opens the list.

## Paste several pieces

`Space` gives the selected piece a mark with a number; a second `Space` takes it away. With as many cursors as marked pieces,
`Enter` puts one piece at each cursor, in the order of the numbers, and the previews in your text have the same numbers. With
any other count all marked pieces go in one after the other, each on a new line. One undo takes all of them away. With no text
to paste into, `Enter` copies them as one text.

The marks stay when you close the Clipboard. In the small list `Ctrl+Shift+V` then starts at the next marked piece, and says
which one it is (`Paste 2 of 3`), so you can paste them one after the other into different files. A paste takes the mark away.

## Copy more to the end

**Copy to the end of the last piece** (`edit.copy-append` in the palette; Emacs keys: `C-M-w`) puts the selection at the end of
the newest piece. The clipboard and the list then have the two as one text.

## Pin, name and edit a piece

| Key | Emacs key | What it does |
|---|---|---|
| `Alt+P` | `C-c p` | pin the piece, or take the pin away |
| `F2` | `F2` | give the piece a name; a named piece is pinned |
| `Ctrl+E` | `C-c e` | edit its text |

A pinned piece stays until you delete it, and has no limit of time. The search finds a name too. A deleted text that you pin or
name is a piece from then on, and stays when drgnx closes, unless it is from a private file.

In an edit the keys are those of a text. `Ctrl+Enter` (`C-RET`) pastes the result, and `Esc` (`C-g`) goes out. When you
changed the text, `Esc` asks before it drops your words: `Enter` goes on with the edit. The result is a new piece, and the old
one stays. When you select another row, the result is kept too. A text above 1 MiB cannot be edited here.

## Find a piece

Type a letter in the list: it goes to the search. All words that you type must be in the text, the name or the place of the
piece. `Down` goes back to the list. The filters show only what was copied, deleted, or copied in another program, and only
what is from the project of this window.

In a narrow tile the filters are behind one button, which says what is on (`Deleted, this project`), and `Tab` shows the text
of the piece in the place of the list. **Back to the list** or `Esc` goes back.

## Deleted text

Text that you deleted from a file is in the list too, when it was a selection, a whole line, or 20 characters or more. A
delete does not change the clipboard of your desktop. Deleted text stays here for 90 days (`history.days`), also after you
close the file and drgnx. A file with a secret name, on your private list or ignored by git leaves nothing here.

With Emacs keys, `C-k`, `C-S-backspace`, `M-d` and `M-backspace` [kill](typing.md#words-lines-and-indents): the text is in the
list too, and `C-y` puts it in again.

**Paste the last deleted text** (`edit.paste-deleted` in the palette) puts the newest deletion in at the cursor, without the
list. When a search in the Clipboard finds nothing, **Look in History** looks for the same words in the
[older changes](history.md#look-at-the-older-changes) of the project.

## Delete a piece

`Shift+Delete` takes the piece out of the list and out of the files of drgnx. When its text is on the clipboard and drgnx put
it there, the clipboard is empty then. `Enter` on its row brings it back, until you close the Clipboard.

Deleted text is a part of the history of its file, so it does not go alone. The row says `It is still in the history of
gateway.rs.`, and so does a piece whose text a file had. **Delete it everywhere…** shows each place that has the text and
deletes it there ([the history of your files](history.md)).

The command **Delete all pieces** asks one time and says how many. Pinned pieces stay. The pieces do not come back.

For a pinned piece drgnx asks first. The keys are then on **Keep it**: `Enter` or `Esc` keeps the piece. Press the right
arrow and `Enter` to delete it. You can bring it back in the same way, until you close the Clipboard.

## What is not kept

- A text of a file with a secret name or on your private list (`.env`, for example) is never kept. While it is on the
  clipboard, the first row says `Secret text · not kept`, and you can still paste it.
- A text that holds a key or a token that drgnx knows (a private key block, a cloud key id, a GitHub or a Slack token) is
  treated the same way, whatever its file, also when it comes from another program. A deletion that holds one is not in
  the list.
- A text of a file that git ignores stays until drgnx closes, and is on no disk.
- A text that you paste from another program into a file goes by that file: into a private one it is not kept, and into
  one that git ignores it stays until drgnx closes.
- A text above 16 MB is not kept.
- A picture is not kept.

The command **Keep nothing new, or keep again** pauses the Clipboard in all windows. The status bar says
`Nothing is kept`; click it to go on. The end of drgnx ends the pause too.

No agent and no extension can read the Clipboard.

## Other programs

drgnx keeps what you paste from another program, and the text that such a program has on the clipboard when you open the
Clipboard. With the setting `clipboard.outside` (off at first; an empty Clipboard has a switch for it) it also keeps their
newest copy when you come back to a window of drgnx. A text that its program marks as a secret, such as a password, is never
kept. Programs that manage the clipboard go on to work: drgnx tells them which copies are secret.

## Limits

| Setting | Default | What it limits |
|---|---|---|
| `clipboard.pieces` | 1000 | how many pieces are kept |
| `clipboard.days` | 30 | the days after the last use of a piece |
| `clipboard.limit-mib` | 64 | the text of all pieces, in MiB |
