# Type in a file

Open a file ([read a file](reading-files.md)), click in its text and type. The text on the screen changes at once. The file
on the disk changes only when you save.

## Turn on the Emacs keys

The editor starts with the VS Code keys. To use the Emacs keys, run **Use the Emacs keys** in [the palette](palette.md) (it is
also in the **View** group), or write this line in your settings file ([settings](settings.md)):

```toml
keys.profile = "emacs"
```

**Use the VS Code keys**, or `keys.profile = "vscode"`, brings the VS Code keys back. The command whose keys are on says
**On**. A change works at once in every window, with no restart; a chord that you have half typed ends. The menus, the
palette and the key hints show the keys that are on. A name that is no profile keeps your keys, and a notice says which names
there are.

With the Emacs keys, `C-g` cancels as `escape` does: it closes a menu or the palette, ends a half-typed chord, ends the mark
and goes back to one cursor. These keys have no Emacs key yet: open a folder (`ctrl+o`), keep a preview (`ctrl+k enter`),
and scroll with no move of the cursor (`ctrl+up`, `ctrl+down`); their commands are in the palette. The keys that work in a
one-line field are [below](#in-a-field).

| To | VS Code | Emacs |
|---|---|---|
| move by a word | `ctrl+left`, `ctrl+right` | `M-b`, `M-f`, `C-left`, `C-right`, `M-left`, `M-right` |
| go to the start or the end of the file | `ctrl+home`, `ctrl+end` | `M-<`, `M->`, `C-home`, `C-end` |
| go to the Agents panel | `ctrl+l` | `C-c a` |
| start a new agent | `ctrl+shift+a` | `C-c n` |
| stop what the agent does, in the panel | `ctrl+shift+backspace` | `C-c k` |
| answer the question of an agent: allow once, deny | `ctrl+enter`, `escape` | `C-RET`, `escape`, `C-g` |

## The keys

| To | VS Code | Emacs |
|---|---|---|
| select all | `ctrl+a` | `C-x h` |
| start a new line | `enter` | `RET` |
| delete the character before the cursor | `backspace` | `backspace` |
| delete the character after the cursor | `delete` | `delete`, `C-d` |
| cut the selection | `ctrl+x` | `C-w` |
| copy the selection | `ctrl+c` | `M-w` |
| paste | `ctrl+v` | `C-y` |
| undo | `ctrl+z` | `C-/`, `C-x u` |
| redo | `ctrl+y`, `ctrl+shift+z` | `C-?` |
| save | `ctrl+s` | `C-x C-s` |

Each of these is a command too: look in [the palette](palette.md) for `edit.undo`, `edit.redo`, `edit.cut`,
`edit.paste`, `edit.newline`, `edit.delete-backward`, `edit.delete-forward` and `file.save`.

- Text that you type or paste takes the place of the selection. With a selection, a delete key deletes the selection.
- A key such as `C-x C-s` is two keys, one after the other. Press the second one within 2 seconds.
- A new line has the line ends of the file. The editor does not change the other line ends.
- A paste can take a moment, because a different program gives the text. The status bar then says "Waiting for the
  clipboard". You can type on: the text goes in where the cursor was when you pressed the key. A command that changes the
  text, or a save, waits for the paste, and so does what you type after that command. To stop the wait, press `escape` (`C-g`
  in Emacs keys): what waited is then done without the paste. When the program closes first, or the file changes on the disk,
  a notice says that the paste did not run.

## Words, lines and indents

| To | Command | VS Code | Emacs |
|---|---|---|---|
| delete the word before the cursor | `edit.delete-word-backward` | `ctrl+backspace` | `M-backspace`, `C-backspace` |
| delete the word after the cursor | `edit.delete-word-forward` | `ctrl+delete` | `M-d`, `C-delete` |
| delete to the end of the line | `edit.delete-to-line-end` | `ctrl+k ctrl+k` | `C-k` |
| indent | `edit.tab`, `edit.indent` | `tab`, `ctrl+]` | `TAB`, `C-x TAB` |
| take one level of the indent away | `edit.outdent` | `shift+tab`, `ctrl+[` | `S-TAB` |
| delete the line | `edit.delete-line` | `ctrl+shift+k` | `C-S-backspace` |
| move the line up or down | `edit.move-line-up`, `edit.move-line-down` | `alt+up`, `alt+down` | `M-up`, `M-down` |
| copy the line up or down | `edit.copy-line-up`, `edit.copy-line-down` | `ctrl+shift+alt+up`, `ctrl+shift+alt+down` | `M-S-up`, `M-S-down` |
| join the line with the next one | `edit.join-lines` | `ctrl+k j` | `C-c j` |
| join the line with the one before | `edit.join-line-above` | `ctrl+k shift+j` | `M-^` |
| start a new line below or above | `edit.insert-line-below`, `edit.insert-line-above` | `ctrl+enter`, `ctrl+shift+enter` | `C-RET`, `C-S-RET` |

- With Emacs keys the deletes of a word, of the rest of a line and of a line are the commands `edit.kill-word-backward`,
  `edit.kill-word-forward`, `edit.kill-to-line-end` and `edit.kill-line`: `C-y` puts the text in again, until you copy
  something, and `M-y` after it gives the earlier ones. The clipboard of your desktop does not change. Kills one after the
  other are one text.
- The indent is the one that the file has: tabs, or a number of spaces. The status bar shows it. A file with no indent gets
  4 spaces.
- With a selection over more than one line, `tab` indents these lines.
- A new line starts with the indent of the line before. After an opening bracket, such as `{`, it gets one level more. A line
  that has only blanks loses them when you go on to the next one.
- `tab` stays in the text. To move to the next part of the window press `f6`, and to go back `shift+f6`. These are the
  commands `focus.next` and `focus.previous`. The parts are the view at the left, each tile, the Agents panel and the panel
  at the bottom, and `f6` goes round them. In a dialog or a list over the window, and in a window with one part only, it
  goes to the next control. In a part, `tab` goes to the next control, except in the text of a file.

## Move through the text

Each move has a twin that selects: `cursor.NAME` and `select.NAME`. With several cursors each one moves.

| To | Command | VS Code | Emacs |
|---|---|---|---|
| go to the first letter of the line, and from there to column 0 | `cursor.line-home` | `home` | |
| go to the first letter of the line | `cursor.line-text` | | `M-m` |
| go to the empty line above or below the paragraph | `cursor.paragraph-up`, `cursor.paragraph-down` | | `M-{`, `C-up`, `M-}`, `C-down` |
| go to the other bracket | `cursor.bracket` | `ctrl+\|`, `ctrl+k b` | `C-c %` |
| go to the other end of the selection | `cursor.swap-mark` | | `C-x C-x` |
| show the line of the cursor in the middle, then at the top, then at the bottom | `view.recenter` | | `C-l` |
| put the cursor in the middle of the view, then at the top, then at the bottom | `cursor.view-spot` | | `M-r` |
| select the line | `select.line` | `ctrl+k l` | |
| select the paragraph | `select.paragraph` | | `M-h` |
| fold or unfold the block | `fold.toggle`, `fold.close`, `fold.open` | `ctrl+k ctrl+l`, `ctrl+{`, `ctrl+}` | `C-c C-f`, `C-c @ C-h`, `C-c @ C-s` |
| fold or unfold every block | `fold.all`, `fold.none` | `ctrl+k ctrl+0`, `ctrl+k ctrl+j` | `C-c @ C-t`, `C-c @ C-a` |

A bracket is found by the text alone: a bracket in a comment or in quotes counts too. With the cursor at no bracket,
`cursor.bracket` goes to the end of the pair around it.

## Exchange, case and delete up to a letter

| To | Command | Emacs |
|---|---|---|
| exchange the two letters at the cursor | `edit.swap-letters` | `C-t` |
| exchange the words at the cursor | `edit.swap-words` | `M-t` |
| exchange the line with the one above it | `edit.swap-lines` | `C-x C-t` |
| capital letters, small letters, first letter capital | `edit.upper`, `edit.lower`, `edit.capital` | `M-u`, `M-l`, `M-c` |
| delete from the cursor up to and with a letter that you type next | `edit.kill-to-letter` | `M-z` |

With VS Code keys these commands are in the command palette. Case changes the selection; with none, the rest of the
word. In a one-line field these work too. yet.

## Comment lines

`edit.toggle-comment` (`ctrl+/`, `M-;` in Emacs keys) puts the comment sign of the language before each selected line that
has text, at the smallest indent of them. When all of them are comments already, it takes the signs away. A language with
no sign for one line, such as CSS or HTML, gets its two signs round the lines.

## Several cursors

| To | Command | VS Code | Emacs |
|---|---|---|---|
| add a cursor above | `cursor.add-above` | `ctrl+alt+up`, `alt+shift+up` | `C-M-up` |
| add a cursor below | `cursor.add-below` | `ctrl+alt+down`, `alt+shift+down` | `C-M-down` |
| select the word, then its next place too | `cursor.next-match` | `ctrl+d` | `C->` |
| leave this place out and go to the next | `cursor.skip-match` | `ctrl+k ctrl+d` | `C-c C->` |
| select all the places | `cursor.all-matches` | `ctrl+shift+l`, `alt+f3` | `C-c C-<` |
| put a cursor at the end of each selected line | `cursor.each-line` | `alt+shift+i` | `C-c l` |
| take the last change of the cursors back | `cursor.undo` | `ctrl+u` | `C-c u` |
| go back to one cursor | `cursor.single` | `escape` | `C-g`, `escape` |

With the mouse: hold `alt` and click to add a cursor. Click a cursor in the same way to remove it; the last one stays. Hold
`alt` and `shift` and drag to select a column.

- What you type, delete or paste happens at each cursor, and one undo takes it back at all of them.
- The newest cursor is the main one. The view goes with it, and the first `escape` keeps it. A second `escape` ends its
  selection.
- Cursors that come to the same place become one.
- A copy with several selections has one part for each. When you paste it with the same number of cursors, each cursor gets
  its part.
- The status bar says how many cursors there are, and how many of them are outside the view. The scroll bar shows a mark for
  each.
- The limit is 10,000 cursors. A command that asks for more adds none, and a notice says so.
- Each pane has its own cursors, also when two panes show one file.

## Find in a file

Options, while the card has the keys: `alt+c` case, `alt+w` whole words, `alt+r` pattern (`M-s c`, `M-s w`, `M-s r` in
Emacs keys). Small letters find both cases; a text with a capital letter is exact. A pattern looks at one line at a time.
`ctrl+h` (`M-%`) shows the replace field: `enter` replaces the current match, `ctrl+alt+enter` (`C-M-RET`) replaces every
one as one step. In the new text of a pattern `$1`, `${name}` and `\1` are its groups.
`alt+l` (`M-s l`) counts and replaces only inside what was selected when the card opened.

A small card at the top right of the text looks for a text in the file. No line moves when it opens. Text that is
selected on one line is what it looks for; with no selection the field has the text of the last time.

| To | VS Code | Emacs |
|---|---|---|
| open Find; with Find open, change between its field and the text | `ctrl+f` | `C-s` in the text |
| next, previous match | `enter`, `shift+enter`, `f3`, `shift+f3` | `C-s`, `C-r` |
| close and stay at the match, which is selected | `escape` | `RET` |
| close and go back to where you were | `shift+escape` | `C-g`, `escape` |
| a cursor at each match | `alt+enter` | `M-RET` |

While you type, the file shows the first match at or after the place where you were, and marks the others. Your
cursors do not move until you go. The card says which match this is of how many. With no match the text goes back to
where you were. When the text has the keys, `escape` first makes one cursor of several, and then closes the card.

## Undo

- One undo takes back one word that you typed, with the blanks after it. A step ends also when you move the cursor, start a
  new line, paste, save or run another command. Deletes in one direction go back word by word too.
- An undo takes back your own changes only. What an agent or a different program changed in the file stays.
- After an undo, a redo brings the change back, until you type again. When there is no step to take back, the status bar says
  "Nothing to undo" until your next key or click.
- Undo works after a save, a close and a restart too. The status bar says when an older change is from another day.
- An undo stops where the history has a hole, and the status bar says why: a change of the file that another program
  made while it was closed, a pause, a change that was too large, a secret text, another branch of git, or the limit.
- `edit.undo-in-selection` (Emacs keys: `C-/` with a region) takes back your newest change in the selected lines only.
  The [History](history.md#look-at-the-older-changes) (`ctrl+alt+z`, `C-c h`) shows all older changes, also those of others.
- When the undo steps of a file take more than 64 MB of memory, the oldest ones go from memory. Your text stays.
- drgnx keeps the changes of your files for 90 days and at most 256 MB (settings `history.days`, `history.limit-mib`).
  `history.keep` off keeps nothing new. `history.leave-out` names files and folders, by their full path, that keep no
  history: `history.leave-out = ["/srv/work/notes"]`. Private, denied and ignored files, and secret texts, are not
  kept.
- `history.pause` stops the history (and the Clipboard) until you run it again. Nothing that you type meanwhile is
  kept, also when you save it after the pause.
- `history.forget-file` and `history.forget-project` delete the older changes of one file or of the project. The History
  opens and asks first; the keys are on "Keep it". The text of the files stays.

## In a field

The field of the palette, the filter of a view and the other one-line fields have these keys:

| To | VS Code | Emacs |
|---|---|---|
| paste | `ctrl+v` | `C-y` |
| select all of the field | `ctrl+a` | `C-x h` |
| copy, cut what is selected | `ctrl+c`, `ctrl+x` | `M-w`, `C-w` |
| delete the word before the cursor | `ctrl+backspace` | `M-backspace` |
| take the last change back | `ctrl+z` | `C-/`, `C-x u` |
| paste an older piece | `ctrl+shift+v` | `M-y` |

- The keys that move the cursor in a file by a letter, by a word, and to the start or the end of a line move it in a
  field too. With `shift` they select. A press puts the cursor where the pointer is, a drag selects, two presses
  select the word and three the whole field. What you type or paste takes the place of what is selected.
- `up` and `down` do not move the cursor of a field: they go to the list under it.
- A text that is longer than its field moves, so that the cursor is always seen.
- A pasted text goes in as one line: a line end and a tab become one blank, and other control characters go out. A paste
  gives a field 4,096 characters at most, and a notice says when the rest was left out.
- When another program gives its text late, the text goes in only if the same field still has the keys.
- With nothing selected, `ctrl+c` does what else it does there: in the Clipboard it copies the piece.
- The redo key does again what you took back. In the filter of the History, `ctrl+z` takes back what you typed while
  there is something to take back. Then it goes to an older change, as it does elsewhere in that view.
- The right button on the filter of a view opens a menu with the same rows. The fields of the palette and of the small
  list of older pieces have no menu.

## Input methods

Text that an input method composes shows underlined at the cursor. It is not in the file until you accept it. A move of
the cursor or a click ends it.

## What is not saved

| Where | Mark |
|---|---|
| the tab | a dot in the place of the close button; the button shows when the pointer is on the tab |
| the Explorer | a dot on the file's row, and a ring on a closed folder that has such a file in it |
| the status bar | "Not saved", for the file of the active pane |

You can close a tab, a window or the editor at any time: it asks nothing, and your text is kept.

- When you close a window that has such files, a notice in another window of the project says how many. "Open them"
  opens them there.
- When you start the editor again, the files are open, with your text and your cursor. One notice says so.
- After a crash it is the same. At most the last keys before the crash are lost.
- When the disk is full, you can go on typing and saving, but text that is not saved is not protected against a crash. The
  status bar says so for as long as it lasts. After such a crash the editor can also call a file unsaved, or changed, that you
  had saved: the text in the file is right.
- When the safety copy of a file cannot be read, a notice says why and shows its folder. "Copy the path" copies it. Nothing
  deletes it. The cause can be that it is damaged, that a different version of drgnx made it, or that the system refuses the
  read.

## When you cannot type

A notice says why, one time for each tab:

| The notice says | Why |
|---|---|
| "You do not have the permission to write this file." | the system refuses it |
| "This file is not UTF-8 text." | an edit could change bytes that you did not type |
| "The file has N MB, and that is too large to edit." | the limit is 64 MB |
| "Another drgnx has text of this file that is not saved." | save it there first |

## When a different program changes the file

A chat in your project changes a file that you have open in the editor itself. When another agent asks drgnx to write
it, and you have text in it that is not saved, nothing is written and the agent is told why. With nothing unsaved, the
agent writes the file as if it were closed. An editor on another machine keeps its unsaved text there, where drgnx does
not see it: the file is written, and that editor merges or asks, as below. A program that writes files itself, also one that an agent starts, is a
different program:

With no unsaved text of yours, the editor shows the new text. An undo still takes back only what you typed.

With unsaved text, the editor compares the lines:

- **Other lines changed.** They come in beside your text, and nothing asks. They have a blue ground, a short line shows where
  lines went away, and the status bar says "3 lines changed on disk". The marks of a block go when your cursor comes to it,
  and all of them go when you save. An undo never takes these lines out.
- **The same lines changed**, or the file cannot be compared. Your text stays, and a line above it, the strip, asks what to
  do. You can type on while it asks. Nothing is written before you choose: a save moves the keys to the first button of the
  strip, and the status bar says why nothing is saved. What you type then goes into your text.

| The strip says | You can choose |
|---|---|
| the file changed on disk | "See both", "Keep mine", "Keep the file's" |
| it is different on another branch | "Compare", "Keep my text", "Show the file" |
| it is not on that branch | "Keep my text", "Close the tab" |
| it is not on disk any more | "Put the file back", "Close the tab" |
| it is not text now, or too large to compare | "See your text", "Keep mine", "Keep the file's" |
| it cannot be read | "See your text", "Try again" |
| it is not saved, and why | "Try again" |

- "See both" and "Compare" show the changed lines in the place of the text: red is the file, green is your text. Press the
  button again, or `escape`, to go back.
- "Keep mine" keeps your lines where you and the file changed the same ones. The other lines that changed in the file come in
  beside your text, with their marks. One undo takes the choice back, and the strip asks again.
  You cannot take it back after a save. After a new start of the editor you can do it only when the choice brought lines
  in: else an undo takes back what you typed before the choice, and the choice stays.
- When the editor cannot tell which lines changed, the strip says that the two texts cannot be joined. Then "Keep all of mine"
  keeps your whole text, and a save writes it over all that the file has. "See both" shows in red the lines that go away.
  For a file that is not text now, or too large to compare, "Keep mine" does the same.
- A file that is not on the disk any more has its name crossed out in the tab and in the Explorer, until you close the tab or
  put the file back.
- "Keep my text" keeps your whole text over the file of the other branch.
- After each of these choices nothing is written until you save.
- "Put the file back" keeps your text too. The file is there again when you save.
- "Keep the file's", "Show the file" and "Close the tab" take your text out of the window. It is in Kept texts first, but
  not for a private file ([Kept texts](#kept-texts)).
- The commands of the strip also work when the keys are elsewhere, as in the Clipboard beside your file: they are of the
  file whose strip shows, when one strip shows.
- When you go back to the branch that your text was made on, and the text of that file has no other change, your text comes
  back by itself.

| To | Command | VS Code | Emacs |
|---|---|---|---|
| go to the strip; `tab` goes to its next button, `escape` back to the text | `strip.focus` | `ctrl+f6` | `C-f6` |
| compare | `file.compare` | | |
| keep your text | `file.keep-mine` | | |
| keep the file's text | `file.keep-disk` | | |
| close the tab of a file that is gone | `file.close-changed` | | |
| keep your text, when the strip asks once more | `file.go-back` | | |
| look at the file again | `file.look-again` | | |
| open the files that ask and that no pane shows | `file.open-changed` | | |
| see the kept texts | `file.show-kept` | | |

The commands with no key are in [the palette](palette.md), and you can give them one ([settings](settings.md)).

When the file is in no pane, a notice says that it changed, one time for each question. The status bar says it too, for as
long as a file asks: click the words to open the file, or the list when there are more.

## Kept texts

`file.show-kept` lists the texts that you did not save and that left their window: the file, how many lines are different, why
it was kept, and when. `enter` opens the file and compares the two. The key for a copy copies the text. drgnx never deletes a
kept text. They are in the folder `kept` beside the safety copies ([drgnx's folders](folders.md)).

A private file (git ignores it, it is on your deny list, or it has the name of a secret file) has no kept text. When you
choose "Keep the file's", "Show the file" or "Close the tab" for such a file, the strip asks once more: your text will be
lost, and you cannot get it back. "Go back" (or `escape`) keeps your text in the window. "Lose my text" takes it out. The
strip asks the same when drgnx cannot tell whether the file is private, and when your text, or the file's text that you
started from, has a secret inside (a key or a token), whatever the file's name is.

For a text with a secret inside, the strip says: "So drgnx does not keep your unsaved text for you, and it will be lost.
drgnx deletes what you typed from its history too." The history took your typing before it was known that the text has a
secret, so "Lose my text" also deletes it there: from the journal of the file, from the parts that were set aside, and from
the hub. When the hub is not there, drgnx asks it again at the next connection of this window.
