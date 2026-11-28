# Your agent's tools

An agent CLI (Claude Code, opencode, Zed's agent) finds code faster with drgnx's search (Hrafn) than with grep, sed and
`cat | grep`: one `symbols` call answers what took several greps, and `outline` lists a file's sections in one turn.
`ratatoskr agents setup` gives an agent CLI the search tools, the rules for using them and a hook that enforces them.

## Set up your agent

```sh
ratatoskr agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]
```

- With no `--project` or `--user`, setup writes to the folder you run it in. `--user` writes to your own files, which
  cover every folder.
- Setup shows every file it will change and what it changes, then asks. `--yes` skips the question; without a
  terminal, setup needs it.
- A second run changes nothing. `--check` only says whether the kit is current, and exits 1 when it is not (for
  example after the binary moved). `--remove` takes drgnx's entries out again.
- Only drgnx's own entries are touched: the `drgnx-*` MCP servers, the hook whose command runs `ratatoskr agents hook`,
  the `drgnx-*` skills and the block between `<!-- drgnx:begin … -->` and `<!-- drgnx:end -->`. Your own servers,
  hooks, skills and text stay as they are. A file that held only drgnx's entries is removed.
- If a file does not read (JSON with comments, say), setup stops before it writes anything and names the file. Add
  the entries by hand, or remove the comments.

What each CLI gets:

| | MCP servers | Hook | Rules | Instructions block |
|---|---|---|---|---|
| Claude Code, project | `.mcp.json` | `.claude/settings.json` | `.claude/skills/drgnx-*/SKILL.md` | `CLAUDE.md` |
| Claude Code, `--user` | `~/.claude.json` | `~/.claude/settings.json` | `~/.claude/skills/` | `~/.claude/CLAUDE.md` |
| opencode, project | `opencode.json` | `.opencode/plugin/drgnx-hook.js` | in the block | `AGENTS.md` |
| opencode, `--user` | `~/.config/opencode/opencode.json` | its `plugin/drgnx-hook.js` | in the block | its `AGENTS.md` |
| Zed, project | `.zed/settings.json` (`context_servers`) | none (Zed has no hooks) | in the block | `AGENTS.md` |
| Zed, `--user` | `~/.config/zed/settings.json` | none | none (Zed keeps your rules in its Rules Library) | none |

- **Servers.** `drgnx-search` serves the project's folder (with `--user`, the folder the agent starts in). Each
  repository inside the project that the hub serves gets a `drgnx-code` server, named `drgnx-code-NAME` when there are
  several. `drgnx-work` is the hub's work tools (`ratatoskr mcp-bridge --outside`).
- **The rules** are five texts shipped with drgnx: `drgnx-search-and-read`, `drgnx-edit`, `drgnx-wait`,
  `drgnx-knowledge` and `drgnx-design`.
- opencode and Zed both read `AGENTS.md`, so they share one block there (`<!-- drgnx:begin agents, for opencode and
  Zed … -->`) with the same text from either setup. Setting up the second changes nothing in it, and `--remove` for
  one leaves it while the other is still set up.

`ratatoskr doctor` says, for each CLI set up in your user files or in the folder you run it in, whether its kit is
current, and names `ratatoskr agents setup` when none is.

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
