# The agent workbench

An agent outside drgnx (Claude Code, opencode, and others) uses the hub through two links: its **bridge**
(`drgnx mcp-bridge`, which serves the tools) and its **hooks** (`drgnx agents hook EVENT`, which the agent calls
at each hook point). The hub keeps one **agent session** for each agent process and joins both links to it.

## The agent session

- **One key.** The key is the bridge's identity, `ext:KIND:PID-HASH`: the kind of agent, the process id of the agent and
  a hash of its start time. A new process with the same pid gets a different key.
- **One state.** A session is `live` or `gone`. A live session holds whether its bridge is attached, the hook sessions
  that joined it (at most 8), and the git worktree the agent works in. A gone session holds why it ended:
  `process-ended` (the agent process ended) or `hub-start-found-no-process` (the hub started and the process was
  already gone).
- **The join.** At `session-start`, the hook sends the process ids of its parent chain (nearest first, at most 8) to
  the hub (`agents/hook-session`). The hub joins the hook session to the nearest process that has a live bridge of the
  same kind. If no bridge is attached yet, the hook is not joined, and the hook prints `session-unjoined` in its log.
- **A clear and a compact.** `clear` makes the new hook session the only one of the agent. `resume` and `compact` add
  to the sessions that are there. The end of an old hook session after a `clear` changes nothing.
- **The end.** The hub watches the agent process, and its end makes the session `gone`. A restart of the hub reads the
  sessions from the file: a session whose process is gone ends with its reason, a live one waits for its bridge to
  attach again, and a gone row is removed.

The method is `agents/hook-session`, which only the hook calls. It never starts a hub.

## Handles and the seen ledger

A **handle** names a range of a file's text: `H:src/a.rs:3-42@0123456789ab` (a range), or
`H:src/a.rs#alpha:3-42@0123456789ab` (a definition). The numbers are the first and the last line, and the last part is
the first 12 hex characters of the SHA-256 of the range's bytes, then `.K.` and the hex characters of the range's window
(16 of them; 8 when K is 3, where the two halves of the window are the same number).
The answer of `code op=read` is the lines of the range as the file has them (`numbers: true` puts a number on each),
then one line `@3-42 0123456789ab.3.…`: the range and the **proof**. With the path in front, `src/a.rs@3-42 0123…`,
it names the range to `change` (and to `code op=read args={handle}`); a read by a name writes the path itself. The rows
of `search`, `symbols`, `outline` and `usages` end with their handles only with `handles: true`.

**What each part of a handle protects:** the path and the line numbers say the place that was shown; the hash of the
range says that its lines still hold the text that was seen; `.K.WINDOW` says that it is the same place among equal
texts, and finds it when lines above it moved it; `~TAG` (a linked worktree) says the checkout, so a handle of one
worktree changes no other.

**A large read is folded.** A range of more than 12,000 bytes that does not lie inside one definition answers the
signatures, the first doc line, the small items, and one line for each long body (its lines and size). A document
(Markdown, Org) answers its headings and the first line of each section. Such an answer has **no proof**, so no change
can name lines that the agent did not see: read a body by `lines` or `symbol` for one. Each run of its lines starts
with `@A-B`. `full: true` sends every line.
A range inside one definition is never folded; past 24,000 bytes it is cut, and `more: lines A-B` names the rest.
Only the lines that were sent are recorded as seen.
**A handle names the place that was shown, not a text at a line number.** The window is the range with K lines on each
side of it (fewer at the start and end of the file): at least three, and as many as make it stand in one place of the
file. A change takes a handle as follows:

- The window stands at the handle's numbers: the change goes there. When the window also stands somewhere else, and the
  text is at the numbers, the place is in doubt: the change is refused, and the answer gives the other place with its
  text.
- The window stands in exactly one other place, and the text stands nowhere else: the change follows it. The first line
  of the answer says `moved: lines A-B are now C-D`, and the answer shows the new place with its lines after the change.
  When the text stands elsewhere too, the change is refused with the handle of that place. A change of a part (`lines`, `after`) is refused after a move, with the handle of the place now, and so is a
  `def` of `rename`, `signature` or `move`: their numbers can be old.
