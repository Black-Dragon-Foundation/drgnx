# Antigravity CLI as an agent

drgnx can run Google's Antigravity CLI (`agy`) as an agent. `agy acp` is a native ACP server, so drgnx talks to it
directly and shows everything it sends.

## Profile

```toml
[profiles.agy]
provider = "agy"
command = ["agy", "acp"]
```

- `provider = "agy"` is optional: drgnx finds the provider from a command named `agy` or `antigravity`.
- Add `--add-dir PATH` to the command to give the agent more folders. Add `--process-per-session` to run one `agy`
  process for each session. `--no-resume` starts `agy` without session resume.
- drgnx removes `--dangerously-skip-permissions` from the command. It never passes it.

## Sign in

Sign in yourself, outside drgnx: run `agy acp --login` once in a terminal, or set `GEMINI_API_KEY` (or Google
application default credentials) in the profile's environment. The hub never calls the agent's `authenticate`
method and never signs in for you. The agent's list of sign-in methods is in the session snapshot, field
`agent.authMethods`.

drgnx opens the network for `generativelanguage.googleapis.com:443` and `oauth2.googleapis.com:443`. The host of the
Antigravity service itself is not confirmed. If a sandboxed `agy` cannot reach it, add the host in the profile's
network setting.

## Modes

`agy` has the modes `default`, `accept-edits`, `plan` and `auto`. drgnx switches only `default`.
The lock of `agy` is not proven: no source says how to make each tool ask the client. So:

- A chat session runs. A worker or manager session is refused, and the refusal says why.
- A switch to another mode is refused with the allowed list (`default`).
- A mode the agent changes itself (`current_mode_update`) shows in the snapshot field `setup.modes.currentModeId`.

## Model and thinking level

The session options of `agy` are `model` and `thought_level` (Low to Max). Set them with `agents/config`. The
snapshot field `setup.configOptions` shows the options the agent reports, and updates when the agent changes them.

## What drgnx shows

drgnx shows every field `agy` sends, and drops none without a trace:

- Messages, thoughts, plans and tool calls (title, kind, status, content, locations, raw input and raw output) are
  entries of the session.
- The command list is the snapshot field `commands`. Title and other session facts are `info`. Usage and cost are `usage`.
- The agent's name, version and sign-in methods are `agent`. The opening answer's modes, models and options are `setup`.
- An update or request that drgnx does not know (a new ACP kind or an `_agy/*` extension) shows as a notice entry
  with its method and its JSON.

## Gemini CLI

Since 2026-06-18, Gemini CLI no longer serves personal Google accounts. Use `agy` for a personal account.
