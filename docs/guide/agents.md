# Your agent's tools

An agent CLI (Claude Code, opencode, Zed's agent) finds code faster with drgnx's search (Hrafn) than with grep, sed and
`cat | grep`: one `symbols` call answers what took several greps, and `outline` lists a file's sections in one turn.
`drgnx agents setup` gives an agent CLI the search tools, the rules for using them and a hook that enforces them.

## Set up your agent

```sh
drgnx agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]
```

- With no `--project` or `--user`, setup writes to the folder you run it in. `--user` writes to your own files, which
  cover every folder.
- Setup shows every file it will change and what it changes, then asks. `--yes` skips the question; without a
  terminal, setup needs it.
- A second run changes nothing. `--check` only says whether the kit is current, and exits 1 when it is not (for
  example after the binary moved). `--remove` takes drgnx's entries out again.
- The MCP server and every hook command run the install's stable path, `<data folder>/bin/drgnx` (by default
  `~/.local/share/drgnx/bin/drgnx`), never the path of one version: `drgnx update` deletes old versions. An
  entry that names a version's path is out of date, and `drgnx agents setup` rewrites it.
- The server entry runs `mcp-bridge --outside --kind KIND --tier full`: `full` serves every tool your role gets, the
  debugger's tools too when the project has a launch configuration. `agents setup --tier core|process|full` writes
  another tier. Without the flag, setup keeps the tier that is already on the entry (also one you added by hand) each
  time it rewrites the entry, and `--check` does not count it as a difference. An entry with no `--tier` gets `full`.
  `--check --tier T` calls an entry with another tier out of date. A bridge that you start yourself with no `--tier`
  serves the `process` tier.
- Only drgnx's own entries are touched: the `drgnx-*` MCP servers, the hook whose command runs `drgnx agents hook`,
  the `drgnx-*` skills and the block between `<!-- drgnx:begin … -->` and `<!-- drgnx:end -->`. Your own servers,
  hooks, skills and text stay as they are. A file that held only drgnx's entries is removed.