- The window is not there, because a line beside the range changed: the change goes in only when the text is at the
  handle's numbers and nowhere else in the file. So text that was removed and written again at the same numbers, once
  in the file, takes the change.
- Known limit: the shown lines were changed or removed, and a full copy of them with three lines on each side stands as
  the only one elsewhere. The change goes into the copy. The answer says so and shows the lines, so check the place.
- Known limit: equal lines, or a copy of the block, put in or taken out before the shown place can leave the handle's
  numbers with the same text around them. No reading of the text can tell, and the change goes to the numbers.
- In every other case the change is refused. Each handle that a refusal gives, also one of `change replace`, names
  only lines that stand in the answer, with their numbers. An answer shows at most 40 lines. For a longer range the
  handle names the shown part, from just before the first changed line when the hub still has the text that was sent,
  and the answer says so: read the range again for the rest.
- A change that followed a move, or that replaced text which stands elsewhere in the file too, shows the lines that it
  replaced under `replaced:`. Look at them: in the two cases above, they are how a wrong place is seen.
- When 64 lines on each side do not make the window unique (long runs of equal lines, as in a lock file or a log), the
  handle ends in `.0` and no change takes it: name a longer range.

`path:line@hash` of a search answer carries the same window.

The hub keeps what it sent under each agent key, the **seen ledger** (the key and one row for each range sent, with
the call that sent it and the text).

**A read answers the text every time.** A session and its subagents ask under one key, and no MCP request names the
agent that asks (a `tools/call` of Claude Code names only the tool use). So no range is answered with `unchanged`, and
no diff is given against text that another agent was sent. No kind of agent is known to have no subagents, so this is
the one rule for every kind.

- **A read that names no lines and no symbol** answers at most 100 lines, and the last line says `more: lines 101-300`.
- `fresh=true` also makes the hub forget what it sent up to the call that sent the range.

The ledger is no proof for `change`: an agent's place carries its own (below). A `clear` or a compaction of the agent's
context empties it, and so does the end of the agent process. A hub restart keeps the ledger; a power loss may drop the
last rows. A range sent `workbench.seen-max-calls` calls ago or more (default 40) is no longer in it.

## The overlay: change, check, commit

An agent does not write to the disk. Its changes go into its **overlay**: one fork of the editing model for each agent
session and worktree. The files on the disk stay as they are until a commit. While a file is
in an overlay, the agent's own edit of it is refused (the hook of an outside agent, and the file requests of a session
that drgnx runs): commit or discard that file first, with `paths`.

- **The proof of a read** is its last line, `@A-B CODE`: 12 characters for the text of the lines, the lines around
  them, the checkout and the path. A call with it names those lines, also when lines added above moved them. It is
  refused when the text changed, when the same text now stands where other lines are around it, when it stands in two
  places (the answer names them), and for another checkout or path (the answer says which `worktree` to pass). A range
  whose text stands twice in the file gets the longer proof `HASH.K.WINDOW` (above), which is also accepted.
