# Memory and research

What your agents learn is kept as records in the hub's database, not as loose files. drgnx replaces Claude's own
auto-memory: a session starts with a short pointer and a few of your rules, not with the whole index, and an agent finds
the rest with `memory op=recall`. A research file in `docs/research/<repo>/` is a mirror: drgnx writes it from the
records, and a hand edit of one is held, not applied. A memory has no file and drgnx writes none in `kb/memory/`. To
read them as text, run `drgnx memory export > FILE`.

To move your existing memory files into the records, once, run `drgnx records adopt` with the files of `kb/memory/`.
The report names every file it refused and why, and the header lines that a record does not keep (`not kept: x, y`);
a second run changes nothing. A memory takes the later time of its own `modified:` and `updated:` lines, else the time
of its file's last git commit. An agent's write of a memory file follows the same two rules.

## What an agent can do

An agent bound to a role has the tool `memory` (`memory op=NAME args={...}`) with these ops:

| Op | What it does |
|---|---|
| `write` | Saves a memory: a name, a one-line description, a body that stands alone, and a type. |
| `forget` | Forgets a memory (it keeps its history and is not recalled), or drops a candidate. It needs a reason. |
| `read` | Reads one memory or the list. Confirming a candidate is yours, not the agent's. |
| `recall` | Recalls memories for a question: rules, facts and a task's dead ends, each with its authority. |
| `recap`, `dead_end` | A task's recap, and an approach that was tried and rejected. |
| `entity` | Names a thing memories talk about, with its aliases, so a description finds it. |
| `memory op=research_write`, `source`, `finding` | A research with numbered sources, and graded findings that cite them. |
| `research`, `why` | Findings for a question with their grade and sources; what a record rests on. |

An agent's memory is a fact. A rule needs your own words, and only you can forget or replace a rule. A body that leans
on outside context ("as noted above", "it works") is refused: a memory must make sense alone. A secret in any field is
refused.

A memory belongs to the project of the agent that wrote it, and only the agents of that project recall it. A write with
`scope: "org"` is read by the agents of every project of yours, so an agent writes there only when it names it. A
research follows the same rule. In a folder of no project, the write must name a scope. A memory that was written with
`org` before this rule stays `org` until you forget it and write it again in its project.

Past sessions (the transcripts of other command-line agents) are for you only. An agent cannot search or read them:
`recall` with `tier=episodic` refuses it and says so. Notes and memories are the way to hand knowledge to an agent.

## Memories about code

A memory can name the files that it is about, as anchors (`file:PATH` or `symbol:PATH#NAME`).

- When an agent reads or outlines such a file with `code`, the answer ends with one line for each memory that anchors it,
  at most five. A last line says how many more there are.
- An anchor means one file below the folder of your records: that folder's own file of the path, else the file of the
  first repository directly below it that has the path. A file outside that folder gets no line. A read in a linked
  worktree of a repository gets the lines of the repository's file.
- A memory of one project (`project:NAME`) shows only for the files of that project: the repository of that name. A
  linked worktree belongs to its repository's project, also for `memory` recall.
- When the content of an anchored file changes, or the file goes away, the memory becomes stale. It is still recalled,
  and its line says which anchor changed. Confirm it, or write it again, when it is still true. This works for `file:`
  anchors of a project that is open in the hub. A search opens a project; a `code` read alone does not.
- The hub notes the content of a file the first time it looks, after the memory was written. A change before that first
  look is not seen.

## Candidates

When you correct an agent, its stop hook asks it, once for each correction, to propose what lasts as a candidate
(`memory op=write` with `candidate`). A candidate is never recalled until you confirm it.

```
drgnx memory candidates          # what waits for you
drgnx memory show ID
drgnx memory confirm ID
drgnx memory forget ID "why"     # also drops a candidate
drgnx memory list
drgnx memory check [--recall FILE]
```

`check` runs the weekly check now: an anchor that is gone or changed, a fact left unconfirmed for 30 days whose files
changed, a source read long ago behind an accepted spec, weakly grounded records. The hub also runs it once a week and
writes each finding as a note on its record. With `--recall FILE` (lines of `{"question": …, "expected": [ids]}`) it
prints recall@5, the share of expected memories found in the first five answers.