- A settings file with comments or trailing commas (JSONC, as Zed's `settings.json` often is) reads, and `--check`
  says what differs. Setup never rewrites such a file, because a rewrite would lose your comments: it writes nothing at
  all, names the file and the entries, and you add them by hand (the plan line says so). After that, the plan has
  nothing to do for that file.
- If a file does not read at all, setup stops before it writes anything and names the file. Fix it, or add the entries
  by hand.

What each CLI gets:

| | MCP servers | Hook | Rules | Instructions block |
|---|---|---|---|---|
| Claude Code, project | `.mcp.json` | `.claude/settings.json` | `.claude/skills/drgnx-*/SKILL.md` | `CLAUDE.md` |
| Claude Code, `--user` | `~/.claude.json` | `~/.claude/settings.json` | `~/.claude/skills/` | `~/.claude/CLAUDE.md` |
| opencode, project | `opencode.json` | `.opencode/plugin/drgnx-hook.js` | `.agents/skills/drgnx-*/SKILL.md` | `AGENTS.md` |
| opencode, `--user` | `~/.config/opencode/opencode.json` | its `plugin/drgnx-hook.js` | `~/.agents/skills/` | its `AGENTS.md` |
| Zed, project | `.zed/settings.json` (`context_servers`) | none (Zed has no hooks) | `.agents/skills/drgnx-*/SKILL.md` | `AGENTS.md` |
| Zed, `--user` | `~/.config/zed/settings.json` | none | `~/.agents/skills/` | none (Zed keeps your rules in its Rules Library) |

Every session of an agent reads these texts, so they are short. The server's instructions are two sentences. The block
of Claude Code names the skills (Claude Code shows their descriptions itself); the block of opencode and Zed holds each
description.

- **One server.** Setup writes one MCP server, `drgnx` (`drgnx mcp-bridge --outside`). Its tool `code` answers about
  the code of the folder the agent works in (a linked worktree asks its project's index; a repository nested in the
  folder, which the hub indexes, is asked with its root or a worktree as `worktree`, an absolute path): the `op` is `search`,
  `files`, `symbols`, `outline`, `map`, `usages`, `commits`, `commit`, `index`, `status`, `why`, `at`, `bases` or
  `searches`, and `args` are the arguments of that question. The tool's description lists each op with its main
  arguments and the rules of use, and the server sends the same rules as its `instructions` in the MCP `initialize`
  answer, so a client that defers its tools still tells the model when to use `code`. A setup that finds the servers of an older one
  (`drgnx-search`, `drgnx-code`, `drgnx-work`) takes them out. There is no `drgnx search mcp`.
- **After a hub update the server keeps working.** Your agent starts each MCP server once and never starts it again,
  so a server of the old build runs after `drgnx update`. It is a relay: `drgnx` hands every line to the hub, and
  the hub runs the tools. The relay decodes no answer, so a hub of a newer build changes nothing for it. While the hub
  restarts, a call waits a few seconds, then answers "drgnx hub restarting; retry". You do not run `/mcp` or restart
  the agent.
- **The rules** are seven texts shipped with drgnx: `drgnx-search-and-read`, `drgnx-edit`, `drgnx-wait`,
  `drgnx-knowledge`, `drgnx-design`, `drgnx-track` and `drgnx-agents`. `drgnx-track` says which call keeps a task, a
  plan, a design, research or a lesson in the hub, and when. `drgnx-agents` says when to give work to an agent that already
  knows the part, when to start a new one, when to retire one, and how to use reviewers. The block itself says the three
  rules that matter most: several places in one call, no new agent for work that another one knows, and records in the
  hub in place of plan files.
- **The work loop's skills** are eight more: `drgnx-next`, `drgnx-brainstorm`, `drgnx-plan`, `drgnx-build`,
  `drgnx-debug`, `drgnx-review`, `drgnx-finish` and `drgnx-remember`. Each is a folder in the open skill format
  (`SKILL.md`, and for `drgnx-build` and `drgnx-review` the briefs for the agents they dispatch). The block lists every
  skill by name and description; it never pastes a body. The session-start hook puts a short bootstrap (call
  `work op=next`, read the skill it names) and a short memory brief (a pointer, and a few of your rules in short form,
under a byte budget) into the agent's context. There is no full memory index.
- opencode and Zed both read `AGENTS.md` and `.agents/skills`, so they share one block and one set of skill files
  (`<!-- drgnx:begin agents, for opencode and Zed … -->`) with the same text from either setup. Setting up the second
  changes nothing in them, and `--remove` for one leaves them while the other is still set up.

```sh
drgnx setups apply drgnx-process --outside [--project DIR | --user] [--kind claude|opencode|zed]… [--yes]
```

`setups apply` is the same setup for the kinds already set up in the scope (or the kinds you name): it prints the plan
for each, asks once, and writes the process skills, the block and the hook entries. A second run plans nothing.

The session-start bootstrap (the line about `work op=next`) goes in only for an agent whose files hold drgnx's MCP
server, in your user files or in the project's. Turning the tools back on after a pause is these steps, never a copy
of a saved settings file (a saved file may lack an entry that a newer setup writes, such as the `Grep|Glob|Read` hook):

1. Move the memory files into the records, once: `drgnx records adopt` with the files of `kb/memory/` (the report
   names every refused file). The records replace Claude's auto-memory (see [Memory and research](memory.md)).
2. Turn off Claude's own auto-memory: remove the `autoMemoryDirectory` setting from your Claude settings. It is your
   file; drgnx does not change it.
3. Set up the agent:

```sh
drgnx agents setup --kind claude --user --tier full
```

`drgnx doctor` says, for each CLI set up in your user files or in the folder you run it in, whether its kit is
current, and names `drgnx agents setup` when none is.

## The hook

`drgnx agents hook EVENT` is the one command the agent CLI calls at each of its hook points, with its hook JSON on
stdin (`tool_input.command`, `cwd`, `session_id`, `agent_type`, …). `agents setup` writes an entry for every event below
into Claude Code's settings, and the four tool events into opencode's plugin; `agents setup --check` reports a missing or
changed entry as drift.

| Event | The agent calls it | What it does |
|---|---|---|
| `pre-bash` | before a shell command | judges it by the rules below; a refusal names the call to make instead |
| `pre-monitor` | before a Monitor | the wait rule only (a Monitor already runs in the background) |
| `pre-grep` | before a Grep, Glob or Read | judges a Grep as the shell's grep (a content search over code is refused, and a file list or a count that a `code` call asks the same way); a Glob lists names and is always allowed (`allow-glob`); a Read of a file that Hrafn holds is refused (`deny-read-file`) and names the `code op=read` call with the same lines (a file Hrafn does not hold is allowed) |
| `pre-edit` | before an Edit, Write or NotebookEdit | refuses a file of the agent's overlay (`deny-overlay`), a mirror of the hub's records, and a file that Hrafn holds (`deny-edit-file`) |
| `post-bash` | after a shell command | reports to the hub the files it changed outside the tools (`records/edited`), with a note when it was source |
| `post-edit` | after an Edit or Write | reports the file (`records/edited`) |
| `stop` | when the agent stops | asks the agents `agents.hook-stop-decisions` names, once after each of the user's messages, to record what the user decided |
| `session-end` | when the session ends | releases the session's claims (`records/release`) and ends the hook session's link to the agent (see [the workbench](workbench.md)) |
| `session-start` | when the session starts | joins the hook session to the agent's bridge (`agents/hook-session`), has the hub open the search project of its folder (with no wait), and prints the memory brief into the agent's context (see [memory](memory.md)) |
| `prompt` | when the user sends a prompt | prints what memory recalls for it |
| `pre-compact` | before the agent compacts | records the transcript's end as the next recap's boundary |
| `pre-mcp` | before a call of a drgnx tool | counts the call for `hook stats` and tells the hub which agent makes it (`agents/hook-call`); it judges nothing, prints nothing and waits at most 100 milliseconds for the hub (`agents setup` also sets `timeout: 1` on the entry) |

**A hook refuses only when the named call can answer.** Before a refusal that names a call of the hub, the hook asks the
hub (`agents/can-answer`) about these files. For an edit, the answer is yes when the agent's `change` and `tx commit`
reach the file: its server is attached, its project is bound, and the file is in a checkout that `change` can write. The
refusal then names the `worktree` and the path. With no, or a hub that does not know the
question, the command runs and the log says `unanswerable`. For a search or a read, the
search itself judges: the project is open, its pass has ended, and the grammar of the language is installed.

A search or an edit of a file that the open index does not have is not refused (`search/why` with `held`). After a
start of the hub no project is open. The `session-start` hook has the hub open the project of its folder: only a project
that has an index which you did not stop. A paused project opens too, and the pause still holds its vectors. Until a
project is open, or the view of a worktree is ready, the hub does not know what the index has. An edit is then refused
when `change` and `tx commit` reach the file, and a search or a read runs, because the search cannot answer it yet.

The hook waits 100 milliseconds for that answer. A later answer does not count: the command runs (`allow-late`), and the
next calls of the session ask nothing and run, until the hub's late answer is ready. A new or compacted session, and a
new start of the hub, also ask again.

**No call of the hook waits without a bound.** Each call of a tool step has 100 milliseconds, and each call of an event
that comes once in a turn or a session (`session-start`, `prompt`, `pre-compact`, `stop`) has 1 second. After one late
call the hook asks nothing more for that event and lets it go (`allow-late`). Three kinds of call guard text, so they
have 1 second and are made even then:

- **The record write of a memory or research file.** A late answer does not mean that nothing was written, so the edit
  is refused (`deny-memory-late`). Send the same write again: if it is written, the answer says so.
- **Which files are mirrors of records, for Edit and Write.** A markdown file of a served project is refused once
  (`deny-mirror-late`); if the next answer is late too, the edit goes on, and the mirror's writer keeps it beside the
  file.
- **The same list and the claim for a shell command.** The command runs, and the log says so.

With no hub at all (no connection), nothing was asked and nothing was written: the edit or the command goes on, and the
log says `unrouted-memory-write` for a memory or research file, `allow-error` for any other call.


A write of a memory or research file with Edit or Write is not refused: the hub makes it a record write, and the hook
tells the agent so (`route-memory`): a memory file as "memories are records; use `memory op=write` next time", a file
under `docs/research/` as written as a record, with `memory op=research_write` for next time. Its `stop` also asks once
for each correction the user made to propose a candidate memory.

Only `pre-bash`, `pre-monitor`, `pre-grep` and `pre-edit` can refuse; the rest print nothing (`stop` prints one question). Every
event talks to the running hub over its socket and never starts one.

**One parse, every rule.** For a shell command the hook parses the line once, judges every rule against it and answers
with the highest-ranked refusal. The log names every rule that fired, not only the one that answered.

| The command | Refused as | The refusal names |
|---|---|---|
| a name or an exact string grepped over code, also to count or to list files (`grep -rn 'create_dir_all' crates`, `grep -rlF a app crates`) | `deny-name` | the `code op=search` call that asks the same: `query` or `any`, `mode`, `answer` (`files` for `-l`, `count` for `-c` of one file), `path` or `include`; for one name, its definition by `code op=symbols` too. With no such call, a list or a count goes through, and a grep for lines is told to use `grep -l`. A regex over code is refused with the same call in `mode: "regex"`. Code is a repository inside the project, or the project's own folder when the hub serves no repository inside it (then only Markdown keeps its grep) |
| a definition by grep (`grep 'fn dial'`, `'struct A\|struct B'`) | `deny-def` | `code op=symbols args={name: "dial", match: "exact"}`, or `args={names: ["A","B"]}` |
| a body through grep context (`-A`, `-B`, `-C`) | `deny-body` | `code op=symbols` or `code op=outline`, then `code op=read` with the line range |
| a regex search over the project's files | `deny-regex` | `code op=search` with a question |
| the listing of a markdown file's headings (`grep '^#' x.md`, `'^## '`, `'^#{1,3} '`) | `deny-headings` | `code op=outline` with the file's path; a search for one heading by its words (`grep '^## Lane 2' x.md`) is an exact string and is allowed |
| a project file read through a pipe (`cat F \| grep`, `git show REV:F \| …`) | `deny-pipe` | Read, `code op=outline` |
| sed, awk or perl reading a project file | `deny-read` | Read |
| sed or perl editing one in place | `deny-edit` | the write call (below) |
| a heredoc written into one (a redirect or `tee` outside the heredoc's body, quotes and comments; a relative file is in the folder that a `cd` of the same command named) | `deny-heredoc` | the write call (below) |
| a loop that sleeps, an `until` loop, a `while` loop that reads no stream, `read -t` as a timer, an interpreter's wait loop, `timeout … tail`, `tail --pid=$(pgrep …)`, a check started detached, `gh run watch` outside Monitor, a `sleep` chain | `deny-wait` | the check as the one `run_in_background` command, and Monitor for progress |
| a build, a test or a compiler run on a machine that does not build (`agents.local-builds = "deny"`) | `deny-build` | the project's check command (`agents.check-command`) |
| an Edit or Write of a mirror of the hub's records | `deny-mirror` | `work op=task_update`, `work op=records_write` or `work op=plan_write` |
| an Edit or Write of a file that Hrafn holds | `deny-edit-file` | `change op=edit args={changes: [{at: "PATH@A-B PROOF", from, to, new}]}` with the `code op=read` whose last line is the proof; one call changes many places and files; then `tx op=check` and `tx op=commit`, with `paths` of your own files |
| an Edit or Write of a file that is in the agent's overlay ([the workbench](workbench.md)) | `deny-overlay` | `tx op=commit` or `tx op=discard` of that file first, with `paths`; a discard drops each agent's unwritten change of it; this outranks every other verdict |

- **The write call.** A refusal of a shell write names what the edit hook does with an edit of the files that the rule
  guards, for this agent: `change op=edit` for the first file that the edit hook refuses; else Edit and Write (a file
  that Hrafn does not hold, a memory or research file, `change` does not answer, `agents.hook-search` is `relaxed`).
  A shell write of a file in the agent's overlay is refused as `deny-overlay`, and one of a record's mirror as
  `deny-mirror`, as an edit of it is.
- **Files Hrafn does not hold.** Before the hook refuses a search of a file, it asks the hub (`search/why`) whether the
  index holds the file. A file that git ignores, that holds a secret or that is binary is not held: the search is allowed
  (a local note, a build log). This needs an open index: without it, the rules of `agents/can-answer` alone decide. A
  folder that has no file in the index's list of files (git ignores it) is not held either. A hub that answers with
  something else leaves the refusal in place. A hub that fails the question about a file
  allows the search (there is no Hrafn to call instead).
- **Allowed:** names and exact strings in docs, kb and plans; over code, `-L`, `-v` and a count of every line; and a
  list or a count (`-l`, `-c`) that no `code` call asks the same way: with a flag such as `--include` or `-g`, a
  revision of `git grep`, a pathspec, a shell variable, a pattern that the search's regex does not take, or a path
  outside the root. A grep for lines of this kind is refused and says to use `grep -l`. A command over files
  no root covers is allowed too: only the project's folder and the repositories the hub serves (with their git
  worktrees) count.
- **The wait rule** refuses a sleep chain in the foreground, and lets a bare `sleep` and a chain that already runs in the
  background through. A command that forwards its work (`ssh`, or a program in `agents.remote-commands`) is not a local
  wait or build; neither is `cargo fmt`. Prose is not read: a heredoc's body and a commit's `-m` text may say
  "while … do", and a `while read` loop reads a stream.
- **The relax switch.** `agents.hook-search = "relaxed"` lets the search refusals (`deny-name`, `deny-def`, `deny-body`,
  `deny-regex`, `deny-headings`, `deny-pipe`, `deny-read`, `deny-read-file`, `deny-edit-file`) through for a session that needs grep: the command runs, and the
  log names the rule as `relaxed-RULE`. The refusals of a shell edit, of an overlay file and of a mirror, and the wait
  and build rules, stay. Default `enforce`.
- **Mirrors and claims.** A shell command that names a mirror of the hub's records (a plan or a spec) takes a claim on it
  for the session; a claim is a lease held until `session-end` releases it, with no time window. When the hub ended it
  first (a restart), the release says so and the log records `claim-expired`; otherwise `claim-released`. The claim lets
  the hub tell a human edit from an agent's. With no hub, nothing is claimed and the work goes on.
- **A path the hook cannot know** (`$VAR`, a command's output) is allowed (`allow-unknown`), and so is a line the
  shell would not parse (`allow-unparsed`).
- **Worktrees.** A refusal about a file in a git worktree, or in a repository nested in the project's folder, adds
  `worktree="…"` to the call, so the answer is that worktree's, its uncommitted changes included. The hook refuses only
  what `code` can answer: the same repositories and worktrees.
- **Folders of records.** A project can say which of its folders hold only records of the hub:
  `agents.record-folders = ["docs/plans"]` (folders below the project's git top; empty by default, then this rule
  does nothing). No agent writes an md file there, new or existing: not with its own Edit or Write, not with a shell
  redirect, `tee`, `cp`, `mv`, `install`, `ln` or `dd` (or `sed -i` on a file that Hrafn holds), not with `change` or
  `tx commit`. A script or another program writes what no hook can read first: after each shell command, the hook looks
  in these folders and tells the agent each md file that the command left, to make the record and to take the file
  away. It deletes nothing. What you save in your editor between two commands is not told, and neither is what the hub
  or git (a checkout, a merge, a pull) writes. After a command in the background the hook also looks when the agent
  stops. A Write of a plan outside these folders gets a hint. `drgnx agents setup --project DIR` and `drgnx doctor`
  say when a project keeps md files in `docs/plans`, `docs/specs` or `docs/decisions` and the setting is empty. The refusal names the call to make instead: `work
  op=plan_write` for a plan, `op=records_write` for a design, `op=note` for progress. Your editor is never refused,
  the hub still writes its mirrors, and files outside these folders are as before. To let an agent write there, give
  it a grant: `drgnx graph grants grant WHO WHAT --access edit-records`, with WHO `agent:ID`, `kind:claude`,
  `any-outside`, `session:SID` or `project:ID`, and WHAT a project or `*`. With no hub, or a hub that does not
  answer, the hook allows.
- **Exempt paths.** `agents.hook-exempt` lists globs the search and edit rules never refuse (the folders of records
  are not exempted by it). A glob with no `/` matches a file or
  folder name at any depth (`*.log`, `logs`), one starting with `/` an absolute path, and any other a path's tail
  (`.claude/tmp`). `*` is any run within a name and `**` any run of folders. A folder that matches covers everything in
  it. The default is `.claude/tmp`, `.git`, `*.log`, `logs`, `log` and `*.output`, and a project may add its own.
- **It never blocks work.** The hook asks the running hub for its roots and the setting and never starts one. With no
  hub, or on any error, the command is allowed and the log says why. A hub that is busy is not "no hub": the hook has
  no time limit of its own and waits for the answer for as long as the hub's watchdog says the hub is alive (the agent
  program's own hook timeout is the only bound). A hub that has gone, or that the watchdog reads as stalled, ends the
  wait at once.

**Settings** (all global, none per project; the hook reads them from the hub):

| Setting | Default | Meaning |
|---|---|---|
| `agents.hook-search` | `enforce` | `relaxed` lets the search refusals through, logged |
| `agents.local-builds` | `allow` | `deny` refuses builds, tests and compiler runs on this machine |
| `agents.check-command` | none | the command the build and wait refusals name, such as a check script |
| `agents.remote-commands` | `["ssh"]` | programs that forward their work elsewhere |
| `agents.hook-generators` | the repository's own generators | commands whose changes to source are not reported as hand edits |
| `agents.hook-stop-decisions` | none | the agents (`main`, or an agent type) the `stop` event asks to record decisions |

`drgnx agents hook EVENT --record DIR` also writes the event's payload, scrubbed, into DIR (for the recordings of
`docs/develop/recordings.md`); a write that fails never stops the hook.

The log is `<state>/hub/agents-hook.jsonl`, one line per judged event: the time, the `event`, the answering `rule`,
every rule that `fired`, the agent CLI, a subagent's type, the session id, the folder, the first 400 characters of the
shell command (or the file) that was judged, the agent's tool name, and the error of an allow that came from a failure.
A secret that the hub can see in a command is replaced by `[redacted: KIND]`; other text is kept as typed, so the
file is as private as your shell history. A `pre-mcp` line counts
a call of a drgnx tool. This log and the bridge's keep at most 16 MiB each: at 8 MiB a file moves to `NAME.1`, in place
of the one before. `drgnx agents hook stats
[--since 2d | 24h | 2026-11-28] [--json]` shows:

- the refusals by rule, by agent (a subagent by its type) and by session, and the calls that ran because the hook
  failed or because the hub answered late;
- for each agent, the calls of drgnx's tools and of the built-in ones (search, read, edit and shell), and the share of
  drgnx's. A built-in call that a hook refused counts too: the agent reached for it;
- for each drgnx tool and op, the calls and the errors. The outside agent's bridge writes them to
  `<state>/hub/agents-bridge.jsonl`, with the names only: no argument and no text. A session inside the hub is not
  counted there.
- for the calls of agents outside drgnx, how many the hub joined to their agent (`joined`), and why it did not join the
  others (`no-number`, `no-mark`, `no-hooks`, `late`, `type-mismatch`); what became of the marks the hook sent; and the
  time the hook added to a call (median, 95 % and most).
- whether the records of those agents are sound, as the running hub reads them then (no name at two ids, no id with two
  live processes, no helper with two ids); with no hub they are not checked. A helper's task claim links to the record
  of its main agent.

The counts are of what the two halves of each log hold. They start with the entries that `agents setup` writes for `pre-mcp`: run it again after an update. opencode's
plugin has no `pre-mcp` entry, so for opencode the calls of drgnx's tools are only in the bridge's counts.

## A project's Claude settings

drgnx takes no environment values and no helper commands from a project's Claude settings (`.claude/settings.json`
and `.claude/settings.local.json`), because a project that you downloaded could start a program with them. It takes
only `model`, `effortLevel`, `outputStyle`, `language`, `attribution` and the `deny` and `ask`
rules. The chat names what it left out, by name and without values. Put such values in your own
`~/.claude/settings.json` or in the agent's profile.