- **`change`** puts changes into the overlay. Op `edit` takes `changes`, or the keys of ONE change as its `args`: that
  one is checked and written at once (`commit: false` keeps it in the overlay). A change with no proof of a line
  (`create`, `after: 0`, a patch) that writes and names no `worktree` is refused when the project has more than one
  checkout; the answer of a write with no `worktree` then names the checkout. Each change names its place and gives
  the `new` text. After a read, the place is `at` (`PATH@A-B PROOF`, the path and the last line of the read) with one
  of:
  - `from` and `to`: the first and the last line of the place, whole and with their spaces; `from` alone takes its own
    lines. A text that stands more than once in the range is refused with the lines where it stands (two lines may name
    a place). `from` alone on the first line of a body, with a whole new body, is refused: give `to`.
  - `old`: a text (a part of a line, or more) that stands once in the range; `new` takes its place.
  - `after`: a line of the range (or its number); the new lines go below it.
  - `lines: "A-B"`: those lines of the range, in the file's line numbers. Nothing: all of the range.
  - `edits: [...]`: several of these places of one `at`, in one entry.

  **A small change with no read.** `{path, old, new}` names no proof: `old` must stand exactly once in the whole file
  and has at most 40 lines. A text that stands in more places is refused with their lines; one that is not there is
  refused too, so of two agents that change the same text the second one finds it gone. A match inside a longer name is
  said. Text that your editor holds and has not saved counts as the text of the file, and nothing is written under it.
  A file that you may not see is refused the same way whether it holds the text or not. There is no form of this for a
  whole file or for all places: that is `replace`.
  A handle (`H:…`) of a search, symbols, outline or usages answer stands for `at`, with `lines` or `after`, or alone.
  With no read: `{path, after: 0}` (the start of a file) and `{path, create: true}` (a new file). The proof covers all
  of its range: when one of its lines changed, the place is refused, also when the part you named did not change. A
  range that lines added above moved is followed, for a place by its text. Several changes of one call can name parts
  of one range; they are judged against the text as the call found it, and parts that overlap are refused. The answer
  says where each place was and where it is now (`7-9 -> 7-10`), then the proof of each range as the call leaves it,
  so the next change needs no read (with `commit: true` it is the one line below). New lines end as the lines that they
  replace, `\r\n` or `\n`. Op `patch` takes a patch in the form of
  git (`--- a/FILE`, `+++ b/FILE`, hunks after `@@`) or with
  not read. It changes and adds files; it does not remove or rename one. Each change has its own outcome line
  (`1. in H:…` or `1. refused (…)`). **A call is made whole or not at all:** when one change is refused, nothing of the
  call is written, the answer is an error that says so, and the other changes read `not made`. Send the whole call
  again.
- **A private file is not changed here.** The overlay keeps the text of its drafts, so `change` refuses a call that
  would change a file that is on the deny list, has the name of a secret file, or that git ignores, and a file that the
  hub cannot ask about now. Nothing of the call is written. Use your own edit tool for such a file. A file that only a
  glob of `replace` named is left out.
- **A place with no hash is refused** for an agent: `path` with `lines` or with `after` above 0, and `path:line` or
  `path:A-B` of `replace` and of the `def` of `rename`, `signature` and `move`. Line numbers prove nothing about the text,
  and the agents of one session share one key, so the hub cannot know which of them saw the lines. The refusal writes
  nothing and gives the form that goes in (the handle, or `path:line@hash`) with the current text of the lines, so one
  more call is enough. The editor's own calls keep these forms.
  A handle that a `code` answer gave for a file of the overlay is a handle of the overlay's text, so it is accepted by
  an edit in that overlay. A handle of text that your editor holds and has not saved is refused by that name: save the
  file first.
- **`change replace`** makes one replacement in a list of places. `handles` names them: each entry is a handle, a
  `path:line@hash` as a search answer gives it, or `path:all` for a
  whole file. A path with `*` and `:all` (`crates/**/*.rs:all`) names each file of the worktree that the glob matches:
  no file on the deny-list (the answer says how many it left out), at most 500 files, and a file with no match is not an error. A glob with no `/` matches at any
  depth. An exact line of a `code search` answer to an agent with `handles: true` reads `path:line@hash: text`; the hash
  is of that line. When the line has another text now, `replace` refuses the place: search again. A ranked hit of such
  an answer ends in a handle, which does the same for all its lines. Give `old` and
  `new` (literal text; with `word`, only whole words), or a structural `pattern` and its `rewrite` (only for a language
  with a grammar; a match belongs to a place when it begins in its lines).
  - All places are found on the text before the call. So a place that adds lines does not move the next one. Two places
    with different lines that share a line are refused.
  - When one place has no match, nothing changes and the answer names each such place. With `partial: true`, the other
    places change.
  - A handle of other text is refused. A `path:line` or `path:12-40` place (at most 50 lines) has no hash: an agent's
    call is refused (above), and the editor's call is refused when its session read other text at one of the lines.
  - The answer shows each changed line before and after, in short form (at most 30), and names each file that changed
    since the session read it.
