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

The views read a file's history as a [timeline](#the-timeline).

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

It also looks at what an undo of an agent's work keeps: the lines that the undo replaced (`operations.db`) and the kept
copies of the files (`refs/drgnx/kept` and the trees before an undo). `copies` names those files. With `delete` and
`copies: true` the lines leave the row, the row keeps no text, so there is no take-back for it, and each kept ref that
holds the text goes, with its object when nothing else holds it.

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
5. Damaged journals, kept texts, the copies of the safe write and messages to agents that are not sent (their draft
   journals), when the user selected them. The field of such a message closes before its journal is forgotten.
6. The records and the copies of the hub.

The page does not look in the conversations with agents, and its last sentence says so.

Then the page looks at all places again: its rows are never from the memory of what was deleted. What it cannot clean, it
names. The text is a `hulda::Secret`. It is in no message and in no log.

**"Lose my text"** for a file whose text has a secret inside goes the same way without the page (`App::choose_text`): the
history takes the saved changes, the journal forgets everything (the parts that were set aside too), and the hub deletes what
it took from the first event that no save has. The hub took a private file's typing too when it judged the file before the
file was private, so it is asked for each lost text. With no hub, the request waits in memory for the next connection.

## What is not kept

- A private, denied or ignored file has no history. The history of a file that becomes private goes, with the
  older histories that a rename set aside under its name. The History of a project asks `files/private` for its files and
  leaves out those that are not normal; with no answer of the hub they stay, as in the History of one file.
- A secret inside a text (the patterns of `stig::secret`) is masked, also when you typed it key by key over many saves,
  or removed it letter by letter. Only its characters are masked. An undo stops at a step that has one.
- Each character that a change puts in or takes out is followed at its place, across saves and packs. After each change,
  the text round it is judged, over line ends, and also the text that was taken out there. A text that is put in or
  taken out is judged by itself too. What goes on from a masked character without a blank is masked too, and in a key
  block each next line of 16 or more letters. In what was taken out, what stands before it without a blank is too.
- The work is bounded. Above 500,000 characters that are followed, only those near a masked one in the text, a start of
  a secret or the last change stay. The walk back over the packs ends at 512 changes or 8 MiB of them. A change above 1 MiB is not
  followed.
- When a saved text holds a secret, a start of one (`AKIA`, `-----BEGIN `) near a new change is enough.
- A change that is not kept (a gap) ends what is followed. After a gap for a secret, what is typed without a blank where
  the masked text ended is masked too.
- A new pack is judged with the packs before it, up to 512 changes and whole packs, and each older pack that changes is
  written again. A damaged pack is not written again.
- Each reader masks what it reads, so also the records that are still in the journal and the packs that an older drgnx
  wrote give no such secret.
- The owner masks those older packs one time, at its first start (`history/old.rs`): a file's folder at a time, after
  each job that waits, so nothing waits for the pass. A pack is replaced whole and only when it changes, so a stop at any
  point loses nothing, and the next start goes through the folders again. When every pack was read and written, the
  folder's lock file says `masked`, and no later start reads them for this. A damaged pack stays as it is, and a notice
  of the editor names it (`History::masked_old`): it can still hold a secret.
- Known limits: a secret of which a part is more than 512 characters from the change, or more than 512 changes or 8 MiB
  back in the packs; letters typed by hand after a gap; the last short line of a key block typed by hand; the first three
  letters of a key that were typed before more than 500,000 other characters changed elsewhere.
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

## The timeline

`skjal::history::Timeline` is the history of one file as a list, for the views. `Timeline::read` takes the packs and the
journal, off the UI thread, at each call. A place in the list is a number: the text with the first `n` changes. The text of
now has all of them, so an older text is made from the open text by taking the changes back (`state`). `settle` does this
one time over the whole list: a change that does not fit the text after it is a gap, and before a gap no text is known. It also
gives each change its line in the text of now, which is the line that the views say.
`rows` gives the list as a person reads it: one run of typing at one place is one row, and an undo is no row of its own.

### A part of the text

`Timeline::scope` follows a part of the text of now back through the changes:

| The change | The part before it |
|---|---|
| all of it is inside | without it |
| text came in directly before the start or after the end | not touched |
| it goes over an edge | only its side inside |
| text went exactly at an edge | the text is in the part again |
| one change replaced many lines | only the lines that differ count |

`state_in` gives the text of now with only this part as it was.

### The picture

`Picture` is two texts in one: the lines that both have, those that go and those that come. A view draws it with
`Documents::show_picture` (`mynd`). `Picture::edits` makes the one text the other, or takes only some of its lines.
`moved_along` puts a change of the text of now into a result that was made before it. It gives nothing when both changed one
place; then the user looks again. Before a gap no text is known, and `Picture::only` has what the change took out and what it
put in. The title is then `the change of 14:05`, not the text of a time.

### Take out

`Timeline::take_out` takes one change out and keeps the later ones. It plays the later changes again from the text right after
the change, and the places of the change move along. Changes that were undone go first, together with their undo. A place
that a later change touched is a question: it is written only with the user's answer. Of what another program wrote, only the
texts are known, so whole lines are judged there and the user is told so.

## The views

`app/src/history/` has the views. A view stands in the tab of its file, in the place of the text, or it is the page of the
project (kind `history`).

- `view.rs` has the state of each view (`Pasts`, by tab). What a view asks is one value, `Want`. Each frame compares it with
  what was asked last, and one job runs at a time. The old picture stays until the new one is here.
- `job.rs` runs on a thread of its own: it reads the timeline, makes the rows and the picture. A part of the answer before
  that was made for the same question is taken as it is.
- `source.rs` says where the job reads: the history that the editor keeps, or a made-up one for a picture.
- `act.rs` has the commands and the keys. An older text goes in with `Documents::change_text`, which refuses when the text is
  not the version that the picture was made for.
- `page.rs` draws. From 720 px on the list stands beside the text; below that a strip stands over it.
- `words.rs` has what the view says. Nothing in it reads a clock.

When the text of the file changes, the job makes the picture again. When the change is at another place, the result moves along.
At the same place the view says `The text changed here. Look again.`, and the next `Enter` only accepts that.

The commits, the tests and the names of agents come from the hub (`history/marks`, `agents/list`). With no hub the list has the
changes only and says so. The hub gives the names file by file. So the page of a project asks with one file for each agent that
has no name yet (`Done::nameless`), and all views use the names that came (`Pasts::names`): a writer has one name everywhere.

**The scenes** (`drgnx scene`, `app/src/scene/history.rs`) make the steps by hand (`App::hold_past`) and give the view real keys.
The end of a name is the theme. `history-back-` and `-out-` are the approved pictures of Go back and Take out, `-tile-` the narrow
tile, `-more-` its other rows. `-compare-`, `-selection-`, `-search-`, `-nohit-`, `-empty-` and `-asks-` (the question before a
delete) say it by their name. `-gap-` is a change from before a pause, `-gone-` a list whose oldest changes are gone, with tests
that failed. `-project-` is the page of the project and `-deleted-` a deleted file in it. `-again-` is a text that changed
meanwhile, `-secret-` one with a secret that was not kept, and `-undone-` an undone change that cannot be taken out.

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