A project's subagent keeps only `name`, `description`, `tools`, `disallowedTools`, `model`, `effort`, `color`,
`skills` and `maxTurns` of its front matter, so it has no permission mode, hooks or tool servers of its own. drgnx
reads there `key: value` lines, simple lists, comment lines, a value in double quotes with escapes such as `\n`, and
block text (`|` or `>`) with an indent of two spaces. A file with more, such as a nested map, is not loaded, nor is a
link that leads out of the project. A value that holds `---` also keeps its file out. The chat names these files.

The project's `CLAUDE.md`, `.claude/rules`, commands, skills and output styles load as before. drgnx
hands Claude a `CLAUDE.local.md` only when git says that it does not track it: a tracked one came with the project,
and in a folder with no repository git cannot say, so the chat names the file instead. Not loaded: `.claude/workflows` and `.claude/routines`, and the `.claude`
folders of a folder above the one the chat works in. In a project's skill or command, `$CLAUDE_PROJECT_DIR` names
drgnx's copy of the settings and not your project.

A Claude session starts only with claude-agent-acp 0.93.0 or later, because only that is known to keep these
settings out: not with another agent program or a wrapper that gives another name, and not with a profile that sets
`CLAUDE_CODE_EXECUTABLE`.

A Claude session starts in the mode that asks, also when the project's settings name another. A subagent of your own
can have a mode that lets edits through. Claude still asks drgnx for each use of its edit tools and of `mkdir`,
`touch`, `rm`, `rmdir`, `mv`, `cp` and `sed`, and your rules answer as they do for the main agent.