- **`change rename`** renames one Rust definition and its uses in one call. `def` is the place of the definition and
  `to` is the new name. The answer shows each changed line before and after (at most 30).
  - `def`, also of `signature` and `move`, is the handle that `code` `symbols` or `outline` gave for the definition
    (`H:src/a.rs#name:12-30@…`), or `path:line@hash` of the line with its name. A handle whose lines are the
    definition's own takes that definition; where one line holds two, its `#name` and its last line say which. Any other
    handle (a `search` hit, a range that `read` gave) is taken only when its lines hold the name of one definition and
    its `#name`, if it has one, is that name: the `#name` of a `search` hit is the first definition of its piece of the
    file alone. The lines of an `impl` or `extern` block, with no `#name`, take nothing in it. Else the refusal names
    the definitions in those lines, each as a `def` that the op takes. A `path:line` or `path:A-B` with no hash is the
    user's only.
    `op=help` says these forms.
  - A use is changed only when the text itself decides it: an import, a path (`module::name`, `Type::name`), a bare use
    in the definition's file or in a file that imports it, and `self.name()` or `Self::name` in an `impl` of the type in
    its own file. **A method that is called on a value is never proven**: the resolver reads no types, so `v.len()` can
    be a call on any type.
  - A path also counts from another crate of the workspace, when it starts with the crate's name in `Cargo.toml`
    (`[lib] name`, else the package name with `-` as `_`) and that crate depends on it and does not rename it; and
    through a `pub use` of the definition under its own name (a glob `pub use` does not count).
  - Every other place in Rust files that has the name is listed, and nothing changes: a method on a value, the body of a
    macro, a glob import, a local of the same name, another crate's `crate::` path. Each comes as `path:line@hash` with
    its line. Copy each into `include` (it is a use) or `skip` (it is not) and call again. A place that you left out is
    named again. A line that changed since the answer is refused. The answer lists at most 40 places, with a count of
    each reason when there are more: answer these and call again for the next ones, or, for a name that many types
    have, use `search` and `replace`.
  - A file that is not Rust has no use that the call changes. The answer says how many of them hold the name and names
    at most five: a document or a test case can need a change by hand.
  - A string that holds the name is not a use and does not change (an attribute such as `default = "name"` too: your
    type check finds it). A comment is not a use: the name changes in a code span or a doc link written as `` `name` ``
    (for a method only as `` `Type::name` ``), in the files where code changes. A link without backticks stays.
  - Run `tx check` and then your type check: they are the proof of the rename.
  - **With a language server.** Where the server of the file's language can run (`servers.here`, a command in
    `servers.each`, a trusted folder), it is the only proof, in every language that has one. Its edits are written; each
    other place with the name gets a definition question, and a place about which the server says nothing is listed for
    `include` or `skip`. A server that is not ready, has ended or answers with a part changes nothing, also for Rust: the
    built rules are only where no server can run. With no server, a file of another language lists each place as open.
    The call is refused while your overlay deletes a file of that language, because the server still reads it.
    `signature` and `move` of Rust take their uses from the server in the same way.
  - **`signature` and `move` in another language** need the file's language server; with none that can run, the call
    says what turns it on. `signature` rewrites the lists that the grammar names `parameters` and `arguments` (Python,
    C, C++, JavaScript, TypeScript, Go, Java, C#, Luau among others); a use that is no call and no import is listed,
    and a call that names or spreads an argument, or that may pass the first parameter of a method as the value it is
    called on, is refused.
  - **`move` in another language** takes the top-level statement of the definition, with its comment and decorators, to
    the end of `to` (an existing file), and runs the server's import actions on the files that change. It is written
    only when each name in the moved text reaches the definition it reached before, each use reaches the new one, the
    two files do not import each other, and no file has a new problem. Otherwise nothing is written and the answer says
    why. It refuses a nested definition, a statement of more than one name, a target that already uses the name, and a
    server that does not rewrite an old import. A string or document that names the old module stops the move: put each
    listed place in `include` (rewritten) or `skip`. A comment or string with the bare name is only listed. The order
    in which imports run is not proven.
    `tx check` adds what the server says of the changed lines; it stops no commit, and a server that loads is named and
    not waited for. Where the server of a changed file is off or cannot run, a line says which one and what turns it on:
    no problem listed is then no pass.
    deny list kept out, without their names, because they can hold a use; `imports`, `signature` and `move` say it too.
    While the hub cannot tell what the deny list says, the whole call is refused.
- **`change imports`** changes the `use` declarations at the top level of Rust files. `add` and `remove` are lists of
  `{"path": …, "item": …}`, with the item as written after `use` (`a::b::C`, `a::b::C as D`; `remove` also takes the
  name the file uses). An added import joins the declaration of its module when there is one. `prune: true` removes the
  unused imports of the files that the overlay has changed.
  - In another language `prune` asks the file's language server for its own actions that add missing imports and remove
    unused ones (or organize them, which can also reorder them), and writes only their edits to that file. A server that
    cannot run, or offers no such change, is named; `add` and `remove` are for Rust.
  - A removal of an import that is not there changes nothing at all.
**A large read is folded.** A range of more than 12,000 bytes that covers several definitions answers the signatures,
the first doc line, the small items, and one line for each long body and each further run of doc lines (its lines and
size). A document (Markdown, Org) answers its headings and the first line of each section. Such an answer has **no
proof**, so no change can name lines that the agent did not see: read a body by `lines` or `symbol` for one.
`full: true` sends every line. A range inside one definition (with the doc lines above it) or inside one section is
never folded; past 24,000 bytes it is cut, and `more: lines A-B` names the rest. Each range that a folded answer names
leads to its text. Only the lines that were sent are recorded as seen.

  `{"remove": {"at"}}` and `{"move": {"from", "to"}}`. Positions count from 0 and leave out `self`. Every call gets
  `value` for an added parameter.
  - A use that is not proven refuses the call, and `include` and `skip` answer it, as for `rename`. A use as a function
    value is not proven: its calls are not at that place.
  - Refused: a method of a trait or of a trait's `impl`, the removal of a parameter that the body names, a list with a
    comment, and edits with which a file does not parse.
  - A call over several lines becomes one line: `tx check` with the format command puts it back.
- **`change move`** moves one top-level item of a Rust file (a function, type, constant or static, with its doc
  comments and attributes) to another file of the same crate. `def` is the place of the item; `to` is the file, which
  must exist (`change edit` creates one, and you declare its `mod`).
  - The item goes to the end of the file, or before the file's inline `#[cfg(test)]` module, after which clippy
    takes no item. The `use` lines that the call adds are not sorted: rustfmt sorts them.
  - The item takes the imports that it names; each proven use names the new place, and the old file imports the item
    when it still uses it. A private item becomes `pub(crate)` when a use stays outside its new module. Imports of the
    old file that only the item used go.
  - A use that is not proven refuses the call, and `include` and `skip` answer it, as for `rename`.
  - Refused: a method, a move to a module that has the name, a `self::` or `super::` path in the item, a private
    neighbour that the item uses, and a use from another crate.
  - The answer names as "not proven" what only the types can show: a trait that the item uses through its methods, a
    glob import, and a private field or method that the old place allowed (a field of the moved type that the old file
    names, or a private member of the old file that the item names). The names are matched with no types, so a member of
    another type with the same name is listed too.
- **`code` reads the overlay.** `read`, `symbols`, `outline`, `usages`, exact `search` and structural `pattern` search
  of the agent answer from the overlay text of a changed file (parsed at read time), and from the disk for every other
  file. Another agent and you do not see the overlay. A structural answer says how many overlay files have no vectors.
  An exact hit, a definition, a use and an outline of a file whose text is not the disk's say so: `source` is
  `overlay`, or `unsaved` for text that your editor holds.
- **Search by meaning reads the overlay too.** A ranked search never gives the old text of a changed file. It ranks the
  new text of an overlay file when the vectors of the project come from the model engine of this machine: the first
  search after a change embeds the changed parts in the background and does not wait for them, and a later search finds
  them (its hits say `overlay`). The lag line says `N changed files not ranked by meaning (search exact or symbols): …`
  and names them (at most ten): text that has no vector yet, unsaved editor text (it never gets one), every changed
  file when another machine or the built-in model ranks the search, or files past the 64 MiB that the hub holds for
  such vectors. The vectors are in memory only: no overlay text is written to the index or sent to another machine.
- **`tx check`** looks at the overlay only and runs no build and no test. It gives the problems that it found and a
  `token`. The token is of the files that the check saw: every
  file of the overlay, or with `paths` only those files (an agent must give them, see below). The answer names them (`files: …`); an empty overlay gets no
  token. A check of a file that changed on the disk under the overlay gives no token: it names the file and the next
  step. That is `tx rebase` when the two changes can be merged, and `tx discard` with `paths` of the file (then read it
  again and make the change again) when the disk changed the same lines. The words name a file that was removed, one
  that was made on the disk, and one that cannot be read (not text, a folder, no permission), with its step; such a
  file stops no other one. A commit that the disk refuses says the same. `paths` of the other files checks and commits
  them alone. A check of a part
  judges the disk with those files only, so a name that only another file of the overlay defines is reported.
  - **What it checks.** The parser (tree-sitter) reads each changed file of a language whose grammar is installed: Rust,
    C, C++, shell, Python, JavaScript, TypeScript, TSX, Go, Java, C# and Emacs Lisp. It lists the parse errors that
    the grammar reports, at any line: for a bracket too few or too many, the parser often stops far from your edit. An
    error that the text had before your change ends with `(there before this change)`. Below an error that the text had,
    the grammar shows no more errors: in Rust, a new bracket with no partner is still named (`` `{` has no partner``),
    and other new errors there are not listed. A Rust file that the language's own parser reads has no parse error.
    That parser calls itself for each level of nesting, so it is not given a file that nests over 800 levels of the
    syntax tree, or whose errors cover that much text while the brackets pair: the grammar's errors stand alone, and
    the answer says `not confirmed by the Rust parser: … (too deep or too broken to confirm)`. In the other languages,
    a grammar that does not know a new syntax can report a valid file. In Rust it lists also a call of a name with no definition in sight, on the
    changed lines only (not in a file with a glob import). It does not check types: your compiler does that.
  - **What it does not check.** A file of another type (TOML, Luau, Markdown, JSON), a deleted file, or a language
    whose grammar is not installed is `not checked: … (why)`. The last line is `no problems` only when every file was
    read and nothing was found. Otherwise it is `no problems found, but not every file was checked`, or `no check ran`.
- **One call: `change` with `commit: true`.** Each op of `change` takes `commit: true`: it edits, checks and writes in
  one call, with an optional `message`. It writes only the files that this call changed, and only the texts that its
  own check saw. It writes nothing when your overlay already held a change of one of these files from an earlier call,
  when another call changes one of them while this one runs, or when the check finds a new problem. The change stays in
  the overlay then, and the answer says why. After a new problem the answer gives a `token`: correct the text and send
  that change with `commit: true` and `token`, and the other files of the token are written with it and named in the
  answer. The separate calls `tx check` and `tx commit` stay. When the call did what was asked, the answer is one line,
  `written: PATH@A-B CODE`, which is the proof of the new lines for the next change. `(was C-D)` says which lines were
  replaced when their count is another one; a git commit and its notices follow; `not checked` says that a file was
  not read by every check. A refusal after a file was written (a git hook that says no) says that the files are on the
  disk. `replace` answers the count of each file, where the old text still stands as a word, and the matches that are
  a part of a longer name; `show: true` lists each changed line.
- **`tx commit`** takes the `token`, and an optional `message`. It writes the files of the token and no other; the
  other files stay in the overlay. (`paths`, when given, must name the same files.) It writes only when the texts of
  those files are the ones `check` saw, and each file on the disk is as it was when the overlay first touched it, or
  has the overlay's text already. A change of another file of the overlay does not make the token stale. Each file is
  written only when it still holds the text that the commit read: a file that another program changes at that moment
  keeps its new text, and the answer names the file and the reason. The write is read back. When the overlay is in a
  git worktree, the files are
  committed in one git commit. When your editor holds unsaved text of one of these files that differs from the disk,
  `check` names the file and `commit` writes nothing: save or drop that text first. When the hub cannot read the unsaved
  text of a file, `check` and `commit` refuse and name it.
  - While a commit of the overlay runs, a `change`, a `tx rebase` and a `tx discard` of that overlay are refused. A file
    leaves the overlay only when its text there is the text that was written; else it stays, and the answer names it.
    When the hub stops in the middle, the tokens of those files are gone: `check` and `commit` once more.
  - A refusal before the first write writes nothing and keeps the overlay. When a write fails or does not read back,
    the answer names the files that were not written and the files that were written and not committed. The written
    files leave the overlay: they are on the disk, and no later commit writes them again. Commit them with git. Then
    repair the cause, and check and commit the files that stayed. If the hub cannot take a written file off the
    overlay, the answer says so and names the `tx discard` that does it.
  - When git does not take the commit after the write, the answer names the files, says that they are written to the
    disk and NOT committed, and gives git's words; these files leave the overlay then. Commit them with git: a
    `tx check` sees only a file that stayed in the overlay.
- **`tx rebase`** applies the overlay again on the disk's text now (a three-way merge by lines). A file that meets a change
  of the disk on the same lines keeps the overlay text, and the overlay is `diverged` for that file until a `tx rebase`
  merges it or `tx discard` with `paths` of the file drops it: to make the change again on the disk's new text, discard the file first. The
  answer of `tx rebase` says so. A
  `diverged` overlay still commits a token of files that the disk did not change.
- **`tx discard`** ends the overlay and drops its texts; with `paths`, only those files leave it. **`tx status`** names
  its state and its files. A name in `paths` that the overlay does not hold is refused. While a commit of the overlay
  runs, a discard is refused. When the commit's end cannot be recorded, the answer names the files that were or can be
  written: compare them with the disk, then use `tx check` or `tx discard` with `paths` of your own files. A list of files over 1,000 bytes in
  `tx check` is a count; `tx status` names them.

**All agents of one session share one overlay** (a session and its subagents have one key). Each agent passes `paths`
with its own files to `tx check` and `tx discard`. An agent's `tx check` or `tx discard` with no `paths` is refused
while the overlay holds a file: the answer names the files and the call with `paths` and `worktree`, and nothing
changes. An empty overlay answers as before, and your own calls (`drgnx tx`) need no `paths`. `paths` separates files,
not agents: when two agents changed one file, its text holds both changes, and the agent that commits or drops the
file does so for both.

### Worktrees

`change` and `tx` take `worktree` as `code` does: an absolute path of a worktree that `git worktree list` names, with
the same checks and refusals. There is one overlay for each session and checkout, and the subagents of a session share
its key. So use one writing agent for each worktree: give each agent that edits its own worktree.

- A path that lies in another checkout, relative or absolute, is refused. The refusal names the `worktree` and the path
  to pass. The same relative path is never written in another tree.
- A handle or a place in an answer for a linked worktree ends in `~TAG`, after its whole proof. Only the handles and
  places that the answer makes carry it: the text of a file comes as it is, however it looks. Give each back as it is:
  `changes[].handle`, `handles`, `def`, `include`, `skip` and `code read` take it. A call for another checkout refuses
  it, and `change` for a worktree refuses a handle of the base checkout. `code read` changes nothing: in a call for a
  worktree it takes a handle of the base checkout when its proof fits the worktree's text.
- `"worktree": null` is the same as no `worktree`.
- Your own `drgnx change` and `tx` compare the tag of a handle with the checkout of `--root`, so you can give them a
  handle from an agent's answer.
- In a folder where git cannot say which checkout it is (a broken or pruned `.git`, a bare repository named by `.git`,
  a repository of another owner, no `git` on the PATH), `code` answers with no handles, and a `read` or a call with
  `handles: true` ends with one line `no handles:` and git's words; `code read` by path works, and by a handle whose proof names the text of its lines.
  `change`, `tx check`, `tx commit` and `tx rebase` refuse with git's words; `tx status` and `tx discard` work, so you
  see and drop an overlay that was made before.

### Binding

An outside agent's `change`, `tx check` and `tx commit` need your binding for its project (`drgnx outside bind`).
Without one, the first `change` is refused with the command to run, not the commit at the end.

### What the hub does not write for an agent

`change` and `tx` ask what the agent's own edit tool asks, before the hub reads or writes a file:

- A path under `.git` (in any case form), the agents' own configuration (`.claude`, `.codex`, `.gemini`, `.envrc`,
  `mise.toml`), a secret file, and a link that leads to one of these or out of the worktree are refused.