## The deny list

Your deny list (`personal-notes-deny.json`) also holds for notes, memories, tasks and specs. A record that is tied to
a file on the list (its source file, a path in its id, its recorded path, or the file it was imported from) is not in
any answer that goes to an agent, nor in the text that the hub puts into an agent's prompt. The answer says how many
records it left out, and names none. While the list cannot be read, every record with such a tie is left out. Your own
records it left out and why, and names none. While the list cannot be read, every record with such a tie is left out. Your own
again. A worker or a reviewer does not start on a task that the list keeps out, and you get a card that says why. A task of a job
takes its title and its brief from the plan, so a denied plan file keeps out each task of its jobs.
One window stays: the session brief sends the task's title to the search as its question. A change of the list
after the title was judged, and before that search has sent it, is not seen (the time of one search: a files query,
at most 16 memories embedded, then the question).
A message of the hub to a session is judged by the records and files that it comes from, and judged again when it
leaves the session's queue: held, it does not go, and you get a card. A reply to your comment that is held waits, and you
get a card for the thread; it goes out when the list lets it. A huddle whose briefs are held asks you again. The words of an agent to another agent (a
manager's message, a huddle reply) are not judged, because nobody can know what they quote. The first text
of a fresh session or a fork (a restart, a rotation, a rewind) is judged in the same way: when it is held, the session
starts with a short fixed text or your own message instead, or with none. The list cannot find a file that a note or a memory only quotes or names in its text. A comment or a reply goes with the
record that it is on, and a note with the task or the file that it is about. A task's review package, reports,
recap and dead ends go with the task, and a huddle with the files of its clash. When you give an agent's wheel back, your edits of a file on the list are not in what it
gets, and neither is the file's name: it is told that some changed files are kept from it. While the list cannot be read,
it gets none of your edits. The list does not cover what carries no
tie to a file: messages in an agent's inbox, transcript lines, the output of jobs, rule procedures, the words that back an extension suggestion, and the lists of merges and of flaky tests.

A file that a record names by a relative path must have a place, so that the list can judge it:

- A record of one project (`project:NAME`) means a file in that project's checkout.
- A record for the whole org (an imported memory, for example) means a file below the folder of your records. The list
  is asked about every file that the path can mean there: the folder's own file, and the file of each repository directly
  below it. When the list denies one of them, the record stays out.
- A `~/…` path means a file in your home folder.

The list is asked in the widest way that the path allows:

- A line, a commit or a section after a name (`notes.md:12`, `notes.md@abc1234`, `notes.md#Results`) does not change
  which file is meant.
- A pattern (`docs/**/*.md`) stays out when the list names anything below the folder before its first wildcard.
- A record for the whole org also stays out when the list names a file or folder below the folder of your records (or
  below a repository in it that is a link) that ends as its path does, or as the start of its path does. So a denied
  folder `archive/docs` hides every record for the whole org that names `docs/…`, although your own `docs/` is not
  denied. An entry elsewhere on your disk does not count. A linked worktree of one of your repositories counts wherever
  it is.
- A research source that is one word with a dot (`notes.md`, `notes.md@abc1234`) is a file.

A record stays out when a file that it names has no such place: a path with `..`, a variable or another user's folder
(`$X/…`, `~name/…`), or a record for the whole org while the folder of your records is not certain. That folder is known
from your imported plan, spec and research files, and it is certain when a repository lies directly below it, or when it
is itself a repository that lies in no other. The answer says this apart from the records that your deny list keeps out.
While the list cannot be read, the answer gives the list as the reason for every record with a path.

## The hook

`drgnx agents setup` adds three more events:
- `session-start` gives the agent the memory brief: the rules, what is true of you, the facts for the work, and the
  task's latest recap and dead ends;
- `prompt` gives it what memory recalls for your prompt (a short prompt asks nothing);
- `pre-compact` marks where the next recap starts.

When an agent edits a memory or research file with Edit or Write, the hook does not let the write reach the file: the hub
makes it a record write as that agent, under the same rules, and the agent is told so. With no hub running, the write goes
through and the hook's log says `unrouted-memory-write`.