## Private files

A chat that reads a file through drgnx gets no text of a file with the name of a secret (such as `.env`) and none of
a file on your deny list, also through a link. While drgnx cannot read your deny list, it reads no file for a chat.
A name with an accent can be stored in two ways in Unicode (one letter, or a letter and a mark); an entry of your list
holds for both. An entry that is too long for a macOS sandbox stops the start, and drgnx names it: shorten the name, or
list its folder. drgnx's own tools write no such file for an agent either.

On Linux a chat in a project reads the project through a view that keeps these files back from every program that the
chat starts: the name and the size are there, and opening one says `Permission denied`. A file that git ignores is not
private by itself: put it on your deny list to hide it. The chat needs `/dev/fuse` and `fusermount3` (the package
`fuse3`); without them it does not start.

A job of a chat that you let change code can read your private files. So can an agent that works in your own project
folder.

What stays open:

- git's history and objects: `git log -p`, `git show` and a stash give the text of a private file that was committed once;
- a hard link of a secret file under a normal name (a hard link of a file of your deny list is kept back), and a
  copy of a secret or of a listed file under another name, also in a build's output;
- the names and sizes of private files;
- what an agent has read before a file became private;
- a worker of a plan sees a private file that is committed.

## What an agent's command can reach

A command that an agent runs is in the same sandbox as the agent program. So it can read what that program reads to
sign in, its login file among it, and it can reach the hosts that the program reaches, its provider among them. drgnx
does not yet keep the two apart. Give an agent only work that you would trust with that account.