- A file on your deny list is refused, with the words of a denied `code` read. While the hub cannot read the list, the
  whole call is refused. `commit` asks again, and asks a last time directly before it writes, after every wait, so a
  list that you change after the edit stops it.
- `commit` asks the permissions matrix for the agent: `code.edit`, `code.ci-config` when a file is a CI or build file
  (`.github/`, `Makefile*`, `build.rs`, `*.sh`, a cargo configuration `.cargo/config.toml` or `.cargo/config` at any
  depth, a toolchain file `rust-toolchain.toml` or `rust-toolchain` at any depth, the job pack `.drgnx/jobs.toml` or a
  preset `.drgnx/presets/NAME.toml`; a path whose links lead to one
  counts), and `commit` when there is a `message`. It asks only for a commit that can happen (the token is valid and the files
  are as they were). When the matrix asks you, the commit is refused and names your cards, one for each of these that
  asks, each with the message and the files. After you allow them, the agent commits again with the same token. A
  refusal writes nothing.
- Unsaved editor text of a file that the hub does not know yet stops the commit of that file too.

After a commit, the files are reported as the agent's edit (the same record that a report of edited files makes), so the Work
cockpit shows them.

The same ops are open to you from a terminal: `drgnx change edit|patch|replace|rename|imports|signature|move --session KEY FILE` and
`drgnx tx check|commit|discard|rebase|status --session KEY` (`--path FILE`, more than once, for `check` and `discard`;
the methods `change/edit`, `change/patch`,
`change/replace`, `change/rename`, `change/imports`, `change/signature`,
`change/move`, `tx/check`,
`tx/commit`, `tx/discard`, `tx/rebase`, `tx/status`, user class).

