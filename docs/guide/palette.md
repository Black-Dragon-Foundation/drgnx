# The search field: files, commands and the menus

The search icon in the title row, beside the project's name, opens one card for files and commands. The card has the
search field, and all commands in groups: File, Edit, Selection, View, Go, Run, Agents, Window and Help. Type a
part of a name to find a file or a command.

| Key | What it does |
|---|---|
| `Ctrl+P`, a click on the search icon | opens the card with the recent files (`palette.quick-open`) |
| `Ctrl+Shift+P`, `F1` | opens it for commands only, on those of the thing that has the keys (`palette.open`) |
| `F10` | opens it on the group File (`palette.file-menu`) |
| `Up`, `Down` | moves the mark; the keys stay in the field |
| `Left`, `Right` with nothing typed | goes between the groups and their rows |
| `Enter` | runs the marked row |
| the wheel | scrolls the list under the pointer |
| `Esc` | closes the card |

With [the Emacs keys](typing.md#turn-on-the-emacs-keys), `C-x C-f` opens it with the files, `M-x` for commands only, and
`C-g` closes it.

A click outside the card closes it too, and does nothing else. When it closes, the keys go back to where they were.

## With nothing typed

- **Recent files** has the files that a window showed since the editor started, the newest first, and then the files of the
  project. The file that the window shows now is not among the recent ones.
- **Here** has the commands of the thing that had the keys, under its name. With more than one tile it says which tile that
  is. Below them are the last commands that you ran from the card.
- **The groups** have the commands by what they are for. A click on a group shows its commands; the pointer over it does
  not. The zoom commands are one row of View, which opens their page; the Git commands are one row of File, Git. Run
  has the debugger's commands and the commands for terminals.
- **All** has every command by name.

A command that cannot run now is grey, with the reason after its name: "Nothing to redo". In a window narrower than 440
pixels the card has the whole width and one list: some recent files, then the groups. `Enter` or `Right` goes into a group,
`Left` goes back.

## When you type

The card finds files and commands together, in this order:

1. Save, Undo and Redo, when you typed at least three letters of the start of a word of their name;
2. files whose name starts with the text, the recent ones first;
3. commands with a word that starts with it;
4. the other files, and then the other commands.

A text with `.` or `/` finds files first. The letters need only be in the name in the same order (`opproj` finds "Open recent
project…"). The letters that were found are marked.

`>` at the start finds commands only, and `Backspace` in the empty field finds files again. `:42` goes to line 42.

A command has one name in the card, in its groups and in the menus. It is found by its longer name too: "open history" finds
"Show history". Its group stands after its name.

Each row shows the keys of its command when it has some. The card has the commands for you; those for agents are not in it.

A command that needs a file (it has a required `path`) closes the card and lights every file you can see; click the file
to give it as the path. A command that fails says why in a notice.

## Files

The card lists the files of the whole project: the hub ranks their names and folders for the words you type, at most
200 at a time (the card says when there are more). The hub asks one request at a time, so a fast typist waits only for
the last one. No row is marked before the answer of the typed text is there, except Save, Undo or Redo. `Enter` before that
waits for the answer, and then runs the row that you moved to, when the answer has it, else the first one; `Esc` or another
key ends the wait. An answer that comes late never changes the marked row.

Enter opens the file in a tab. The project, the open folders and the Explorer's filter stay as they are.

Without a hub, the card lists only the files that the Explorer holds (the folders you opened), filtered by name, and says
so. With no project open, it says that.

The card does not list names that start with a dot, names that look like secrets, and files on the hub's deny list. The
Explorer's list, and so the list without a hub, shows their names.

## Keys on the start page

`1` to `9` open the recent projects of the start page, and `Ctrl+O` asks for a folder. Enter runs the row that has the
focus: when the page shows, that is the first recent project whose folder is there, else the first action. Tab moves it.
A digit you type in the search field is text.

**A line.** `ctrl+g` (`view.goto-line`) opens the card with `:` typed. Type the number: one row says "Go to line 42",
and `Enter` goes there. A number past the end goes to the last line.

## The other lists

The field of the card has the keys of [a field](typing.md#in-a-field): paste, copy, cut, select all, delete a word and
undo.


The same card shows two more lists: the files that changed on disk while they have text that is not saved
(`file.open-changed`), and the kept texts (`file.show-kept`). See [type in a file](typing.md).

## Input methods

Text from an input method (for Chinese, Japanese, Korean and others) comes into the field that has the focus: the
search field, the Explorer's filter and the others. The editor lets the input method compose only while such a field has the
focus. While you compose, the field shows the text with a thin underline and the caret after it; it takes the text
when the input method commits it. The window with the choices belongs to your desktop.
