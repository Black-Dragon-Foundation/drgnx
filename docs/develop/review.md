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
- Before an undo writes a file, the whole text as it was goes into "Kept texts". If that copy cannot be made, nothing
  is written.
- A private file gives no text. A file has no undo when the stored states hold no copy of it.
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
| `review/take-back {operation, also?}` | take an undo back; `ask` names later operations first |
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

An answer about a run also has its `choice` and its `files` in the order of the run, both from the run's own record.
A file that is private at the moment of the read has `private`: a screen shows its name and "private file".

## The operation list

It is the numbered store `operations` (`<state>/hub/operations/operations.db`); its one writer is `laekr::ops`. An
operation is a call, a change from outside between two calls, a Keep, an undo, a take-back or a running undo. The
states of the folder are trees of the checkout's shadow repository, with every conversion of git off. The sessions tell
it of each call that may write (`einherjar::history::Operations`), before the call runs and after it ends.

The proof of a changed path: `reported` (the agent's report gives exactly the text after), `only-step` (no other
session's call ran at that time), `during` (calls overlapped), `no-state` (no tree from before).

A rename is a path that went and a path that came in one operation, with the same bytes or half of the lines.

Not in this version: saves and writes of the hub are not operations of their own (they show as changes from outside);
a change of permissions alone is no part; the states have no age limit. After an undo of one step or one turn, a place
of the session's review that holds more than the undone lines is closed as a whole.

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
| `made.rs` | The hub's answers of a picture |

What a conversation says of the changes is in `app/src/agents/chat/undo.rs`: the line of a turn, the menu of a step, the
line of the changed files, and "Tell Claude what you undid".

**The tabs.** `review` (its key is the session) and `undo` (its key is `step:N:SESSION`, `turn:N:SESSION` or
`session:0:SESSION`) are page kinds with `keyed`: each key has a tab of its own.

**The editor calculates no change.** It shows the parts that the hub gives. A call names a file by the hash and the lines
that showed, and the later operations by the numbers that the question named. The hub refuses another text, and the page says
"This file changed just now".

**No act is about something that the user did not see.** Each change of what a tab shows gets a number
(`Reviews::revision`). A frame that is on the screen says which number it had (`Win::review_seen`). A key or a click from
before the newest number does nothing, and a held key keeps and undoes nothing. `undo.stop` always works.

**The card** remembers the hash and the lines of each file as they were when it opened. A file with other ones goes to
"Changed after you opened this card" and is not selected. It finds its undo again by itself: one of its choice that runs,
that stopped, or whose end the user did not see. A tab that closes stops nothing.

**Who has which state.** The hub has what is kept, undone, running and told. A tab has what is selected, which groups
are open, whether the reviewed changes show, and the question that is open. A review keeps the first three for the next
start (`skra::places::Review`); a card keeps nothing, because it finds its undo at the hub.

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
