# The Clipboard

The Clipboard has what you copied and cut, in all windows and projects, and what you deleted. Open it with `Ctrl+Alt+V`
(Emacs keys: `C-c v`), or with **Open the Clipboard** in the palette. It opens in a tab of the window.

## Paste a piece

The keys go to the list, and the newest piece is selected. Move with the arrows. The text that you worked in last shows what
a paste would put in, before it is there. `Enter` pastes the piece at the cursors and goes back to your text; `Shift+Enter`
pastes and stays in the Clipboard. A double click pastes too.

| Key | Emacs key | What it does |
|---|---|---|
| `Enter` | `RET` | paste, and go to the text |
| `Shift+Enter` | `S-RET` | paste, and stay |
| `Ctrl+C` | `M-w` | copy the piece, or the part of its text that you selected |
| `F12` | `M-.` | show the file and the line that it is from |
| `Shift+Delete` | `S-delete` | delete the piece |
| `Esc` | `C-g` | clear the search, then go back to your text |
| `Tab` | `TAB` | go on to the next part: list, text, buttons, search, filters |

When no text can take a paste, `Enter` copies the piece.

If your text changed at the place of the preview, the Clipboard says `The text changed here. Look again.` and pastes
nothing. Press `Enter` again to paste.

## Find a piece

Type a letter in the list: it goes to the search. All words that you type must be in the text, the name or the place of the
piece. `Down` goes back to the list. The filters show only what was copied, deleted, or copied in another program, and only
what is from the project of this window.

In a narrow tile the filters are behind one button, which says what is on (`Deleted, this project`), and `Tab` shows the text
of the piece in the place of the list. **Back to the list** or `Esc` goes back.

## Deleted text

Text that you deleted from a file is in the list too, when it was a selection, a whole line, or 20 characters or more. A
delete does not change the clipboard of your desktop. Deleted text stays here until drgnx closes, also when you close the
file. A closed file with a secret name, on your private list or ignored by git leaves nothing here.

With Emacs keys, `C-k`, `M-d` and `M-backspace` [kill](typing.md#words-lines-and-indents): the text is in the list too, and
`C-y` puts it in again.

## Delete a piece

`Shift+Delete` takes the piece out of the list and out of the files of drgnx. When its text is on the clipboard and drgnx put
it there, the clipboard is empty then. `Enter` on its row brings it back, until you close the Clipboard. While a file is open,
its deleted texts are in its undo steps, so they cannot be deleted here. When it is closed, they can, and they do not come
back.

For a pinned piece drgnx asks first. The keys are then on **Keep it**: `Enter` or `Esc` keeps the piece. Press the right
arrow and `Enter` to delete it.

## What is not kept

- A text of a file with a secret name or on your private list (`.env`, for example) is never kept. While it is on the
  clipboard, the first row says `Secret text · not kept`, and you can still paste it.
- A text that holds a key or a token that drgnx knows (a private key block, a cloud key id, a GitHub or a Slack token) is
  treated the same way, whatever its file, also when it comes from another program. A deletion that holds one does not stay
  in the list after its file closes.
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
