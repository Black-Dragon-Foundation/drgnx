# The Agents panel and its list of agents

The Agents panel shows the agents of one project: the sessions that run, the sessions that ended, and the agents of other
programs that are connected to the hub. The first part of this page is the hub's: what it answers, what it keeps and who
writes it. The second part is the editor's. What the user sees is in [the guide](../guide/agents-panel.md).

## One owner

A row is **not kept**. `einherjar::agents_list` makes it when it is asked:

- from the session's cell when the hub holds one (the cell owns a live session's state);
- else from its row in `asession` (`runtime.db`), which a restart reads;
- from `stjorn::outside::Bound` for an agent of another program, and from the notes that the programs themselves write of
  the sessions they run (`einherjar::running`, read at each question). A connected agent whose process is a noted one, or
  runs below it, is that one row, with the id `WORD:SESSION`. With `agents.history` off no note is read. The hub watches
  the folders of the notes and the end of each noted process, and tells the store only when the sessions or what they do
  changed.

The bus store `agents` (a `straumr::Volatile`) only says which ids changed. Its writers are the session's cell (at its
publish, and at its end), `agents/forget`, `agents/conversation/delete` and the attach and detach of an outside agent.
There is no timer. A reader takes the store's cursor before it reads, so it misses no change.

## The wire

All of these are for the class `user` only.

| Method | What it does |
|---|---|
| `agents/rows {project?, ids?}` | `{instance, version, project?, rows, others, unwatched?}`. `unwatched`: a folder of a program could not be watched, so the sessions in terminals may not change by themselves. `project` is a folder. `others` counts, for each other project, the agents that need you |
| `agents/profiles {project?}` | the profiles, each with its `word` and `sign` and `installed`. No program is started. With `project`, a folder, also `folders`: that folder first, then the worktrees of its repository, each with its `branch`; the `last` of them, and the `default` profile, are those of the last agent that you started in the project |
| `agents/forget {session}` | an ended session's row leaves the list. Refused for a session that has not ended |
| `agents/conversation/list {project?, none?}` | the saved conversations, the newest first, at most 1000, with the total `count`. Each has the `name`, `number` and `sign` of its row, when it has one. `none` gives those with no stored row |
| `agents/ended {project?, query?, limit?, cursor?}` | the ended conversations of drgnx and of the other programs in one order, the newest first, in pages: `{conversations, count, by_program, next?, off?, unread}`. One that a program started (`claude -p`, an SDK) is in the list with `by_program` and not in `count`. One that runs in a terminal now has not ended. `unread` names a program whose files were not all understood, with its own command. For the user alone |
| `agents/conversation/delete {sessions \| project \| all, count}` | the one end of a conversation. When the number is not `count`, nothing is deleted and the error's data is `{kind: "count-changed", count}` |
| `agents/conversation/clean {apply?, count?}` | takes the text of private files out of the conversations saved before the hub did this ([hub.md](hub.md), "Saved conversations of agents"). Without `apply` nothing is written: `{files: [{session, name?, steps, private}], count, unreadable, applied: false}`. With `apply: true`, `count` must be the number that the answer without it gave, else the error's data is `{kind: "count-changed", count}`. Each file is written with a temporary file and a rename; no file is deleted, and a file that cannot be read is left as it is. Command: `drgnx transcripts clean [--apply --count N]` |

The event is `bus/change` of the store `agents`, delta `{kind: "agents", ids}`. An id that `agents/rows {ids}` does not
answer has left the list.

### A row

