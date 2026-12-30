# The review of an agent's changes, and undo: the hub's part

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

It is the numbered store `operations` (`<state>/hub/operations/operations.db`), opened at the hub's start as each
other store is; its one writer is `laekr::ops`. An
operation is a call, a change from outside between two calls, a Keep, an undo, a take-back or a running undo. The
states of the folder are trees of the checkout's shadow repository, with every conversion of git off. The sessions tell
it of each call that may write (`einherjar::history::Operations`), before the call runs and after it ends.

The proof of a changed path: `reported` (the agent's report gives exactly the text after), `only-step` (no other
session's call ran at that time), `during` (calls overlapped), `no-state` (no tree from before).

A rename is a path that went and a path that came in one operation, with the same bytes or half of the lines.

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

## Permissions and links

A change of a file's permission bits is a part of its own (`ReviewPart.mode`, `now` = `{u32::MAX, u32::MAX}`). A link
is one part; an undo makes the link anew and never writes through it.

The states have no age limit.

## Events

The bus store `edits` carries `Delta::Edits {sessions, operations}`: read the calls above again. The rows of the Agents
panel carry `review`, the number of files of a session with a change not reviewed.
