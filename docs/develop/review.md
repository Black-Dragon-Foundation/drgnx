# The review of an agent's changes, and undo: the hub's part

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

## Events

The bus store `edits` carries `Delta::Edits {sessions, operations}`: read the calls above again. The rows of the Agents
panel carry `review`, the number of files of a session with a change not reviewed.
