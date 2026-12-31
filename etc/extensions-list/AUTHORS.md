# Make an extension for drgnx

This guide takes you from an empty folder to an extension that other people can add. The example gives colours to Java's
`.properties` files. An extension is a folder of text files in a git repository. It needs no build of its own and no
account with us.

You need drgnx, git, and a C compiler in `/usr/bin` or `/bin`. You also need a
[tree-sitter](https://tree-sitter.github.io/tree-sitter/) parser for your language: many languages have one on a public
git host. The commit that you choose must have the file `src/parser.c`.

## 1. Make the folder

```
java-properties/
  extension.toml
  pack.toml
  queries/highlights.scm
  queries/LICENSE-queries
  README.md
  LICENSE
```

`extension.toml` says what the extension is:

```toml
# What every part of the extension shares.
schema = 1
id = "java-properties"
name = "Java properties"
version = "1"
license = "Apache-2.0"
maintainers = ["Your name"]

[parts]
language = "pack.toml"
```

`pack.toml` says which files are of the language, and which parser reads them:

```toml
# The language part.
schema = 1
summary = "Colours for .properties files"

[files]
extensions = ["properties"]

[[grammars]]
name = "properties"
repo = "https://github.com/tree-sitter-grammars/tree-sitter-properties"
commit = "55f3787e8fe70348dad2b3a87a1ca0156fa74153"
tree_sha256 = "56576323fe2b59f11e1b1d5a21be8015fd48b5b31d931eb03d1e7606d23e0a35"
src = "src"
required = true

[mode]
generic = true

# the sign of a comment (for the command that comments lines)
[comments]
line = "#"
```

`queries/highlights.scm` says which text gets which colour:

```scheme
; Adapted from queries/highlights.scm of tree-sitter-grammars/tree-sitter-properties.
; Copyright (c) 2023 ObserverOfTime. MIT: see LICENSE-queries.

; In ( ) stands a node of the parser. After @ stands the kind of text that it is.
(comment) @comment
(key) @type
(value) @string
(escape) @string.escape
["=" ":"] @operator
```

Those are the three files that drgnx needs. This query is adapted from the one of the parser, so `queries/LICENSE-queries`
has the licence of that one: its text is [at the end of this page](#the-licence-of-the-query).

Write the README for people: what the extension gives, and from where the parser and the query come.

## 2. Put your language in

**Names.** `id` has lowercase letters, digits and dashes, starts with a letter, and has at most 48 characters. `name` is
what people see: at most 80 characters. In `extensions` a file ending stands without its dot. Whole file names, such as
`Makefile`, go into `names = [...]` beside it.

**The parser.** You do not copy the parser into your repository. You name one commit of it, and drgnx gets exactly that
one. `name` is the name that the parser gives itself: `name: '...'` in its `grammar.js`. This command prints the other
lines for you:

```sh
drgnx packs pin https://github.com/tree-sitter-grammars/tree-sitter-properties 55f3787e8fe70348dad2b3a87a1ca0156fa74153
```

The commit is always the full one, with 40 characters. When `parser.c` is not in the folder `src`, add `--src FOLDER`.
The last line that it prints is the version of the parser's interface (ABI). drgnx reads 14 and 15.

**The colours.** These kinds have a colour in the themes: `keyword`, `function`, `string`, `type`, `constant`, `number`,
`boolean`, `comment`, `punctuation` and `operator`. A longer name gets the colour of its start, so `string.escape` is a
`string`. Text of any other kind stays plain. Most parsers bring a `queries/highlights.scm` that you can start from.
When you adapt one, do as the example does: name its source and its copyright at the top of your file, and put its
licence beside it as `queries/LICENSE-queries`.

In a query you can use the predicates `#eq?`, `#not-eq?`, `#any-of?`, `#match?` and `#not-match?`, and no others. A
pattern of `#match?` is made of letters, `.`, classes such as `[A-Z0-9_]`, `^ $ * + ? |` and groups. `\d`, `{2,4}` and
`(?...)` are refused.

**More than colours.** The same `pack.toml` can name a language server, a formatter and a debugger. All keys are in the
table of [`docs/develop/packs.md`](https://github.com/Black-Dragon-Foundation/drgnx/blob/main/docs/develop/packs.md). The
[extension of Zig](https://github.com/Black-Dragon-Foundation/drgnx-ext-zig) and the other `drgnx-ext-NAME` repositories
are good examples to read.

## 3. Check it

In the folder of the extension:

```sh
drgnx packs check .
```

It reads each file and each key. Then it gets your parser, builds it in a sandbox, tries your query on it, and gives the
parser broken and hostile text. Nothing is installed. When all is good, it answers:

```
java-properties: ok (1 grammars parsed)
```

If not, it prints one line for each problem, with its place first:

| The line has | What to do |
|---|---|
| `unknown field` | A key is not spelt as drgnx knows it. The line gives its number. |
| `is a built-in pack's name` | Take another `id`. |
| `a built-in pack owns the … grammar` | Write `from_pack = "ID"` with the id of our extension, in place of `repo`, `commit`, `tree_sha256` and `src`. |
| `the predicate … is not in the portable subset` | Use one of the five predicates above. |
| `a full 40-hex commit` | Give the whole commit, not its short form. |
| `is not the program the entry's find or install names` | The first word of `command` must be the program that `find` or `install` of the same entry names. |

To check that you do not take a file ending of another extension, give its folder too: `--other FOLDER`.

## 4. Publish it and try it

1. Commit the files and push them to a public git host. The files stand at the top of the repository. The name of the
   repository is yours to choose: drgnx reads nothing from it.
2. In drgnx, run **Extensions** from the command palette and press **Add by address**. Give the `https` address of your
   repository and press **Look at it**.
3. Read the card. It is what other people will see. Then press **Add**, and open a file of your language.

drgnx gets the newest commit of the default branch. So push to that branch only what people may have.

The address has only plain ASCII characters, at most 300, and no user name or password. The host is public, and it does
not send drgnx on to another address. All files together have at most 16 MiB.

## What an extension of yours can do

An extension that is not in the signed part of our list works, with these limits. They hold for each author but us. drgnx
does not know you, so it does not let your code near the user's files.

| Part | How it works |
|---|---|
| Colours | drgnx builds the parser on the user's computer, which needs a C compiler. The parser runs in a closed process: no network, no home folder, and nothing that it can write. The colours of a changed line can come a moment after the letter. A file that the user keeps private stays plain. Folds and a second grammar in one file do not work. |
| Definitions | They come from the same closed process. |
| Language server | drgnx does not install the program. The user installs it, and allows language servers on the computer. Say in your README which program it is. |
| Formatter | The command starts with the plain name of a program that the user has. |
| Debugger | The card shows the command that starts it, and each host that it is downloaded from. |
| Agent | It can only chat. It cannot change a file of the user, run a command that changes something, or take a task. |

File endings of our extensions stay ours. If you name one of them, the card offers it to the user, and only the user can
give it to you.

## What is refused

drgnx does not install the extension when:

- its `id` is one of ours, or an installed extension from another address has the same `id`;
- a key is unknown, or a file that the extension names is missing, is larger than 4 MiB, or is a link to a place outside
  the folder;
- a command is a shell or an interpreter with code in its arguments, such as `sh -c`, `python -c` or `node -e`;
- a download has no `https` address or no checksum (`sha256`, or `hash` for a pip package);
- a shown text is too long, or has a character that cannot be seen or that turns the direction of the text.

## 5. Announce it

You can ask us to name your extension in our list. People then find it on the page **Extensions**, under **Not checked by
drgnx**. It stays an extension by address: a row in the list gives it no more rights.

Open a pull request here that adds one row at the end of `list.toml`:

```toml
[[other]]
id = "java-properties"
name = "Java properties"
summary = "Colours for .properties files."
address = "https://example.org/you/drgnx-java-properties"
kinds = ["colours"]
```

| Key | What it holds |
|---|---|
| `id` | the `id` of your `extension.toml` |
| `name` | 1 to 80 characters, plain ASCII |
| `summary` | one line of words, 1 to 300 characters |
| `address` | the `https` address of the repository, as in step 4 |
| `kinds` | what it gives: `colours`, `definitions`, `server`, `formatter`, `debugger`. You may leave it out. |

Do not change the number, the date or another row, and do not touch `list.toml.sig`. A changed list needs a new number
and a new signature, and only we can make them. So we do not merge your pull request as it is. We put your row into the
next list that we sign, and then close it.

We do not take a row when:

- its `id` or `name` is one of ours, or reads like one of ours (`Rvst`, `rust_`, `RUST`), or has `drgnx` in it;
- its `address` is one of ours, or its `id` or `address` is in the list already;
- the extension does not pass `drgnx packs check`;
- we have a reason to think that it harms people.

## 6. Bring a new version, or take it back

**A new version.** Change `version` in `extension.toml`, run the check, commit and push. The row in our list stays as it
is, because it names no version. drgnx does not tell people that you have a new version. They press **Add by address**
again with the same address, and see a card with what is new in it. Nothing changes on their computer before their yes.
So write in your README what a new version brings.

**A new commit of the parser.** Run `drgnx packs pin` with it and replace the lines. Then run the check: a parser that
changed its nodes can break your query.

**Another address.** Open a pull request that changes the row. To the people who have your extension, the new address is
another extension: they remove the old one first. So keep the old repository, with a word in its README.

**Take it back.** Open a pull request that removes the row. The next list does not have it. What people installed stays
on their computers until they press **Remove**. If a version of yours harms people, tell them where they read you, and
[report it](README.md#report-a-harmful-extension) too.

## The licence of the query

The query in step 1, `queries/highlights.scm`, is adapted from `queries/highlights.scm` of
[tree-sitter-grammars/tree-sitter-properties](https://github.com/tree-sitter-grammars/tree-sitter-properties). It is under
the MIT licence. When you copy the example, put this text into `queries/LICENSE-queries`:

```
Copyright (c) 2023 ObserverOfTime

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
