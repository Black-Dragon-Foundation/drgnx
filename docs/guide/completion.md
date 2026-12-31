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
whole word already, unless you asked for the list with its key. A `tab` that you pressed before the list was on the
screen indents. The commands `completion.take`, `completion.next`, `completion.previous` and `completion.close` do
the same from the search field or a key of your own. With several cursors the word goes to each of them, and one undo takes all of it back.

Where a language server reads the file, its rows come first, with their kind at the right, and words that it does not
say follow. Its row can bring an import: taking the row puts that in too, in the same undo step. The list does not wait
for a server that starts.

## The signature of a call

After `(` and `,` the line above the cursor shows the signature that the language server says, with the parameter
that you are at. `ctrl+shift+space` asks for it. `escape`, a move to another line or a `)` closes it. While the list
of completions is open, the signature is a row of the list.

## Snippets

A row of a server can bring a snippet: a text with places to fill. Taking the row marks the first place. `tab` goes
to the next place and `shift+tab` to the one before, before the list takes anything. Places that must have the same
letters are marked together. `escape`, the last place or a cursor outside the snippet ends it. With several cursors,
and for a snippet that drgnx cannot read, the row puts in plain text.

Words near the cursor come first. Words of another file show when the hub said that the file is not private; the words
of a private file show only in that file.

Settings: `completion.list` (`typing`, `key`), `completion.enter` (`chosen`, `always`), `completion.prose`.
