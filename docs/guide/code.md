# Questions about the code

The language server of a file answers these (docs/guide/language-servers.md says how to turn one on).

| VS Code | Emacs | Command | What it does |
|---|---|---|---|
| `f12` | `M-.` | `code.definition` | goes to the definition of the thing under the cursor |
| `shift+f12` | `M-?` | `code.references` | lists the places that use it |
| `ctrl+k ctrl+i` | `C-h .` | `code.hover` | shows its type and documentation |
| `f2` | `C-c C-r` | `code.rename` | gives it a new name in every file |
| `shift+alt+f` | `C-M-\`, `C-c C-q` | `code.format` | formats the saved file |
| `ctrl+.` | `C-c C-a` | `code.fix` | lists what the server can change here |
| `ctrl+shift+m` | `C-c ! l` | `code.problems` | lists the errors and warnings |

In a list, `up` and `down` move, `enter` takes the row and `escape` closes it.

Without a server, the definition and the uses come from the index, and the status bar says so.

An error has a red line under its text and a warning a yellow one, and the status bar counts them. They are asked for
when a file is shown, after a save, and when a server reports more.

A format and a fix are one undo step. They work on a saved file, because the server reads the saved text, and they do
nothing when the text changed after the question. A fix that changes other files too is not done. `enter` on a fix that
the server or drgnx refuses says why in the status bar.

The server formats with the indent of the file: what its lines use (tabs, or so many spaces), else what
`.editorconfig` says (`indent_style`, `indent_size`), else spaces to the tab width. The tab width is `tab_width` of
`.editorconfig`, else its `indent_size`, else the setting `editor.tab-size`. `tab` and a new line use the same. A
change of `.editorconfig` holds for a file from the next time that it is read.

## Format on save

The setting `format.on-save` formats every file after each save; `format.on-save-languages` names the languages that are
formatted when it is off. Both are off at first. The file is saved first, then formatted as one undo step and saved
again. A server that is slow or away never holds a save back: the file stays as you typed it, and the status bar says
why.

## Rename

`f2` asks the server at once whether the thing under the cursor can be renamed. Type the new name and press `enter`. The
list then says how many places in how many files would change; `enter` on `Rename them` changes them. A rename works
with text that is not saved. Each file gets its part as one undo step of its own, and the files stay not saved.

Nothing changes when:

- a file is not the text that the server read, or another tab is chosen while the files open;
- one of the files is outside the project, kept out by you, generated, ignored by git, or a secret. The message names it;
- the server would also create, rename or delete a file.
