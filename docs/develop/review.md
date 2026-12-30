# The review of an agent's changes, and undo

For users: [Review and undo an agent's work](../guide/review.md). First the hub's part, then "In the editor".

The hub keeps a list of operations for each checkout: what each call of an agent, each save and each change from
outside did to the files. The review tab, the undo card and the line of a turn read it. Every call below is the user's
alone. Types are in `runstav::methods::review`; `drgnx methods --markdown` prints them.

## The rules

- The hub calculates each changed place ("part"). A caller names a part by its lines in the file now, with the hash of
  the text that it saw. A file with another text is refused, and nothing is written to it.
- A part with a writer that was not chosen is **mixed**: an undo of it names the operations that the question showed
  (`also`). Another one is refused with `new-writer`.
- Before an undo or a take-back writes a file, the file as it was is kept in the states and pinned. If that copy cannot
  be made, nothing is written. "Kept texts" lists each undo, and each take-back that wrote over lines changed since.
- A text with a password or a key is not kept. A write that would take text that is not surely the chosen agent's
  (a mixed or `during` part, or lines changed since the undo) is then refused with `secret-text`. An undo of the
  agent's own lines is done, but the lines that it replaces are not stored in `operations.db`, so it cannot be taken
  back: `ReviewPart.no_take_back` says so before the click, and the take-back is refused with `not-kept`. The stored
  states still hold the files as they were at each step.
- An undo closes a part only when it takes all of its lines. Else the part stays open; in another agent's review it
  is mixed.
- A take-back writes every place of the undo again, also after lines were added elsewhere in the file. If a later
  operation changed the lines that the undo wrote, `ask` names it first.
- A private file gives no text. A file has no undo when the stored states hold no copy of it. A take-back does not
  write a file that is private at that time (`private`).
- A file that the agent changed and that another writer deleted later has no undo (`deleted-later`, with the writer;
  `outside`: no record says who). Its row has no open part, so it shows only with `all`.
- `later` of `review/file` and of a card's file is the first line that somebody changed after the chosen changes,
  away from each chosen part. An undo leaves it.
- `no-state` comes only from a step before which the hub could not read the project in time.
- `review/undo` and `review/keep` name the parts of the whole session, as the review shows them. `undo/start` names
  the parts of its `choice`, as the card of that choice shows them: a later change of the same session is then another
  writer.

## Calls

| Method | What it does |
|---|---|
| `review/files {session, all?}` | the rows of the review, with the numbers of files not reviewed and of files that "Keep all" keeps |
| `review/file {session, path}` | the parts of one file, with the hash of its text |
| `review/keep {session, items}` | mark parts as agreed |
| `review/unkeep {keep}` | take a Keep back |
| `review/undo {session, path, hash, parts, also, name?, with?}` | undo parts of a file; answers the undo's operation |
| `review/take-back {operation, also?}` | take an undo back; `ask` names later operations first. It takes the whole operation back, not one part of it |
| `review/kept-texts {path?}`, `review/kept-text {id}` | the texts that undos displaced |
| `undo/card {session, choice}` | what an undo of a step, a turn or a session would do |
| `undo/start {session, choice, files, also?}` | start it |
| `undo/stop`, `undo/continue`, `undo/state {operation}` | the running undo |
| `undo/runs`, `undo/seen {operation}` | the results that the user has not seen |
| `undo/turns {session}` | the line of each turn: its first entry, its time, and what the line shows |
| `undo/told {session}`, `undo/untell {session, entries}` | the line "Tell Claude what you undid" and its cross |

A step is named by the conversation entry where its call begins (the id of its block); a turn by its number
(`AgentRow.turn`).

## The running undo

One record, owned by the hub, with one writer: `running {done, of}`, `stopped {done, of, why: you | crash | disk}`,
`done {done, of}`. A hub that starts again turns `running` into `stopped {crash}`. It does not continue alone.

A take-back of a running undo is a run of its own, with `takes_back`: it asks what it has to ask, then writes file
after file, and can stop and go on as an undo does. `review/take-back` answers its operation. When it wrote a file,
the undo that it took back counts no more. A take-back of one change of the review is done at once.

An answer about a run also has its `choice` and its `files` in the order of the run, both from the run's own record.
A file that is private at the moment of the read has `private`: a screen shows its name and "private file".

## The operation list

It is the numbered store `operations` (`<state>/hub/operations/operations.db`), opened at the hub's start as each
other store is; its one writer is `laekr::ops`. An
operation is a call, a change from outside between two calls, a Keep, an undo, a take-back or a running undo. The
states of the folder are trees of the checkout's shadow repository, with every conversion of git off. The sessions tell
it of each call that may write (`einherjar::history::Operations`), before the call runs and after it ends.

The proof of a changed path: `reported` (the agent's report gives exactly the text after), `only-step` (no other
session's call ran at that time), `during` (calls overlapped), `no-state` (no tree from before).

A rename is a path that went and a path that came in one operation, with the same bytes or half of the lines.

Before an undo or a take-back writes a file, `intent` has what it is about to write. The entry of the list goes in the
same transaction that drops the row. A hub that ended between the two finds the row at its start, and before it reads the
checkout: a file that has the bytes of the row gets its entry, so it has its take-back. No write is made while the list
does not have the bytes that are on the disk (`step-runs` while a call is open).

## What a step did not do

The editor's journals say what was saved (`Saving` records), and the hub notes each commit of an overlay and each
`git/discard`. A change in a step that one of these, or an undo, can have made:

- the file has exactly the bytes that the other wrote, and the call did not name the file: it is the other's operation
  (`save`), and no part of the agent's review;
- else it is `during`: the part is mixed and names the other.

The report of an edit tool that gives the whole change wins: that change is the agent's. A change between two calls
with the bytes of a save is the save's; any other one is from outside.

So a file that the call did not name, and that has exactly the bytes that the user saved, leaves the agent's review:
it is not undone with the agent's work, also when the agent changed it earlier in that step.

Some writes do not say which bytes they wrote: `git/checkout`, `git/stash`, `git/remote`, a replace in files, what a
runner wrote back, and a record mirror. A file that one of them reached during a step, and that the call did not name,
is `during`. A new door that writes into a checkout must do one of the two (`Ops::hub_wrote`, `Slot::writing`). The
editor has no operation on the file tree yet. A step that was open when the hub ended is not recorded: its changes
are from outside.

## A write with no record

The hub records a call when the agent asks for permission first, or when its adapter runs `_drgnx/before_tool`. The
lock of a session that drgnx starts keeps the agent in a mode that asks: a switch to accept edits, bypass or full
access is refused, and one that the agent reports ends the session. A write still has no record in these cases:

- A command that runs on after its call ended (a background command, or a server that a command started).
- Claude Code, after the user answered "always" for an edit: the adapter gives Claude Code its `acceptEdits` mode for
  the session and does not report it (`claude-agent-acp` 0.93.0), so later edits do not ask. The matrix does not see
  them either.
- Codex and Kimi Code, after the user approved a call "for the session": the agent does not ask again. Kimi Code puts
  that approval above the hub's ask rules. Codex's managed hook runs the `before-tool` hooks and records nothing.
- Antigravity CLI and DeepSeek Harness: their locks are not proven, so nothing shows that each write asks.
- An agent in a terminal that drgnx did not start, and any other program.

Kimi Code approves `Write` and `Edit` in a git work tree by itself, so its config always has an ask rule for both.

The hub still sees that such a file changed: the next state of the folder differs from the last one, and it writes an
`outside` operation. `ReviewFiles.unnamed` counts these files for a session: those between its first and its last
recorded call, and those first seen after the last one, without the files that are in its review. The review says "N
more files changed in this time, and drgnx does not know by whom". Limits: a change while a recorded call is open is
that call's; files that git ignores are in no state; a session with no recorded call has no time to count in, and its
review says that drgnx has no record.

## Permissions and links

A change of a file's permission bits is a part of its own (`ReviewPart.mode`, `now` = `{u32::MAX, u32::MAX}`). A link
is one part; an undo makes the link anew and never writes through it.

The states have no age limit.

## Events

The bus store `edits` carries `Delta::Edits {sessions, operations}`: read the calls above again. The rows of the Agents
panel carry `review`, the number of files of a session with a change not reviewed.

## In the editor

`app/src/review/`:

| File | What it holds |
|---|---|
| `mod.rs` | `Reviews`: the open tabs by their number, the notices of undos, and `sync_reviews`, which makes what shows |
| `feed.rs` | `Feed`: the one copy of the hub's answers, for all windows. Pure: questions and answers go in and out of it |
| `tab.rs`, `card.rs` | Pure: what a review and a card show, their questions, and the parameters of each call |
| `rows.rs`, `text.rs` | Pure: the groups, marks and reasons of the files; the lines of a file |
| `page.rs` | The layout, one for both |
| `act.rs` | The commands and the keys |
| `pointed.rs` | What the menu of a change or of a file is about: the buttons that show for it (`app/src/menus` is the menu) |
| `made.rs` | The hub's answers of a picture |

What a conversation says of the changes is in `app/src/agents/chat/undo.rs`: the line of a turn, what the menu of a step can
do, the line of the changed files, and "Tell Claude what you undid".

**The tabs.** `review` (its key is the session) and `undo` (its key is `step:N:SESSION`, `turn:N:SESSION` or
`session:0:SESSION`) are page kinds with `keyed`: each key has a tab of its own.

**The editor calculates no change.** It shows the parts that the hub gives. A call names a file by the hash and the lines
that showed, and the later operations by the numbers that the question named. The hub refuses another text, and the page says
"This file changed just now".

**No act is about something that the user did not see.** Each change of what a tab shows gets a number
(`Reviews::revision`). A frame that is on the screen says which number it had (`Win::review_seen`). A key or a click from
before the newest number does nothing, and a held key keeps and undoes nothing. `undo.stop` always works.

**What cannot be taken back.** A part with `no_take_back` says it at its heading, its "Undo…" asks, and its file is not
selected in the card. Its row in the review says "cannot be taken back" (`ReviewRow.no_take_back`).

**The card** remembers the hash and the lines of each file as they were when it opened. A file with other ones goes to
"Changed after you opened this card" and is not selected. It finds its undo again by itself: one of its choice that runs,
that stopped, or whose end the user did not see. A tab that closes stops nothing.

**Who has which state.** The hub has what is kept, undone, running and told. A tab has what is selected, which groups
are open, whether the reviewed changes show, where its text stands, and the question that is open. A review keeps all but the
question for the next start (`skra::places::Review`); a card keeps nothing, because it finds its undo at the hub.

**Events.** The task `app:review-follow` follows the store `edits`. What no tab shows is not asked for again until it
shows. There is no timer.

**A notice** comes for an undo that stopped or refused files while no window shows its card. It goes in all windows when a
card shows the undo or the user closes it, and `undo/seen` tells the hub.

**Private files.** The editor does not ask for the text of a row of the kind `private`. A file of an undo that is private
with no name is "private file" at its place in the order. The error of an answer with an unknown shape is not shown or
logged, as it can have a part of a text in it.

Both pages are `user_only`, so no agent and no extension reads or presses them.

**The scenes** are in `app/src/scene/review.rs`, each in the three themes: `review-…` for the review and
`review-card…` for the card, with `-half` (620 px) and `-narrow` (420 px). Those of a conversation are `agents-turns`,
`-stepmenu`, `-undomenu`, `-undostates`, `-tell` and `-told`. The tests with the hub's wire are in `app/tests/review.rs`.
