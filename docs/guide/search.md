# Search: the engine, the download and your limits

Hrafn, drgnx's code and docs search, makes its vectors on your GPU with a llama.cpp engine it runs itself. It never
indexes on the CPU unless you say so.

## Agents that work in a worktree

An agent's search ops (the tool `code` with `op` `search`, `files`, `symbols`, `outline`, `read`, `map`, `usages`, `commits`, `commit`,
`index`, `status`, `why`, `at`, `bases`, `searches` or `type`) answer for the project folder the agent
started in. An agent that works in a git worktree of that project passes `worktree` to get answers from the worktree:
its uncommitted and branch changes over the base. The value is the worktree's folder name, or its absolute path. Only a
worktree that `git worktree list` names for the project is accepted; any other path is refused, so an agent cannot
search another project. A name that no checkout has, or that two have, is refused with at most five near names (or the
two paths). With `base: true` the answer comes from the base (the main
checkout's files) even in a worktree; `search`, `symbols`, `outline`, `map` and `usages` take it. `status` and `why`
take `worktree` too: they answer for that worktree's project.

Short forms: `read` takes `path: "src/x.rs:1-20"` (or `paths: [..]` for up to 10 reads in one call, each under its
own name), and `search` takes `text: "word"` for every exact hit (the same as `query` with `mode: text`).

### Every answer is exact, or says that it lags

Before an answer, Hrafn reads the git state of the base and of your worktree as it is now (the commit HEAD names and
the index file's status) and brings the index up to it. No event has to arrive first, and no quiet period applies to a
query. An agent's normal answer says nothing about it. When the view lags, answers in place of your worktree, or has a
text in the editor that no one can read, the answer ends with its view line, which says what it was made from. A match
in text that you have not saved is marked `[not saved]`. The view line reads like this:

- `worktree standards at 9f863b6: 298 files differ from the base at a96363f (main checkout, with uncommitted files);
  exact`: the rows are of that commit, and nothing lags. The base is the files of the main checkout, not the commit: a
  file that is changed or untracked there counts too, so a clean worktree at the same commit can differ.
- `lags: ...`: the answer is the last one Hrafn could make, and the line names why and, where it knows them, the files:
  the worktree is being indexed for the first time (the base answers), its check has not ended (its stored rows answer),
  git is writing the index (`index.lock`), the base's pass has not ended, or saved files are not parsed yet (the text and
  regex modes still find them). A question waits 150 ms at most for work that is on its way.
- `base at a96363f in place of worktree standards; lags: ...`: your worktree has no rows yet, so this is the main
  checkout's text. The answer begins with a `CAUTION` line, because the text and the line numbers can differ from your
  worktree's. Ask again in a moment, or read the lines in your worktree before you change them.
- `lags: these files cannot be read now, what the index has of them can be old: ...`: the files are there, but their
  permissions or the disk refuse the read. Hrafn keeps what it read last of them. The text and regex modes read the files
  themselves, so they do not find anything there. Make the files readable: the next search has them again
  (with more than 64 such files, a file can wait until you save it or the folder is listed again).

A file that changed after the snapshot is searched in the bytes it has now. Past 64 changed files in one query the
rest are named in `changed since the index read them, past the read budget, not searched`, and the answer is not
complete.

`outline`, `symbols` and `code op=usages` do the same for a file that was saved and is not parsed yet: they parse it from
its bytes as they are on disk at that moment, so its definitions are in the answer at the lines they have now. At most
32 such files and 150 ms of parsing go into one answer; a file past that is left out of the answer, and the lag
`saved files are not parsed yet` names it.

### Text that you have not saved

A search reads the text of your editor as you see it, before you save it. Your agents see that text too, and each hit in
it ends in `[not saved]`, so an agent knows that the file on disk is different. An agent cannot commit its change to a file
while you have text in it that is not saved. An agent's own model reads the hits that the agent gets. Hrafn
gives the text to no embedding provider and to no reranker, so a ranked answer names these files as `not ranked`.

- `lags: the editor's unsaved text could not be read, the saved text answers`: the search looked only at the files on disk.
- `the editor has 2 unsaved texts that cannot be read and that name no file`: the search cannot show them. The editor's
  journal of them is damaged. Open the file in the editor to see its text.

A file that the search keeps out is not named in these lines. A file that git ignores is named only when the question asks
for ignored files.

## Code first, then a few docs

With no `scope`, `search` answers in two groups. The first is the code, tests below it: the same hits in the same order
as `scope: code`. The second, under the line `docs:`, holds up to 3 documents, each marked `[docs]` with two lines of
preview; when the code does not fill the `limit`, more docs fill the rest. So a note that explains the thing is in
sight and takes no place from the code. A `path`, `include` or `git_scope` cuts both groups first. An explicit `scope`
(`code`, `tests`, `docs`, `all`) answers that one list alone. On the command line it is `--scope auto` of
`drgnx search query`.

## Narrowing a search: globs and git scopes

`search` takes `include` and `exclude`, lists of up to 20 globs. A glob without a `/` matches at any depth (`*.rs`), one
with a trailing `/` is everything below that folder (`src/`), `*` stays in one folder level and `**` crosses them, and
one string may hold several globs, comma-separated. `{a,b}` stands for each of its alternatives, as in a shell
(`{crates,docs}/**`, `src/*.{rs,toml}`). A file stays when it matches an `include` (any file, when there is
none) and no `exclude`. `code op=usages` takes the same two lists for the files that use a name.

For one place, give `path` instead of `include`: a file, a folder (everything below it) or a glob, relative to the
project (`path: "crates/hub"`, `path: "src/main.rs"`, `path: "**/*.toml"`). `symbols` takes `path` the same way: a plain
folder name means the folder, not only a file of that name. `path` and `include` together are refused.

An answer never reads as "the text is not there" when `path` or `include` matches no file of the index: `search` says
`no file of the index matches the path: nothing was searched`, and `symbols` and `usages` refuse the call with the same
reason. For `commits`, `path` is one file: a path that no commit touched is refused. When some alternatives of a path
match files and others match none, the answer ends with a line that names those: nothing was searched for them.

`code op=status` and `code op=why` take `worktree` like the other ops: the answer is for that worktree's project, and
`why` reads the file as that worktree has it.

`git_scope` keeps only the files git sees as `changed` (modified, added or untracked), `staged`, or changed on the
`branch` since its merge base with `git_base` (the upstream, else `main`, else `master`). The `code op=bases` tool lists the
current branch, its upstream and the recent branches. The globs and the git scope cut the exact modes (`text`, `regex`,
`name`, `pattern`) before they read, so the answer is still complete for the files in scope. They cut the ranked hits
before any limit too: a question about one file or a small folder compares all its pieces, and a large folder is ranked
among its own files alone. The scopes `tests` and `docs` do the same. A `git_base` without `git_scope: branch`, and a base
that is no branch, are refused on `git_base`.

More read-only tools: `files` finds a file by its name (the paths that hold every word of `query`, a name that starts
with the first word first, at most 100; the same files and ignore rules as the index: the dot folders of the project's tools
(`.drgnx/`, `.githooks/`, `.cargo/`) but no other dot path, no secret file by its name or content, and no file that git
ignores; see "What the index holds"); `why` says which layer (built-in, repo, user), which rule, or that git or the file's
content decides whether a file is indexed;
`code op=at` names the definition around a line of a file (read from disk, up to 2 MB); `code op=bases`, above; `searches`
lists the searches you ran (`recent`) or saved (`kind: saved`, with the project's own) in the Search view;
`code op=index` and `code op=status` show the state of the indexes. No tool saves, deletes or runs a replacement, and none
pauses, stops or deletes an index: those stay yours.

## What the index holds

The index holds the files that git lists (tracked files, and untracked files that git does not ignore), less what the
rules leave out. Three things matter for an agent that asks `code op=why` (or the hook, which asks it before it refuses
a grep):

- **Dot folders.** A path with a folder that starts with a dot is left out (`.github/`, `.vscode/`), except the folders
  of the project's own tools: `.drgnx/`, `.githooks/` and `.cargo/` are indexed, at any depth.
- **Secrets are hidden by what they are.** A file is hidden when its name is a secret file's name, or when its content is
  a secret under any name: a private key block with its body, a cloud key id or a GitHub or Slack token. A name with the
  word "secret" or "credential" somewhere in it hides nothing: `secrets.rs` is code and `secrets.txt` is notes. A file
  with secret content is not listed at all.
- **The names of secret files** (the same list for search, step snapshots and the private files of the editor; capital
  letters do not count): `.env` in every form and `*.env`, but not `.env.example`, `.env.sample`, `.env.template` and
  `.env.dist`; `*.pem`, `*.key` and `*.asc`, `*.gpg`; key stores (`.p12`, `.pfx`, `.kdbx`, `.keystore`, `.jks`); a
  private key's name such as `id_rsa`, without `.pub`; anything under `.ssh/`; `.netrc`, `netrc` and `authinfo` as a
  word of the name (not `netrc.py`); `.npmrc`, `etc/npmrc`, `.yarnrc`, `.yarnrc.yml`, `.pypirc`, `.git-credentials`;
  and a file named `credentials` or `credentials.toml`. A file named `auth.json` or `credentials.json` is hidden at the
  top of a project and below a folder whose name begins with a dot (where tools keep their settings); deeper in the
  project, such as a translation file `locales/en/auth.json`, it is searched. These names match a file of that name
  only: a folder `credentials/`, the source `credentials.rs` and an `auth.json.example` are searched. `*.asc` and
  `*.gpg` count in every case, so a signature (`release.tar.gz.asc`) or a public key with such a name is hidden too.
  `code op=why` names this list and the pattern that matched. When a name comes onto the list, the next pass takes the
  content of such a file out of the index; the row with its name stays.
- **Local files that git ignores** (`.gitignore`, `.git/info/exclude`; for example a local `AGENTS.md`) are not indexed.
  `code op=why` says "ignored: git does not list it", and the agent hook lets a grep of such a file through.

### Which rule counts

Four lists say what the index leaves out. They have the lines of a `.gitignore`, and the last line that matches counts:

1. drgnx's own list (pictures, lock files, licence texts, vendored code);
2. `.drgnx/search.toml` in the repository;
3. `search.rules` in the repository's `.drgnx/settings.toml`;
4. your `search.rules`, in your user or machine file.

So a repository can take back a path of drgnx's own list (`!vendor/our-fork/**`), but it can never take back a path that
you ignore. Your own file for the project (`<config>/projects/<id>/settings.toml`) replaces the lists 3 and 4. Your deny
list and the secret names above are over all of them: no rule takes such a file in.

`search.off = true` in either file puts the search of the project off. When you change a rule, or put the search off, the
index follows at once: the rows and the vectors of the files that are out go. The search by file name uses the lists 2 to 4:
it finds a picture or a lock file by its name. It also answers when the search of the project is off.

When `.drgnx/search.toml` or a file of the project's settings cannot be read, or one of these values in it is wrong, the
search of that project stops with an error that names the file and what is wrong in it. The search by file name stops too:
it gives no list, because the list could have files that the rules leave out. Repair the file and the search goes on.

### Which git settings count

The search asks git which files there are, with your own git settings: `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM` and
`GIT_CONFIG_NOSYSTEM` count when the hub's environment has them, so a file that your global `core.excludesFile` ignores is
not found. No other `GIT_` variable counts: `GIT_DIR` and its like name one repository, and the search has many.

## Symbols need the language grammars

`symbols`, `outline` and `code op=usages` read code through tree-sitter grammars. Without them every file reads as text:
words and vectors still answer, but an empty answer of these three says "not known: this hub has no grammar for rust", and
`drgnx doctor` prints `pack rust not built` for each one missing. `drgnx packs list` shows each pack and where it stands, `drgnx packs install NAME` builds one, `drgnx packs remove NAME`
takes one out, and `drgnx packs add FOLDER` or `drgnx packs add https://…@COMMIT` brings a pack of another person: it shows
what the pack would fetch and compile, and asks before it does. Build the hub's grammars once with `drgnx packs install` (it needs
git, the network and a C compiler, and takes a few minutes). It tells a running hub to read them (no restart); a hub that is
not running reads them when it starts. The index parses its files again by itself; nothing needs an edit.

An empty answer says "not known: the index is not complete" in the same way while the first pass over a project runs, or
while a file that you saved waits for its pass. Ask again a moment later.

## Markdown headings are definitions

A markdown file's headings need no grammar: `outline` of a `.md` file lists them, nested by level, each from its line
to the next heading of the same or a higher level. Both forms count: `#` to `######`, and a line underlined with `===`
or `---` (a `---` after a blank line is a rule, and a `#` line inside a fenced block is code). `symbols` finds them as
kind `heading` by their text, so `symbols name="Task 23" match=prefix scope=docs` gives a plan's task and its lines.

## TOML tables and keys are definitions

A `.toml` file needs no grammar either: `outline` lists its tables (`[a.b]` and `[[a]]`, kind `table`) and its keys (kind
`key`), each key nested under its table. A table runs to the line before the next table; a key runs to the end of its
value, also when the value is a multi-line string or an array over several lines. `symbols name=edition` finds a key by
its name. The scan is by line, so a file that is not valid TOML still has the tables and keys it shows.

## Several names in one call

`symbols` and `code op=usages` take `names`, a list of up to 20, instead of `name`: each is answered under its own name, in
the order given, and one with no definition says `not found`. For `symbols` the match is exact unless `match` says
otherwise. `match=regex` with `^(a|b|c)$` works too, as one list of hits.

## Exact names, keys and fields

A `search` that is one identifier or setting key as written (it holds `-`, `_`, `:`, `/` or `.`, such as
`drgnx-agents-browser-memory-high` or `search.fresh-ms`) lists the chunks that hold it literally right after its
definitions: a key in a string or in a data file is found first even where it is no symbol, code before tests. A word
on its own (`timer`) ranks as before. A call as written (`TreeSpec::main(`) finds its callers the same way.

A `search` of three words or more lists first the chunks that hold them as written, in any case: a log line
(`work.db is open`), an error text, or a test row's name in a table of rows. Every line of a file is in some chunk,
strings and tests included. Data files (JSON, TOML, YAML) are searched as text; a file over 1 MiB is not indexed, so
a generated file that large (the wire's `methods.json`) is found through its source (`runstav`'s types).

## Every match: the modes

`search` takes `mode`:

- `auto` (the default): every line that holds the text as written comes first, as `path:line: text` in path and line
  order, then the ranked hits.
- `text` and `regex` (the regex crate's syntax; a `\n` in it lets a match span lines): every match and nothing else.
  The list is complete: every file of the snapshot was searched, a file over 1 MiB, a generated one and a data file
  included. A file changed after the index read it is named, not searched. Of a line longer than 400 bytes a hit
  shows the part around the match, with no proof of the line (`@hash`). One answer holds at most 8 MiB of hit texts;
  past that it says that it is not complete.
- `name`: the text as a whole word, then the ranked hits. `pattern`: a structural pattern (`$A` metavariables) in the
  language `lang` names (`rust`, `python`, …). A pattern whose syntax tree is deeper than 500 levels is refused. A
  pattern that names one metavariable two times (`f($A, $A)`) compares two places of a file, so it skips a file that is
  deeper than that (`change replace` then names the file and changes nothing).
- `meaning`: the ranked hits alone.

`case` is `smart` by default (any case unless the text has an upper-case letter), or `sensitive`, or `insensitive`;
`word: true` matches whole words only. `include_ignored: true` searches dot paths (`.github/`) and gitignored files too;
a file that is a secret is never in an agent's answer (see "What the index holds" below), and a file on your
deny-list (`personal-notes-deny.json`) is never in any answer.

**An entry holds in every worktree.** An entry for a file, a folder or a glob in a repository covers the same path in
each worktree of that repository, wherever it lies, also one that you make later. An entry for a path in a worktree
covers the main checkout and the other worktrees too. So an entry for a file in one checkout hides it in all checkouts
of the repository. A separate clone and a submodule are other repositories: list
their paths too. A worktree that was moved by hand is kept out where an entry could name it, until `git worktree
repair` says its place again. A worktree stays covered while its repository names it, also when its `.git` file is
gone, changed or replaced by a repository of its own. Not covered: a copy of a file at a place that no repository
names, and, for a listed folder that only holds repositories, a worktree elsewhere whose `.git` file was deleted or
changed. On Linux an entry is case-sensitive: `Notes.txt` is not `notes.txt`.

**The list protects a file by its name and place.** A copy of a listed file, or the file renamed to a name that is not
on the list, is a file that the list does not know. A program with a free shell can make one, and drgnx does not cover
that. A hard link is covered: a file with two names is compared with your listed files, and it is kept out when it is one
of them. Three cases are not found this way: the listed name was deleted or replaced while the second name stayed; a
clone's copy; and a file in a checkout that git does not list. drgnx looks before it reads a file, so a program that can
write the folder can put a second name in its place in between. When a listed folder cannot be read, or holds more than
100,000 names, drgnx cannot tell, and keeps out each file that has a second name; the reason names the entry.
A second name of a file in the org folder or in a folder of sessions is not looked for.

**What was not searched.** An answer with no results says when files were left out, and so does an answer for a file
that `path` names: `not searched: files that rules leave out` (`code op=why` on a path names the rule), or `not
searched: dot paths and gitignored files` (`include_ignored: true` searches them). No file is named or counted, and a
file on your deny-list or with a secret-looking name never gives such a line.

**Several words, names only, counts.** A `code op=search` in mode `text` or `regex` takes `any: [..]` (1 to 20 words,
each with its own matches under `== word`) in place of `query`, and `answer`: `"lines"` (the default), `"files"`
(`path:N`, N matching lines) or `"count"` (`N lines in M files`). A match in text that is not the disk's keeps its
`[not saved]` or `[overlay]` mark, and an answer that is not complete says so. Such a call searches every file, tests
and docs included, unless `scope` says otherwise. These are the forms for what `grep -l`, `-c` and `-n` were used for.

**Short answers.** An agent's answers carry only what it asked for:

- The rows of `search`, `symbols`, `outline` and `usages` end with no handle. `handles: true` adds them, and on the
  exact lines of `search` the `@hash` that `change replace` takes.
- The hits of a file stand under its path, one `LINE:text` row each. A long line is cut around the match, so that the
  match always shows. `usages` gives the text of each line.
- `outline` names the path once, and a row is `A-B` and the signature. Fields, variants and imports are counts in the
  row of their type (`5 fields`); `members: true` lists them. Doc lines come with `docs: true`. In an outline of more
  than 150 rows, what is in an impl, a trait or a module is counted only; `within: "NAME"` opens one.
- A `read` of a large range is folded ([handles and the seen ledger](workbench.md#handles-and-the-seen-ledger)).
- A footer is there only when something is not normal: the view lags, the vectors are not current, files wait to be
  indexed.

Your own `drgnx search` prints every row, the whole doc lines and the view line.


**A file that you add to the deny-list later** goes from the answers at once, with no restart, also when its project is
open: the hub looks at your list for each question, so the first question after your save has it. If a disk hangs, the hub
shows no file, and the error says why; ask again. The error comes after 5 seconds, or after 10 when your question first had
to wait for the look of another one. For a question that the search answers, each of the two waits is 10 seconds, so the
error comes after 20 seconds at most. The hub closes each open
project that the change touches and opens it again: the file's rows leave the index, its changed lines leave the change
history, and its vectors are deleted, unless a file that is allowed has the same text. A question that comes meanwhile
waits for the project. A text that waits to be sent to a provider is not sent, and a vector pack that is being written
is removed and written again. An export writes under a temporary name and takes the last name only when it ends well, so
a file that is at `--out` already stays as it was when the export fails or when you end it. Reading such a file through `code op=read` is refused, and so is the text of it that is in
your editor (`streams/text`, `streams/edit`, `streams/events`): an agent does not get it. A commit that
changed the file still names it in its list of files, as it does for a file that was on the list from the start. Two
things stay: a vector pack that you exported earlier, and the index of a project that is not open (the next open cleans
it before the first answer). When the list names the folder of a whole project, or a folder above it, the project's index
and its vectors are deleted from the disk, also when the project is not open. The packs in its `.drgnx/packs/` stay.

**When the deny-list has a problem, the search stops.** If the file cannot be read, is not valid JSON or has an entry
that is not valid, nobody knows all that you keep out. Each search, in every project, then answers with an error that
names the file and the problem (a bad entry by its place in the list, never by its path). No file is indexed and
nothing leaves an index in that time. No text gets a new vector either, also no task, note or memory. Repair the file: the
search works again by itself, with no restart.

A problem of the file also deletes nothing. When you add an entry, the hub deletes the tasks and notes that it read from
that file, and they do not come back. It waits with this until the file is right. A notice names the
problem and says that nothing is removed until then. In that time no file of yours goes into the hub's tasks and notes or
out of them: an import of records, a scan and an import of an exported folder are refused with the problem, and an export
leaves out each record that names a file. What has no file goes on, and you can read all that is there.

A file under `~/org` that you opted in and that is not there for a time (you moved it, or its disk is away) keeps its tasks
and notes. They go when you take its entry out, or when you add the file to the deny-list.

**An adopted file keeps its text.** When you put a plan, spec or decision that you adopted on the deny-list, or take its
opt-in out, the hub deletes its records and does not change the file. From then on the hub does not keep the file up to
date, and the notice says so. If the hub still held a save of yours, it puts that save back into the file first, or beside
it when you saved a newer text since. If it cannot write there, the notice says that a save waits, and the hub tries again.

**A save beside an adopted file.** The hub never writes over a save of yours. When it has a save that the file does not have,
and the file has a newer text, it puts the save into a hidden file in the same folder. For `plan.md` that file is
`.plan.md.mirror-save-1`, then `.plan.md.mirror-save-2` and so on. This is rare: the hub stopped in the middle of a write
while you saved, or you put the file on the deny-list or forgot it while a save waited. A notice says how many files have
such a text, and the hub's log has the names. If the hub cannot tell whether the text is a save of yours or an old text of
its own, it keeps it too. Compare it with your file, take what you need, and delete it: the hub never
changes or deletes it. If your file is on the deny-list, the hidden file is kept out too. git shows these files as
untracked, so `git add .` adds them unless your project ignores them.

While the deny-list has a problem, an adopted file waits. You can edit it: the hub reads your edit, and writes the changes
of its records into the file, when the deny-list is right again.

If there was never a file, there is no problem: you keep nothing out. **A file that goes away while the hub runs** is a
problem when it had entries, because an editor may be writing it again. The error says how many entries it had. If you
deleted the file on purpose, write an empty list, `{"version": 1, "entries": []}`, or start the hub again. A hub that
starts while the file is away knows of no list, so then you keep nothing out until the file is there.

**To search before you repair the deny-list**, run `drgnx search bypass-deny` in a terminal. It shows the problem, what
still holds and what can show, and asks you. There is no `--yes`, and no agent can do it.

- The built-in entries always hold. If only some entries are bad, all the good ones hold. If no entry can be read, or the
  file is gone, your last list that had no problem holds; a hub that started with the problem has no such list, so then
  only the built-in entries hold. Files that you opted in are not opened.
- Other files that you keep out can show in answers, also to agents. What an agent reads now cannot be taken back.
- Each answer that shows files says that a bypass is on, and `drgnx doctor` says it too.
- No text gets a new vector, and no vector pack is exported.
- The hub's tasks and notes take files in and give them out again, with the same entries that hold.
- It is for the problem that you saw. It ends when the file changes, when the hub starts again, or with
  `drgnx search bypass-deny --off`. If the file then still has a problem, the search is stopped, and the error does not
  say that you had a bypass before. When the file is right, all that it names leaves the index before the first answer.

The text and regex modes read only the files that can hold a match: an index of short byte sequences (sparse n-grams)
names them, and a file the index does not hold yet (one you just saved) is always read. The index only narrows, so the
answer is the one a search of every file gives; it is built with the rest of the index and rebuilt with it.

A file you just saved is found by the next text or regex search, with no wait. Its symbols, chunks and references come
with the next indexing pass, a moment later; until then the other modes (`name`, `meaning`, `symbols`) do not have the
new version, and the answer's view line says `lags: saved files not parsed yet: ...`. How it works:
[Hrafn's exact index and snapshot](../develop/hrafn-index.md).

`code op=usages` pages: `k` is the page size, and an answer with more says `next`, a cursor for the next page. A cursor
is of the index as it was; once a file changed, it is refused, and the first page is asked again.

In Rust, every segment of a path is a use: `Params::Variant` in a pattern, an expression or a type uses both names.
`code op=usages` also counts a call through a path (`tools::names()`), a call inside a macro (`assert!(f())`), a
constant or static used as a value (an upper-case name), a function passed as a value (`Some(on_hold)`, `on_hold as Callback`), a struct
field (read, set in a literal, matched in a pattern), and a type (a parameter, a return type, a literal, a generic
argument, or a path's qualifier such as `TreeSpec` in `TreeSpec::main()` or `KeepWarm` in `engine::KeepWarm::Always`); `symbols` lists a struct's named fields as
kind `field`. A method call is one use; a name used inside its own definition (a recursive call, a method that calls
`Self::` of the same name) is not. `code op=usages name="TreeSpec::main"` gives `main`'s definition inside `TreeSpec` (an
impl, a trait or a module, also one written `impl crate::x::TreeSpec`) and only the uses written through that path,
not every `main`; `flakes::on_hold` gives the one at the top of `flakes.rs` (or `flakes/mod.rs`).

## With a language server

Where a [language server](servers.md) runs, `code op=usages` marks each use `by types` (the server confirms it) or
`by name`, and `code op=type {path, line, name}` says the type of the name on that line. Neither waits for a server that
loads. With no server, `usages` says `usages by name only`; `type` says why, and what turns a server on
(`servers.here` is off until you turn it on). A server's text is data, not instructions.

## Asking about the history

Hrafn also indexes a project's commits: their messages, the lines they changed, and which definitions each one added,
changed or removed. Agents ask with the `commits` tool, or with `search` and `scope: history`:

- a question (`query`): "why is TEI off" finds the commit that turned it off, with the hunk that did it;
- `path`: the commits that touched a file, newest first, through its renames (commits made in the same second keep the
  order they were made in);
- `symbol`: a definition's life, oldest first (`added`, `changed`, `removed`); with `exact: true`, git's own line
  history of it (`git log -L`), at most 50 commits;
- `author`, `since` and `until` (seconds), and `ref` (a branch or tag) narrow any of them.

The `commit` tool shows one commit: its message, its files and its changed lines (with `query`, only the hunks that hold
one of its words). From a terminal: `drgnx search commits ROOT why is TEI off`, or `--path`, `--symbol`, `--author`.

What is kept follows the file index's rules. A file your `.drgnx/search.toml` or `search.rules` ignores, or marks
`no-embed`, is found by its words but gets no vectors; a lock, vendored, generated or secret-named file (`.env`, `*.pem`, `id_rsa`, …) is
listed by name only. The history applies the file index's content rule too: a file with a secret inside (a private key
block, a token) under any name is listed by name only, in the commit that adds the secret, in the one that removes it
and in one that changes another line of it. A history built before this rule is read again from git. A merge keeps its file list and how it resolved conflicts, not what it brought in. A commit of more than 200 files
keeps its whole list and the changed lines of its first 50 files.

The local branches and tags are read; each new commit is read once. A commit that no branch or tag reaches any more (a
rebase, a deleted branch) stays 14 days, then goes.

Only commit messages get new vectors. The changed lines are found by their words and paths, and a vector that they got
earlier still answers. The messages are embedded by the same engine, under the same pauses (battery, load, the disk
floor, your pause) as the files', after them; until then the words and paths still answer, and the last line says how
many messages wait and why. A message that is too long for the model is not sent again. When a request fails and the
source still answers a short fixed text, the message that fails again alone is the fault: it is sent again after a wait
that grows. A source that answers no message is down, and no message is held against it. A commit with no message gets
no vector. Once a project's history was asked about, its messages are filled after a restart
too, with no new question.

`search.history-vectors = false` sends no commit message to the model (default: true; you or the repository's settings
file can set it). A vector that exists stays and still answers, and the search of the history by words, names and paths
needs no vector. A change counts at once, also in a fill that runs (the request that is out ends). Set it to true again and the
messages that are left are filled. `drgnx search status` and the status that
agents get say how far the messages are: `history: N of M message vectors` (a message counts once for each model).

A vector pack holds the history only when exported with `--history` (a commit message can name people and machines). On
import, rows of commits your clone does not have are dropped with their vectors.

## The download and its total

`drgnx search download qwen3-embedding-0.6b-q8_0` lists every file it would fetch, each with its bytes, the total
and the exact command to run. Run that command (`--consent-bytes N`) to consent and start the download. A wrong number
is refused with the right command.

The download holds two models, both Apache-2.0 and pinned by their sha256: the embedding model (639,150,592 bytes) and
the reranker, Qwen3-Reranker-0.6B (639,153,184 bytes; used only when `search.rerank` is on). The engine is the build
for your GPU, and the total is the sum:

| Your GPU | Engine build | Total download (bytes) |
|---|---|---|
| NVIDIA, Linux x64, driver 580 or newer | CUDA 13.5 (plus its runtime libraries) | 1,892,135,420 |
| NVIDIA, Linux x64, driver 570 to 579 | CUDA 12.8 (plus its runtime libraries) | 2,060,819,683 |
| NVIDIA, Linux arm64, driver 580 or newer | CUDA 13.5 (plus its runtime libraries) | 2,002,949,996 |
| AMD, Linux x64, with ROCm 7.x installed | ROCm | 1,533,832,836 |
| Apple silicon | Metal | 1,295,012,201 |
| Intel, and any GPU the vendor build cannot drive, Linux x64 | Vulkan | 1,314,186,714 |
| The same, Linux arm64 | Vulkan | 1,307,496,708 |

`drgnx doctor` names the build chosen for your machine and why a vendor build was not used (an old driver, no
`/dev/kfd`, an AMD card outside ROCm's list).

Your consent and the record of what is installed stay across updates. The hub keeps them in their own file, `search.db`
in its state folder, and an update never makes that file again: it only moves it forward. A hub update does not ask
you to consent again, and it does not download the model or the engine again. The first hub that has this file takes
over what an older hub kept in `runtime.db` (your consent, the install records and the pinned server certificates), once.

## The air-gapped install

On a machine without the network, copy the model's files into a folder (from a machine that downloaded them, or from
the model host by hand), then:

```
drgnx search model import MODEL FROM
```

MODEL is the model's name (`drgnx search embedders` lists them); FROM is the folder. For the built-in model, the
folder holds its files as the host names them (`model.safetensors`, `tokenizer.json`, …). For the engine, it holds
the GGUF and the engine archive (and the runtime archive) of this machine's build, as the download names them.

Every file is checked by its size and sum first; a wrong or missing file is refused by name and nothing is installed.
On the same filesystem the files are linked, not copied; across filesystems they are copied and checked again. The
import is an install like a download: while a download of the model runs, the import is refused, and the reverse.

Search uses a model only when its install says so, never because files happen to be in the cache. When a file of an
installed model goes missing, the model reads as gone (`search/embedders` says which file): download or import it
again.

## What the vendor runtimes need

- **NVIDIA:** a driver new enough for the build (580 for CUDA 13.5, 570 for CUDA 12.8). The CUDA libraries come in the download.
  When the driver does not answer (`nvidia-smi` fails, most often after a driver update without a reboot), search
  waits for it rather than run on Vulkan, and the status says why: reboot.
- **AMD:** the ROCm 7.x libraries from your distribution (`rocm-hip`, `hipblas`, `rocblas`, `rocsolver`,
  `rocm-runtime`) or AMD's ROCm install; upstream's build bundles none. You must be in the `render` and `video` groups.
  `doctor` names each library that is missing.
- **Intel and the fallbacks:** a Vulkan driver.

## Which GPUs

By default the fastest GPU runs. When more usable GPUs exist, `doctor` lists them. `search.gpus` sets which run:
`"all"`, `"top:2"` or `"ids:CUDA0,CUDA1"`. Each runs its own engine on its own device, and batches go to each by its
measured speed. `CUDA_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES` and `HIP_VISIBLE_DEVICES` are respected.

On an NVIDIA card the engine's release has no compiled kernels for (an RTX 2060, Turing, is one), the driver compiles
them on first use and keeps them in `~/.nv/ComputeCache`. The first index after an install or a driver update waits
for that once: about 70 s on an RTX 2060 Max-Q, the GPU idle meanwhile. Later starts read the cache: the same first
index then took 23 s (12 chunks a second).

### The notice for more GPUs

When Hrafn finds usable GPUs beyond the fastest, the editor shows one notice, once for that set of GPUs. It names them and offers
"use them" (sets `search.gpus` to `"all"`) or dismiss. Nothing waits on it, and indexing goes on with the fastest GPU either way.
Either answer is remembered (`search.gpus-noticed`), so it is not shown again; a different set of GPUs (a new card) shows it once more.

## No GPU, and battery

A machine with no usable GPU waits for your choice (`search.no-gpu`): `"pack"` (vectors from a pack or a remote
GPU), `"cpu"` (indexing on the CPU within your CPU limit) or `"cpu-idle"` (on the CPU only while the machine is idle).
On battery, search works as on AC: it uses the fast GPU, for a question and for bulk indexing. This uses more of the battery.
Two settings change it:

- `search.battery-gpu` is `"dgpu"` (the default: the chosen GPUs), `"igpu"` (only the integrated GPU) or `"pause"`. With
  `"pause"`, a question still uses the engine as on AC, and only bulk indexing waits for AC. With `"igpu"` or `"pause"`, the
  built-in model stays on the CPU on battery, so a GPU that sleeps is not woken for it.
- `search.battery-engine` is `true` (the default) or `false`. With `false`, bulk indexing on this machine waits for AC, with
  the engine and with the built-in model. If you set only `search.battery-gpu = "pause"`, it counts as `false`.

A value that you set stays as you set it.

On battery, no mode starts the engine before a question or an index run needs it, and an engine that is kept warm stops after
five idle minutes. The charger starts it again.

The built-in model runs on the device that was the fastest when it was measured. That choice is kept. One that was measured on
battery counts only on battery: the first start on AC measures again and keeps the new choice.

`drgnx search index ROOT --now` fills the index now, also on battery and on a busy machine (not when the disk is near its
floor). This holds until the index is complete: each source of vectors has answered, and nothing is missing. When a source
is down, it goes on holding, for days if necessary, and your own machine's engine works on battery in that time. A pause or a
stop ends the work at once. After you resume, it goes on.

## Fresh vectors

An answer is as of now, like grep's. A saved file is indexed about 100 ms after the last save, and its new chunks are
embedded before anything else, on battery and while you type too. Only the backlog (files never embedded) waits for a
pause in typing, and for AC where your settings say so ([No GPU, and battery](#no-gpu-and-battery)).

A question asked right after an edit embeds the edited files' missing chunks first, within `search.fresh-ms`
(150 ms by default; 0 turns it off), at most 32 keys for one question. A request that is still running when the time
is up goes on, and its vectors are kept for the next question. What doesn't fit is answered from the vectors there are,
and the lag line says
`pending: N chunks newer than the vectors`. Chunks without a vector yet are never silently missing: the lag line says
`vectors: pending: N chunks in M files`, and exact, keyword and symbol search already find them.

## When a part does not answer

The search is a process of its own, which the hub starts and keeps. When it ends, only the search stops: your sessions,
your jobs and `code op=read` go on. The hub starts the search again by itself, in some seconds. A question at that time gets
the error `unavailable`. The question of an agent waits for the search and is asked once more, and `drgnx search` waits
for it too. A change that had reached the search (a build of an index) is not made again by itself: nobody knows whether it was made.
When it ends again and again within a minute, the hub leaves it down and tells you. `drgnx services restart index` then
starts it again, with no restart of the hub.

One project can be the cause: its index ends the search each time that it opens. A project that was opening at two ends is
closed for search, and a question about it says so. The other projects go on. `drgnx search index ROOT` tries that
project once more. When three projects in a row end the search and no other one opened between them, the fault is not in the
projects: the search is then down, as above.

This machine's vector server (`drgnx embed serve`) is a part of the search. After a restart of the search it is off, a
notice tells you, and it stays off until you start it.

A part that is down or reduced is named, never skipped quietly. An answer lists each one as a notice, with its kind and
reason, at the end of its vectors line: `no-model` (no embedding model answered), `embed-down` (an embedder that was
asked did not answer, with its error, also when another one gave the vectors), `rerank` (the reranker is missing or
failed, and the fused order stands) and `cpu-fallback` (the built-in model lost its GPU and runs on the CPU). A
question that asks for no vectors (`mode: text`, `regex` or `pattern`) carries no notice and prints no vectors line:
nothing is missing from it, and you chose the mode. Any other answer with no vectors gives the reason as `no-model` or
`embed-down`; the text of a reason is never a default. The same
rows are in `drgnx doctor --json` as `degraded`, with the machine's job admission (`jobs-off`: you switched this
machine's jobs off) and in `jobs --once` under the machine.

With no project open, the hub's `status` names the embedder as `embedder` from the hub's start. `state` is one of:
- `planned`: `device` is the GPU the engine is planned on (what the machine offers; the same reading as the `vendors`
  rows of `drgnx doctor`), or the CPU when you chose it with `search.no-gpu`.
- `running`: `device` is what a built-in worker said it runs on (and, after a lost GPU, `fallback`: the same facts as
  `worker` in `search status`), or the planned device once the engine is up.
- `waiting`: the engine would run and cannot yet; `why` says it (not installed or not consented, a build that cannot
  run now).
- `none`: no engine runs here; `why` says it (no GPU is visible and `search.no-gpu` is not a CPU choice). The indexer
  never falls back to the CPU on its own.

`embedder` is absent only in the first moments of the hub, before the machine's GPUs are read.

The engine starts when the hub chooses it and stays up between requests (`search.engine.keep-warm`, `"always"` by
default), so even the first question costs milliseconds, not a start: a start measured 0.5 s on an RX 7900 XTX and 1.7 s
on an RTX 2060. On battery it stops after five idle minutes, and only work or the charger starts it. With the default model
at its whole context (8,192 tokens) it holds about 1.9 GB of video memory while it's up, or less where less is free
(it then starts at a smaller context). `"on-demand"` stops it after five idle minutes. `drgnx doctor` and `search status`
say which one runs.

## Limits

Each is enforced; hitting one slows indexing and never fails it silently.

| Setting | Limit |
|---|---|
| `search.cpu-limit` | percent of the machine's CPUs: the engine's threads, `cpu.max`, and the grammars' parse workers at once |
| `search.memory-limit` | MiB of RAM: `memory.max` |
| `search.vram-limit` | MiB of video memory: the engine is sized to it and refused when it would pass |
| `search.gpu-busy` | percent the GPU may be busy: batches are paced |

## A game or a job on the GPU

While another program works on the engine's GPU, indexing waits after the batch it is on and goes on when the program
stops. `drgnx search status` names the program (`held`, with the reason). Two things count: a process other than
our own engines that uses at least 10 percent of the GPU (NVIDIA: the driver's library, read inside the hub, so a look runs no program; AMD and Intel: the DRM client list in
`/proc`), and free video memory under what the engine needs. A program that only holds a context open and does nothing
(a compositor) does not hold the GPU, and the hub's own engines and its own looks at the GPU never count: an engine's
memory is measured when it starts, again at every restart. While indexing waits, the hub looks at the GPU every few
seconds, once, however many searches come in.

A search never waits for the GPU: while the engine is held, or busy for more than a second with indexing, the answer
comes from the keyword, symbol and path lists, and it says why it has no vectors. The one wait is the engine's start:
the first question after it has ended (five minutes idle) waits for it to start again, about half a second to two
seconds.

The CPU and memory limits are held by a systemd user scope where your user manager runs; without one, `doctor` says the
limit rests on the engine's thread count alone.

## TEI, an optional provider

llama.cpp is the built-in engine and the only one drgnx installs. TEI (Hugging Face's text-embeddings-inference) is an
optional provider you run yourself: add a `tei` provider that points at it. drgnx never downloads, installs or starts
TEI; it only tells you whether your hardware can run it and prints the command. `drgnx doctor` has the verdict per
device, as `TEI on <device>: supported | experimental | unsupported | CPU only: <reason>`, and, where it runs, the
container command (a `podman run` line; on macOS, `brew install text-embeddings-inference`).

The table is TEI's README at release 1.9, read on 2026-11-24
(<https://github.com/huggingface/text-embeddings-inference>):

| Hardware | Verdict | Image |
|---|---|---|
| NVIDIA 7.5 (Turing) | experimental | `turing-1.9` |
| NVIDIA 8.0, 8.6, 8.9, 9.0 (Hopper) | supported | `1.9`, `86-1.9`, `89-1.9`, `hopper-1.9` |
| NVIDIA Blackwell 10.0, 12.0, 12.1 (DGX Spark GB10) | experimental | `100-1.9`, `120-1.9`, `121-1.9` |
| NVIDIA below 7.5 (Volta, Pascal), or a driver older than CUDA 12.2 (535) | unsupported | none |
| AMD Instinct MI200, MI300 | experimental | `rocm-latest` |
| AMD consumer Radeon (the RX 7900 included) | unsupported | none |
| Apple Silicon M1 to M4 | supported, on Metal | `brew install text-embeddings-inference` |
| Intel GPUs | unsupported (not in the README) | none |
| Linux CPU, x86_64 and aarch64 | supported, but slow and not for indexing | `cpu-1.9`, `cpu-arm64-1.9` |
| Windows | no official native build | none |

Vectors from TEI and from llama.cpp are never mixed: another model or provider is another fingerprint, and the project
is indexed again for it.

## What the engine does

Once each minute in which it had requests, the hub log has one INFO line, "search: engine requests in the last minute", that
names each caller with its requests and texts (for example `tier2 <project> requests 4 texts 120`; the callers are `tier2`,
`history`, `fresh`, `overlay`, `entities`, `question`, `self-check`, `hold-look` and `unknown`). The warnings and errors of
llama-server's own output go to the hub log at WARN. A round of entity vectors that stores nothing, or that no embedder
answers, ends with a WARN line that names why.