A worker of a plan gets a tree with its own `.git`. That holds the history of the commit that the task starts from
and nothing else of your repository: no other branch, tag, stash or remote. A chat works in your project folder and
reads all of its repository.

## Trusted folders

Git runs what a repository's own config names (`core.fsmonitor`, `diff.external`, the pager). So a chat's `git status`
and its kin count as reads only inside a folder that you trusted; outside one, they ask like any other command. The
debugger uses the same list: a debug session starts only in a trusted folder, and the programs that its `launch.json`
names may then start. When you remove a folder, its debug sessions stop. The
list is `<state>/trusted-folders.toml`, and only you change it, from a terminal:

```sh
drgnx trust add PATH      # trust PATH and every folder in it
drgnx trust remove PATH   # stop trusting PATH (inside a trusted folder: mark it untrusted)
drgnx trust list [--json] # the file and its folders
```

A relative PATH is taken from the current folder. `/`, your home folder, a temp folder and a folder that holds one of
them are never trusted as a whole. The change counts at once. An agent cannot call it: the hub refuses the method
`agents/trust-folder` to every connection but yours. A file that the hub cannot read stays as it is, and the change is
refused with the reason.

## The list of agents

drgnx keeps a list of the agents of a project: those that run, those that ended and those of other programs that are
connected. [The Agents panel](agents-panel.md) shows it, with the conversation of each and a field to write to it.

