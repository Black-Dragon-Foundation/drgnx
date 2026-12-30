# Review and undo an agent's work

An agent changes files in your folder. The review shows each change, and you say of each one that you keep it or that you
want the old text back. Nothing here changes a file before you see what changes.

## Where you see it

- **In the list of agents** the row says how many files you did not review yet.
- **In a conversation** a line over the message field says how many files changed. "Review" opens the review.
- **Each turn** has a line with its time, and "Undo…" at its end.
- **A step** that changed a file has a [menu](menus.md): click it with the secondary button.

## The review

"Review the agent's changes" (`agent.review`) opens a tab. Each agent has a tab of its own, so two reviews can stand side by
side. The files stand at the left:

| Group | What is in it |
|---|---|
| Look at these first | Files in which something is not certain, or in which the same lines were changed again later |
| Not reviewed | The other files with a change that you did not look at |
| Reviewed | Files of which you kept or undid all changes |
| Private files | Only the name shows. drgnx does not show their text, and does not undo their changes |

At the right are the changes of the selected file. In a narrow pane you see the files first; `Enter` shows the text, and `Esc`
goes back.

| What you want | Button | Key |
|---|---|---|
| Agree with one change | Keep | `Enter`, while the text has the keys |
| The old text of one change | Undo | `Delete`, while the text has the keys |
| The next change, the one before | | `Down`, `Up` |
| Agree with the whole file | Keep file | |
| The old text of the whole file | Undo file | |
| Agree with all files that need no look first | Keep N files | `Ctrl Enter` |
| The old text of everything | Undo all… | |

A Keep does not change the file: it is your mark, and "Not reviewed" at the change takes it away. An undo writes the old text at
that change only. The other changes of the file stay, yours too. "Take back" puts the agent's text in again: that of the whole
undo, also of the other files that went with it.

The menu of a change, or of a file in the list, has the same acts: click it with the secondary button, or press `Shift F10`.

After a restart the review shows the same file at the same place.

**It asks first** when an undo takes a text that is not only the agent's:

- You or another agent changed the same lines later. You see three texts: from before the agent, from the agent, and the one
  in the file now. "Undo both…" says whose text goes.
- Two agents worked at the same time, so the change may be the other one's. Or you saved the file, or another program changed
  it, while the agent worked.
- The text that goes looks like a password or key. drgnx does not keep such a text, so you cannot take this undo back. The
  change says "cannot be taken back" before you press "Undo…".

The question starts on "Cancel". Another text that goes is kept in Kept texts.

When the file changes while you look at it, your click or key changes nothing, and you see the new text.

While a step of an agent runs, drgnx records no change in the folder until the step ends. A file that has newer text in
that time, for example your save, says "a step runs": the review shows no parts of it, and no undo and no take-back
writes it. Both work when the step ends. The other files are not held.

Also in the list:

- "You deleted this file later": the review shows the file only with "All", and no undo brings it back. History does.
- "N more files changed in this time, and drgnx does not know by whom": these files changed while the agent worked,
  and no step of it names them. drgnx has no record of a command that goes on to run after its step ended, of an agent
  that you started in your own terminal, or of your other programs. drgnx does not see such changes in files that git
  ignores.

Over a change, "You changed this file later" says that you changed other lines of the file. An undo leaves them.

## The undo of a step, a turn or all work

"Undo…" at a turn, the menu of a step, "Undo its work…" in the menu of an agent, or "Undo all…" in the review opens a card.
"Undo the last work of the agent…" (`agent.undo`) and "Undo all work of the agent…" (`review.undo-all`) are in the palette.

The card has the files that change, each with a box. A file that needs a look first is not selected. A file that cannot
be undone says why: a private file, a file on another branch, a file with a password in it, no old text. Select a file to see
which lines go and which come back.

drgnx keeps no copy of a file that has a password or a key in it, also when its name is an ordinary one. It can undo the
lines that an agent added to such a file, but it cannot bring back an older text of it.

- **Undo N files** (`Ctrl Enter`) starts it. There is no second question: the card is the question.
- **Stop** ends it after the file that it writes now. "Continue" goes on. It does not go on alone, also not after a restart.
- **Take the undo back** puts the agent's text in again, file after file ("Putting back 2 of 5 files"). A file with "cannot be taken back" is not selected, and the line over
  the buttons says it when you select it: the text that goes looks like a password or key, and drgnx keeps no copy of it.
- A file that changed after you opened the card is not selected any more. Look at it, and select it again.
- A file that is open in another program, or that cannot be written, stays as it is. The others are done, and "Try again" is
  for those that are left.

You can close the card while it runs. When some files were not undone, or it stopped, and no window shows the card, a notice
says so and "Show it" opens the card.

drgnx cannot see what the commands of an agent changed in secret files, in files that git ignores, in other repositories, and
outside the folder. When the agent ran commands, the card says so.

## The agent hears of it

After an undo, your next message tells the agent which files got their old text. The line "Tell Claude what you undid" is over
your message. Click it to see what the agent gets. Its cross leaves it out of this message. The agent never gets the name of a
private file.

## With the hub away

You see the changes as they were at the last connection, and no button changes anything. "Start the hub" connects again.
