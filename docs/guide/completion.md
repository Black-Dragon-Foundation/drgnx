# Completion

When you type two letters of a word in a file of code, a list opens under the cursor with the words of the open files
of the project that go with them. It also opens after `.`, `::` and `->`, and with `ctrl+space` (`C-M-i` in Emacs
keys). In Markdown, plain text and files of no known language it opens only with its key. It does not open by itself
in a comment or a string, or while a paste waits to be taken.

| Key | What it does |
|---|---|
| `tab` | takes the marked row; no row has a mark: indents |
| `enter` | a new line; after `up` or `down` it takes the row |
| `up`, `down` | move the mark |
| `escape` | closes the list |

The foot of the list says what `tab` and `enter` do now. A row has no mark when the letters before the cursor are a
whole word already, unless you asked for the list with its key, and when the list itself came after your key (a
slow language server): `down` chooses its first row. A `tab` that you pressed before the list was on the
screen indents. The commands `completion.take`, `completion.next`, `completion.previous` and `completion.close` do
the same from the search field or a key of your own. With several cursors the word goes to each of them, and one undo takes all of it back.

Where a language server reads the file, its rows come first, with their kind at the right, and words that it does not
say follow. Its row can bring an import: taking the row puts that in too, in the same undo step. The list does not wait
for a server that starts.

## The signature of a call

After `(` and `,` the line above the cursor shows the signature that the language server says, with the parameter
that you are at. `ctrl+shift+space` (`C-S-SPC` in Emacs keys) asks for it. `escape`, a move to another line or a `)` closes it. While the list
of completions is open, the signature is a row of the list.

## Snippets

A row of a server can bring a snippet: a text with places to fill. Taking the row marks the first place. `tab` goes
to the next place and `shift+tab` to the one before, before the list takes anything. Places that must have the same
letters are marked together. `escape`, the last place or a cursor outside the snippet ends it. With several cursors,
and for a snippet that drgnx cannot read, the row puts in plain text.

## AI text

The settings page shows the model under **AI text** before it is here: its name, its licence, its size and the
host that it comes from. **Download ... and turn on** is your yes to that download; nothing is downloaded without
it. While it comes, **Stop** stands beside the bar; what came stays, and the next download goes on from it. The
text of your files stays on this computer. The status bar says `AI on this computer`, how far the download is, or
why there is no AI text (`AI off: on battery`).

With the setting `completion.ai` on, a model on this computer offers the text that follows the cursor while you
type. It is off until you turn it on. The text shows in the weak colour with a dotted line under it, and it is not
in the file until you take it.

| Key | What it does |
|---|---|
| `alt+l` (`M-i` in Emacs keys) | takes the text |
| `alt+shift+l` (`M-S-i`) | takes its next word |
| `tab` | takes it after text in the line; on a line of blanks it removes it and indents |
| `escape` | removes it |

One undo takes back what you took. Letters that you type out of the offered text keep the rest of it. With the list
of completions open, only its first line shows. With several cursors it shows only when the line before each cursor
is the same. A key that you pressed before the text was on the screen takes nothing. The command
`completion.ai.read` says the text in the status line.

The hub builds the question from the text around the cursor. No question holds a private file or a text with a
secret, and only a model server on this computer is asked. The role `complete` in `ai.roles` names the model.
`completion.ai-tokens` is the most tokens of a question (3000), and `completion.ai-first-tokens` the most of the
first question at a new place (1200).

The role names drgnx's own engine (llama.cpp) and the model Qwen2.5-Coder 1.5B unless you name another. It is one
engine program for the search and the text, the same build on the same graphics card, with one process for each
model; when the search has the engine already, the text model downloads none. The model
(1.6 GB, Apache-2.0) is not downloaded until you agree to it, on the settings page or in a terminal:
`drgnx search download qwen2.5-coder-1.5b-q8_0` lists each file with its size, and the same command with
`--consent-bytes` downloads them. A role that names Ollama or
another server on this computer is asked as before. The engine starts with the first question and ends after five
minutes without one. It shares the graphics card with the search, and the search has priority: when the memory is
not enough for both, the engine of the text ends. With `completion.ai-battery-stop` on, drgnx starts it only on
mains power.

Words near the cursor come first. Words of another file show when the hub said that the file is not private; the words
of a private file show only in that file.

Settings: `completion.list` (`typing`, `key`), `completion.enter` (`chosen`, `always`), `completion.prose`.