- Each agent has a name such as "Claude" or "Claude 2" and a sign of one or two letters.
- An ended agent stays in the list for 7 days (`agents.ended-days`). You can take it away earlier.
- Its saved conversation stays until you delete it. drgnx deletes none by itself.

### Private files in saved conversations

A saved conversation holds no text of a private file (a secret file, a file of your deny list, a file that git ignores,
or a file that drgnx cannot judge). It keeps the name of the file. A search keeps its words and the number of its hits.
While the agent runs you still see all of it.

The limit: a private text that a command prints without the name of its file can still be saved, and so can a private
text that an agent repeats in its own words.

Conversations that drgnx saved before this can be cleaned once. First look, then decide:

```sh
drgnx transcripts clean                      # counts and names; changes nothing
drgnx transcripts clean --apply --count N    # N: the number that the first run gave
```

The text that is taken out cannot come back. No conversation is deleted.

## What drgnx keeps of your answers

When drgnx asks you about a step, it keeps the question with the command, your answer and its time, on your computer
only. No agent can read it. A command with private text (a key, a password, the name of a private file, or a file
that drgnx cannot judge) is not kept: the row says "a command with private text". You still see the command: the hub
holds it in memory until you answer. After a restart of the hub the command is gone, and you cannot allow the card;
start the job again.

