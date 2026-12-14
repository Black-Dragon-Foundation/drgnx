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

## Handles and the seen ledger

A **handle** names a range of a file's text: `H:src/a.rs:3-42@0123456789ab` (a range), or
`H:src/a.rs#alpha:3-42@0123456789ab` (a definition). The numbers are the first and the last line, and the last part is
the first 12 hex characters of the SHA-256 of the range's bytes. Every hit of a `code` answer (`search`, `symbols`,
`outline`, `usages`) ends with its handle, and `code op=read args={handle}` reads that range.

The hub keeps what it sent to each agent, the **seen ledger** (the agent's key and one row for each range sent, with the
call that sent it and the text). It answers a read with it:

- **A range the agent was sent and that did not change** answers one line: `3-42 unchanged since call 1 (H:…); read
  fresh=true for the text`. The agent's context may have dropped the old answer with no sign, so every such line names
  the way back. `fresh=true` answers the full text, and the hub then forgets what it sent up to that call.
- **A range that changed** answers the diff (`@@ -A,B +C,D @@`, `-` and `+` lines, no context lines) and the new handle.
  When the old text is gone from the store, the answer is the full text, never a partial diff.
- **A range that overlaps in part** answers each part as above: `30-50 unchanged since call 1 (H:…)`, then the rest in full.
- **A read that names no lines and no symbol** answers at most 100 lines, and the last line says `more: lines 101-300`.
- **A range sent `workbench.seen-max-calls` calls ago or more** (default 40) is sent in full again.

A `clear` or a compaction of the agent's context empties its ledger, and so does the end of the agent process. A hub restart
keeps the ledger; a power loss may drop the last rows, and the text is then sent in full again.
