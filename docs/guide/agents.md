# Your agent's tools

An agent CLI (Claude Code, opencode, Zed's agent) finds code faster with drgnx's search (Hrafn) than with grep, sed and
`cat | grep`: one `symbols` call answers what took several greps, and `outline` lists a file's sections in one turn.
This page covers the hook that points an agent from those shell commands to the search tools.

## The hook

`ratatoskr agents hook pre-bash` judges one shell command before the agent runs it. The agent CLI calls it with its
hook JSON on stdin (`tool_input.command`, `cwd`, `session_id`, `agent_type`). When a drgnx tool answers the command
better, it prints a refusal, and the refusal names the exact call to make instead. For anything else it prints nothing.

| The command | Refused as | The refusal names |
|---|---|---|
| a definition by grep (`grep 'fn dial'`, `'struct A\|struct B'`) | `deny-def` | `symbols name="dial" match=exact`, or `names=["A","B"]` |
| a body through grep context (`-A`, `-B`, `-C`) | `deny-body` | `symbols` or `outline`, then a Read with offset and limit |
| a regex search over the project's files | `deny-regex` | `search` with a question |
| a markdown file's headings (`grep '^#' x.md`) | `deny-headings` | `outline` with the file's path |
| a project file read through a pipe (`cat F \| grep`, `git show REV:F \| …`) | `deny-pipe` | Read, `outline` |
| sed, awk or perl reading a project file | `deny-read` | Read |
| sed or perl editing one in place | `deny-edit` | Read, then Edit |
| a heredoc written into one | `deny-heredoc` | Edit or Write |

- **Allowed:** exact strings and names (`-F`, plain words, `a\|b`); that is grep's job. A command over files no root
  covers is allowed too: only the project's folder and the repositories the hub serves (with their git worktrees)
  count.
- **A path the hook cannot know** (`$VAR`, a command's output) is allowed (`allow-unknown`), and so is a line the
  shell would not parse (`allow-unparsed`).
- **Worktrees.** A refusal about a file in a git worktree adds `worktree="…"` to the call, so the answer is that
  worktree's, its uncommitted changes included.
- **Exempt paths.** `agents.hook-exempt` lists globs the hook never refuses. A glob with no `/` matches a file or
  folder name at any depth (`*.log`, `logs`), one starting with `/` an absolute path, and any other a path's tail
  (`.claude/tmp`). `*` is any run within a name and `**` any run of folders. A folder that matches covers everything in
  it. The default is `.claude/tmp`, `.git`, `*.log`, `logs`, `log` and `*.output`, and a project may add its own.
- **It never blocks work.** The hook asks the running hub for its roots and the setting and never starts one. With no
  hub, or on any error, the command is allowed and the log says why.

The log is `<state>/hub/agents-hook.jsonl`, one line per judged command. `ratatoskr agents hook stats [--since 2d |
24h | 2026-11-28] [--json]` counts the refusals by rule, by agent (a subagent by its type) and by session.