### The format and rules commands

`tx check` runs two commands that you set, each for each changed file, with the file's text on stdin and its path as the
argument: `workbench.format-command` (its output must equal the text, or the differing line is a problem) and
`workbench.file-rules-command` (a non-zero exit puts each line of its stderr into the verdict). A command that fails is
in the verdict; it is never skipped without a word. A repository never sets these commands (a project file cannot choose
what the hub runs).

### An overlay stays

An overlay has no time limit. It ends with `tx commit` or `tx discard`. When the agent's session ends, the overlay
stays with its texts.

## Your shell and git

Before a git command of yours (stage, commit, push, and the like), drgnx reads the variables of your login shell in
the repository's folder (a tool that only that folder has, as with `mise`, is there too), so
that your hooks and filters find the programs they need, with your agent socket (`SSH_AUTH_SOCK`) and your
`GIT_CONFIG_COUNT` variables. When it cannot read them, git runs without them, and a failed command says so. A commit
(`tx commit` with a message, or the editor's) is stricter. When your shell does not start or does not answer in time,
the commit is refused before anything is written. When your shell ends without giving its variables (`tcsh`, or a
startup file that runs another shell), it cannot be asked: the commit is made with drgnx's own variables, and the answer
says so. A program that a startup file leaves running
is ended after the read; a program that detaches itself, as `ssh-agent` does, stays.