`id`, `name` ("Claude", "Claude 2"), `sign` (one or two letters), `number`, `project`, `folder`, `branch?`, `task?`,
`life`, `holds`, `turn`, `working`, `since`, `doing?`, `waiting_on?`, `files`, `requests`, `queue`, `parent?`, `title?`,
`program?`, `needs_you`. The `life` of another program's agent is `outside {at: terminal | background, now: works | waits
| ready | unknown}`. A program that an agent started (also one that typed into a terminal, and also on a connection that proved the hub's
key) gets no row that names its `program` and no row of a session that went on from a terminal; it reads nothing of
such a session (`agents/get`, `slice`, `talk/*`, the tool's input and output, `explain`, `compact-preview`, `grants`,
a huddle it is in), and `agents/conversation/list`, `agents/ended` and `agents/history/search|open` are closed to it,
whatever `agents.programs` says. Nor does it `follow` one. Its `subscribe` gets no `agent` and no `agent-step` event of
such a session, and its `agents-attention` does not count it. Who the subscriber is, is decided once when it
subscribes; that a session is saved is said at its start.

- `life.state`: `starting`, `live`, `changes {swap}`, `starts-again {attempt, of}`, `closed {why}`,
  `program-ended {code, last}`, `did-not-start {why}`, `ended {reason}`.
- `holds` is sorted: first what only the user can end. `hold`: `took-over`, `budget {limits}`, `failed {kind}`,
  `stopped`, `paused {by}`, `moves {why}`, `waits-for-job`; `pausing` says the running turn stops after its step.
- `limits` of the hold `budget`: `{card, scope, unit, limit, spent}` for each limit that is used up, as it is now.
  `unit` is the kind of the limit (`usd`, `usd-est`, `tokens`, `count`, `limit-share`). `budget/raise {card, seen,
  limit, resume}` raises only that one; `seen` is the row's `limit`. The list is empty until the card is made, and
  when the limit of something above the agent has no card of its own.
- `requests`: `{id, title, kind?, detail?, options: [{id, name, kind}]}`. `kind` of a request is the kind of its act, in
  the agent's word (`execute`, `edit`, …). `queue`: `{item, text}`.
- `doing` that names a secret file, or a file of the deny list, is replaced by "Reading a private file"; so is every
  `doing` when the deny list cannot be asked. A question shows its full text, also of a private file, so that the user
  knows what is allowed; it is not stored. All text goes through the redaction of secrets.
- `needs_you`: a question waits, or the budget is used up.

### Changes to other methods

- `agents/start` takes `request` and `message`. A second start with the same `request` answers the same session and
  sends `message` once, also after a restart of the hub. A `message` that no process of the session took is not lost: it
  waits in the row's `queue` with the hold `failed {kind: "not-sent"}`, also when the session has ended.
- `agents/resume` also takes a session that ended: it is the same session again, on its own conversation, and it is in the
  list again when it had left it. It keeps its number, or gets a free one when another agent has that now.
- `agents/send` takes `request`. A message whose request the session took already is not sent again. The queue keeps the
  last 64 request ids.
- `agents/stop` takes `turn`. It stops only that turn; when it does not run, it answers `false` and changes nothing.
- `agents/do` names a waiting message by `item`, not by its place.
- A message that is not sent to a conversation that is gone has one notice for each conversation. Its draft journal keeps
  it until the user copies it or closes the notice, also over a restart.
- `agents/permission` takes the request before it records "always", and records it only when the matrix, checked again
  after the answer, still allows. The second answer gets an error with data `{kind: "already-answered", by, what}`.

## A conversation

A view of an editor **holds** a session's conversation. The hub folds the session's entries into blocks: from the
running process, else from the saved file. The fold is kept while a view holds the session, so a page does not read the
whole file again (`SavedTalks`); each use looks whether the file is still the one that was read. The file is read line by
line, and the output of a step and the text of a thought are not kept: no block shows them. Nothing is kept for a session
that no view holds.

The session `claude:ID` or `codex:ID` is a past session of Claude Code or Codex, which `agents/history/search` lists (all of
them when `query` is empty). Its conversation is read from the program's own file, which is not changed, for the user
only. A step on a private file has no text there either. `agents/history/resume` goes on with a copy of it; when another
service would read it, the panel asks first (`agent.go-on-yes`).

| Method | What it does |
|---|---|
| `agents/talk/open {session, holder, last?}` | the view `holder` of this connection holds the session (and no other): `{source, epoch, seq, blocks, earlier, later, tail}`. `last` is 100 without one, at most 200. `source.from`: `live`, `stored`, `gone` (no conversation), `unreadable {why}` |
| `agents/talk/page {session, epoch, before \| after, limit?}` | the blocks before or after one. With an old epoch: the last blocks of the current one |
| `agents/talk/block {session, epoch, block}` | the inside of a block: `steps`, `diffs` (each side cut at 256 KiB), the whole `text`, or `output`, the tool call that `agents/tool-output` reads |
| `agents/talk/close {holder}` | the view holds nothing now. The end of the connection does the same for all its views |
| `agents/talk/focus {holder}` | the user's last key or click was in this view |

The event `agent-talk {session, epoch, seq, from?, blocks, tail?, reset}` goes to the connections with a view (a
connection gets events once it has sent `subscribe`), at most once in 50 ms for a session. The blocks from `from` on are
`blocks` now. `reset: true`: the change does not fit one event, or the epoch is new, so the view asks again. An event of an
old epoch is dropped.

`seq` in an answer is the number of the last event that the answer has in it (0 for a saved conversation). An event with
this number or a lower one is dropped, the next number is applied, and after a gap the view opens the conversation again.

- A block's `id` is the number of its first entry. It does not change within an epoch. The number of an entry never
  moves: a line of the file that cannot be read is a block `lost`.
- `epoch` is 0 for a saved conversation. A new process, a step back and a turn that was taken back give a new number.
- `kind`: `you`, `explored`, `text`, `finding`, `edit`, `step`, `answered`, `subagent`, `notice`, `cut` (you went
  back to an earlier step), `lost`. A `text` over 64 KiB is cut, with `more: true`. `explored`, `edit` and `step` have
  `secs` and the `status` of the (last) step; `explored` has the `names` of the last 3 files that were read. A step on
  a private file is a `step` with `private: true`, also when it is a read.
- What has no entry is the `tail`: the questions that wait, what the turn does now and the queue.
- A page and an event have at most 200 blocks and 1 MiB, and are cut at a whole block.

### An agent's call to the editor

`work op=ui_call` goes to one editor, and the session keeps it (`kall::Editors`). Only an editor with a view of the
session, or one that asked for its entries, counts. The first call takes the editor whose view had the user's last
focus, else the one that opened a view last. The answer holds `editor`, the id of it. When that editor closes its last
view of the session or its connection ends, a call that runs fails with `EditorGone`; it does not go to another
editor, because a command could run twice. The next call takes an editor again. A call that names a pane or a
subscription of the earlier editor is refused with `EditorGone` until the agent listed the panes (`ui.panes`).

## What a row keeps

`asession.meta` holds `label` (name, number, sign), `project`, `start_request`, `unlisted` and `deleting`. No column was
added. The label is made in the write that makes the row, so a number is not given twice: it is the lowest free number
among the listed rows of the project. A row from before labels gets one at the hub's start.

A row leaves the list by `agents/forget`, or `agents.ended-days` days after its end (at the hub's start). It is marked,
not deleted, because it names its conversation. A conversation ends only by `agents/conversation/delete`: the row is
marked `deleting`, then the transcript file goes, then the row. A crash between them goes on at the next start.

## Limits

- The numbers of a session's turns go on over a restart of the hub (its row keeps the last one).
- The memory of answered permission requests is per process.
- An outside agent has no steps and no holds: the hub knows its kind, project and folder, and for a noted session what
  it does and its title.
- The panel does not yet say when a folder of notes cannot be watched.
- A question has no reason text: the card says only that it is outside the agent's grant.
- `agents/send` and `agents/start` take text only: the hub cannot take an attachment, so the message field has no button for
  one.

## The editor's part

`app/src/agents/`:

| File | What it holds |
|---|---|
| `feed.rs` | `Feed`: the one copy of the rows, for all windows. Pure: questions and answers go in and out of it |
| `mod.rs` | `Team`: the state of the panel in all windows, the task that follows the bus, and the tasks that ask the hub |
| `rows.rs` | Pure: the state of a row, its words, dot, group, the rows of its menu (`app/src/menus` draws it), notes, and the words of a question |
| `view.rs` | `View`: what one window selected and opened, and the models that its documents draw |
| `list.rs`, `ask.rs` | The layout: the list, the strip, the drawer; the card and the dialogs |
| `start.rs` | `Starts`: the form of each window, the agents that can start, the start that runs for a project |
| `earlier.rs` | `Shelves`: the page of earlier conversations of each window: its search, its lines, go on and delete |
| `act.rs` | The commands, the keys and the clicks |
| `talks.rs` | Pure: the blocks of one conversation that a view holds, the pages it asks for, and the news of the hub |
| `words.rs`, `steps.rs` | Pure: the Markdown of a text as words with styles; a block as the lines that are drawn |
| `talk.rs` | The layout of a conversation: its head, its lines, the queue line and the message field |
| `chat.rs` | `Chats`: the open conversations by place, their scroll, their fields and what is opened in them |
| `chat/undo.rs` | What a conversation says of the changes of its agent ([review.md](review.md), "In the editor") |
| `pointed.rs` | What a menu is about in the panel and in a conversation, and its commands on that thing (`app/src/menus` is the menu) |
| `select.rs` | The text that is selected in a conversation: the pointer, the keys and the copy |
| `drafts.rs` | `Drafts`: the text of the message fields and the message that is on its way |

**The rows.** The UI thread is the one writer of `Feed`. The bus says which agents changed; one question at a time goes to
`agents/rows`, and what changes meanwhile goes together in the next one. An answer of an older version, of a question that
does not wait, or of a connection that ended changes nothing. After a new connection, a resync, or another life of the hub
all rows are read. A question that failed is asked again at the next event, not at once.

**The state of a window** has the window as its key, and in it the project: the selected agent and the open groups. When
the selected agent goes, the one at its place is selected.

**One state for all windows.** What the user did shows at once in all of them, before the hub says so: an answered question
(`Team::sent`) and a raised limit (`Team::raised`). When the hub refuses it, it is taken back and a notice says why. When
another one had answered first, the line says how, and there is no notice.

**An answer is for the question on the screen.** Each frame notes which question it drew (`Win::ask_drawn`), and when the
frame is on the screen that is the one the user saw (`Win::ask_seen`). An answer to another one, or from a key that repeats,
does nothing. `budget/raise` sends the limit that the question named as `seen`.

**A command is never cut without a sign.** The card draws it with the kit's `code_reader`: the layout counts the lines below
the view, and the line under it says the number.

**A conversation** has its place as its key: the panel of a window, or a tab. Two places with the same session have their own
scroll and their own opened blocks, and the same draft. The holder that the hub sees is `dock-OS:N` or `tab-ID:N`. Only the
blocks round the place where the user reads are held; a page is asked for when the view comes near an end of them, and
blocks far from the view go. The view keeps the line at its top edge where it is when text comes, at any end. At the end of
the conversation it follows the new text.

**The title of its tab** is what the agent does, else the agent's name. `App::name_talks` writes it from the row of the agent, so a
tab that is hidden has it too. The store never has it: after a restart the tab says "Conversation" until the agents are read.

**After a restart** a conversation is at the same line. The store has the number of the line at its top and the pixels over it
(`Stand::kept`), never a text: for the panel one for each agent in the list, for a tab its own. The hub counts the blocks again
when no view held the conversation, and the same conversation gives the same count, so the number holds without its epoch
(`Talk::resume`). The text of a tab can come before
its project is open, and the project lets go of what each place holds. So the place is known from the moment at which the list is
put there (`go_back_to_stand`), not from the next look at the list. The panel opens with its list. The store also names the drafts that have a text; they are read at the start,
and the notice of a draft without an agent comes then.

**The colour of an agent** comes from `agents::identity`: each known program starts at a colour of its own, and its number counts
up from there.

**A draft** is a document, one for each session, with the id of `agents-draft/SESSION`. So it has the undo, the cursors and
the journal of any other unsaved text, and two windows write in the same text. Its journal is in the folder `drafts` beside
the journals of files, so no list of unsaved files names it. When the agent's row goes, the draft is closed, its journal
ends and a notice offers its text.

**What the panel shows** is `View::side`: the list, the form or the earlier conversations. A conversation that is read is over
all three, and "back" goes to the one it came from.

**An agent is started once.** The request id is made from the project, the profile, the folder, the version of the draft and the
text, so the same form gives the same id, in any window and after a lost connection. One start runs for a project at a time.
The draft of a form is kept as `agents-draft/new/…`, one for each project. Its text goes at the hub's yes.

**The conversation that opens by itself** (`Team::expect`): a window that started an agent, or went on with a conversation,
waits for its row. The next command of the user, or keys that went to another part, end the wait.

**Keys before the field is there.** A command sends the keys to a message field whose draft is still read. What is typed
meanwhile is kept in the order of the keys (`Draft::early`), goes into the text when it is there, and a send that was pressed
goes last. No key is dropped and none goes to a file.

When the field goes first (another project opens, or the editor ends), the kept keys go into the draft's journal off the UI
thread, in the same queue as the reads: after the read that was asked before, and before a later one. A send that was
pressed is not sent then, and its text stays in the field. At the end of the editor, `App::keep_unsaved` waits for it.
Each read has a number (`Draft::reads`), so the answer of a read that was asked before is not taken for a new one.

**Earlier conversations** come from two questions: `agents/conversation/list` (drgnx's own) and `agents/history/search` (those
of Claude Code and Codex). The hub leaves the sessions that drgnx ran out of the second one, so none is there twice. The methods
are the user's: an agent's call is refused. A delete sends the number that the question named, and the hub refuses it when the
number is another one now.

**The guide's pages** (`app/src/guide.rs`) are the files of `docs/guide`, which the build takes in. A page has a tab of its own
(`Ref::Buffer` with the id `guide:NAME`). After a restart the tab comes back at the top of the page that this editor has. Its document is read only with the reason
`ReadOnlyWhy::Guide`. A page of an agent names the headings that the links go to, and a test looks for them.

**A message is sent once.** Its request id is made from the session, the version of the draft and the text. When the
connection ends before the answer, the message is `unsure`: it is sent again with the same id on the next connection, and
the hub takes an id once. The text goes out of the field only at the hub's yes, and what was written after it stays.

**Private files.** The hub takes the text out before it sends a block. The editor asks `files/private` before it puts the
path of a file into a message.

**Events only.** The one timer is a single wait for the next minute at which a time in a visible row changes. There is none
when no panel shows.

**Documents.** `agents:OS` is the panel, `agents-strip:OS` the strip and `agents-drawer:OS` the drawer of window OS. All of
it is `user_only`: no agent and no extension reads it.

**The scenes** `agents-…` (`app/src/scene/agents.rs`), each in three themes: `need` (one needs you), `quiet` (none does,
another project has one), `states`, `ask` and `askkeys` (a question, without and with the keys), `own` (answers of the
agent's own), `gone` (after an answer), `budget`, `raise`, `took` (you took over), `broken` (a program ended), `many` and
`menu` (groups), `end`, `away`, `empty`, `forty`, `name` and `command` (long ones), `thin` (the narrowest dock, 320), `strip` and
`drawer` (a narrow window), `commandhint` and `commandkeys` (a long command with the keys, and read to its end), `endone` (the end of a chat in
which one thing runs).

The scenes of a conversation are in `app/src/scene/agents_talk.rs`: `talk`, `newer` (an old part, with text that came),
`talkask` and `talktwo` (one and two questions), `failed`, `talkaway` (the hub is away), `past` (ended), `early` (an earlier
page is on its way), `back` (a private file and a step back), `inside` (opened steps), `unread` (it cannot be read),
`talkmenu`, `talkthin` (the narrowest dock), `tab`, `tabask`, `tabpast` (a tab whose agent has ended, as it comes back at a start)
and `marked` (selected text).

**The sign.** `agents::mark` makes the letters of the disc from the sign and the number of an agent, and `agents::identity` its
colour. The list, the head of a conversation, the form, the earlier conversations and the menus use both. There are six colours, so
two agents can have one; the number tells them apart.

The scenes of the form and of the earlier conversations are in `app/src/scene/agents_new.rs`: `new`, `newmissing` (the agent is not
installed), `newfailed` (the start failed), `newpick` (the list of agents), `newnosign` and `newnosignthin` (an agent
that cannot sign in, the second in the narrowest dock), `earlier`, `earliermenu`, `earlierone` and
`earlierall` (the two questions), `earlierfound` (a search), `earliernone` (nothing is found), `earliermany` (a long list, with a long
title and one with no agent), `earlierread` (one of them is read) and `panelmenu`.

### Not there yet

Marks of agents in other views, and an attachment in a message (see "Limits").