After 30 days the command, the paths and the folder are removed; the answer and its time stay. `retention.answer-days`
can make this longer, not shorter. When you delete a conversation, the same is removed from its questions at once. A
copy of the store that was made before still has the text.

drgnx counts these answers for one checkout, to help you with a rule:

- **On the card** of a question: how many of your answers of the last 7 days the rule would have given. `Show` lists
  the commands.
- **In `Allowed without a question`**, the group "You say yes to these again and again": a command that you allowed
  5 times or more in 7 days, with no no. `Allow in this project…` makes the rule; drgnx adds none by itself.
- A command that you denied in the days that are kept is in no proposal.
- **`Forget them…`** on the same page removes the commands of all these answers for this project.

## Running a scripted session

`drgnx agents run --script TURNS.toml [--profile P] [--root DIR] [--keys-fd N] [--json]` plays a turns file through
a running hub, as you would by hand: it starts one session of the profile, sends each turn's message, answers each
permission request with the word the turn lists (`allow`, `allow-always`, `reject`, `reject-always`; a request after a
cancel is always rejected), stops a turn at `cancel_after_s`, asks the agent to compact for a `compact` turn, and ends
the session. It never starts a hub: with `--root DIR` it talks to the hub of that root (a recording's hub), else to
yours. The exit is 0 when every turn ended and every `expect` held, 1 when a turn failed, timed out, hit the `usd` cap
or the agent exited, and 2 when the session did not start. `--json` prints one object (`exit`, `session`,
`turn_count`, `turns`).

A provider key goes in only through a pipe: `printf 'openrouter=%s\n' "$KEY" | drgnx agents run … --keys-fd 0`.
The command refuses a terminal or a regular file on that descriptor, sends the key once to the hub's gateway and never
writes it anywhere.
