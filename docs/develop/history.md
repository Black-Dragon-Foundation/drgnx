# The history of files

The undo of a file goes on after a save, a close and a restart. This page says what is kept, where, and who writes it.

## Where the changes are

- A change that no save wrote is in the journal of the document ([streams.md](streams.md)).
- A saved change stays in the journal until the hub has it. Then the journal drops the segment. Before it does, the
  history owner (`skra::history::History`) puts the changes of the segment into a pack in
  `<state>/text-history/files/<doc>/`.
- A segment goes only after the pack is on the disk. A crash between the two gives each change one time: a reader joins
  the packs and the journal and takes each change once.
- The owner reads the save points of the segments that stay too: when you type during a save, the save of a change is in
  a later segment than the change.

## The owner

One thread of one process writes the folder. It takes a lock (`text-history/lock`). A second program keeps nothing, and
it removes no segment. The folder has mode 0700 and the files have mode 0600.

`app.history()` is the handle. It can:

- `forget_file`, `forget_project`: remove the history of a file or of a folder;
- `find_text`: the files whose packs, journals or parts that were set aside have a text, and the damaged journals;
- `forget_text`, `forget_text_in`: mask a text in each pack, or in the packs of some files;
- `caught_up`: what the journals gave so far is on the disk;
- `renamed`: the history goes with a file that has a new name;
- `pause`: keep nothing for a time, and leave a gap;
- `files`, `read`: the files that have a history, and the changes of one.

`skjal::history::Timeline` gives the saved changes of a file as a list, the text before each change, and the edit that
goes back to it.

## Agents, commits and tests

The editor does not know who wrote through the hub, which commit has a change, or when tests passed. `history/marks`
(the user only; no agent gets it) answers for one file of a worktree:

- the writes of agents, with the session, the step and the first event. The editor's change with the same event is the
  same change, so a view shows one row;
- the commits of `HEAD` that changed the file;
- the test reports from that worktree (the report keeps the folder), with a mark when no run of the hub is behind one.

## The deletion of a text in the hub

`history/forget-text` (the user only) looks for a text in what the hub took of the files, and removes it with `delete`:
the streams, their forks and snapshots, and the refused records of the journals ([streams.md](streams.md)). The journals
are read first. Without `delete` it also names the commits (the newest 200 of a file) and the agents' sessions whose
snapshots have the text: these cannot be cleaned. The text is a `hulda::Secret`, and no command line of git gets it.

- `live`: the file has the text now. The hub keeps that part, or the next write of an agent would put another text into
  the file. Remove it from the file first.
- `clean: false`: a reader still had the old pages of the database. Call again.
- `writer` and `from_seq` in place of a text: what one run of the editor typed from an event on. "Lose my text" uses it
  (below).

## Delete a text

The page `Delete a text` (`app/src/forget.rs`; the user's guide: [history.md](../guide/history.md)) is the one way to delete a
text everywhere. A window has one, in a tab. `Stores::look` finds the places on a thread of its own, then the hub is asked. The
delete runs in this order, so that no place gives the text back to one that was cleaned before:

1. The pieces of the Clipboard, the last kill and paste, and the clipboard of the desktop when drgnx put the text there.
2. The journal of each file gives its saved changes to the history (`skjal::hand_over_in`, `hand_over_closed`). The journal of a
   file with a text that is not saved starts again with that text, and its older segments go.
3. The packs (`History::forget_text_in`). The text is masked with the sign of a secret. It is found also when it was typed
   key by key: the search goes through the text before and after each change, and not only through the changes.
4. The undo steps in memory (`Document::forget_undo`): a step that has the text, and all steps before it.
5. Damaged journals, kept texts and the copies of the safe write, when the user selected them.
6. The records of the hub.

Then the page looks at all places again: its rows are never from the memory of what was deleted. What it cannot clean, it
names. The text is a `hulda::Secret`. It is in no message and in no log.

**"Lose my text"** for a file whose text has a secret inside goes the same way without the page (`App::choose_text`): the
history takes the saved changes, the journal forgets everything (the parts that were set aside too), and the hub deletes what
it took from the first event that no save has. The hub took a private file's typing too when it judged the file before the
file was private, so it is asked for each lost text. With no hub, the request waits in memory for the next connection.

## What is not kept

- A private, denied or ignored file has no history. The history of a file that becomes private goes.
- A secret inside a text (`stig::secret::content`) is masked, also when you typed it key by key over many saves. An undo
  stops there.
- A change above 1 MiB is named and not kept.
- What was typed during a pause, saved while a file kept no history, or deleted by a command. The journal can give such
  records again, so the owner writes what to leave out in `text-history/cuts`: a time, a file or folder, and why. A
  reader and each new pack leave it out.

A part that is not kept is a gap. An undo stops at a gap and says why. The older texts are not made from a chain that
has a hole.

The folder is in the state folder of drgnx, which the sandbox closes: no agent and no job in the sandbox reads it or
writes it.

## Undo

`Document::restore_text` reads the history of the file and puts the older steps below the steps of the journal
(`History::older`). They are read in one pass from the oldest. The pass stops the undo at:

- a gap (a pause, a secret, a change that was too large, a text that another program wrote while the file was closed);
- a change of the branch of git: the older steps are kept aside, and a checkout of that branch brings them back;
- the limit of the history.

## Limits

| Setting | Start | What goes first |
|---|---|---|
| `history.days` | 90 | changes older than this |
| `history.limit-mib` | 256 | the oldest packs; one file takes a quarter at most |
| `history.keep` | on | off: nothing new is kept |
| `history.leave-out` | empty | files and folders (full paths) that keep nothing new |

The file `gone` of a folder says why its oldest changes are gone: their age or the size limit. The words of the undo say
which of the two.

A pack is one zstd stream (level 3). The limit of a pack (256 KB) counts the changes before compression; the limits of
the disk count the files.

## Crashes

Each file of the folder is replaced whole (a temporary file and a rename). The next start removes what a crash left of a
write.

| A crash | What the next run has |
|---|---|
| while a pack is written | the old pack; the segments are still there |
| after the pack, before the segments go | both; a reader takes each change once |
| after the name of a folder, before its first pack | the folder; the next pack goes into it |
| while segments go | the pack has all of them |
| during a pause | the pause ends at the start |

## Cost

The history is never read on the UI thread: the thread that reads a file reads its history too, before the document
shows. The test `measure_the_open_of_a_file_with_a_long_history` prints the time for 20,000 changes.
