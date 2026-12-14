# The agent workbench

An agent outside drgnx (Claude Code, opencode, and others) uses the hub through two links: its **bridge**
(`ratatoskr mcp-bridge`, which serves the tools) and its **hooks** (`ratatoskr agents hook EVENT`, which the agent calls
at each hook point). The hub keeps one **agent session** for each agent process and joins both links to it.

## The agent session

- **One key.** The key is the bridge's identity, `ext:KIND:PID-HASH`: the kind of agent, the process id of the agent and
  a hash of its start time. A new process with the same pid gets a different key.
- **One state.** A session is `live` or `gone`. A live session holds whether its bridge is attached, the hook sessions
  that joined it (at most 8), and the git worktree the agent works in. A gone session holds why it ended:
  `process-ended` (the agent process ended) or `hub-start-found-no-process` (the hub started and the process was
  already gone).
- **The join.** At `session-start`, the hook sends the process ids of its parent chain (nearest first, at most 8) to
  the hub (`agents/hook-session`). The hub joins the hook session to the nearest process that has a live bridge of the
  same kind. If no bridge is attached yet, the hook is not joined, and the hook prints `session-unjoined` in its log.
- **A clear and a compact.** `clear` makes the new hook session the only one of the agent. `resume` and `compact` add
  to the sessions that are there. The end of an old hook session after a `clear` changes nothing.
- **The end.** The hub watches the agent process, and its end makes the session `gone`. A restart of the hub reads the
  sessions from the file: a session whose process is gone ends with its reason, a live one waits for its bridge to
  attach again, and a gone row is removed.

The method is `agents/hook-session`, which only the hook calls. It never starts a hub.
