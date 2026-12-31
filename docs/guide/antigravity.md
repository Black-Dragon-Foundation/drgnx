# Antigravity CLI as an agent

drgnx can run Google's Antigravity CLI (`agy`) as an agent. `agy acp` is a native ACP server, so drgnx talks to it
directly and shows everything it sends.

## Profile

```toml
[agents.profiles.antigravity]
provider = "agy"
command = ["agy", "acp"]
```

- `provider = "agy"` is optional: drgnx finds the provider from a command named `agy` or `antigravity`.
- Add `--add-dir PATH` to the command to give the agent more folders. Add `--process-per-session` to run one `agy`
  process for each session. `--no-resume` starts `agy` without session resume.
- drgnx removes `--dangerously-skip-permissions` from the command. It never passes it.

## Sign in

On Linux, drgnx uses the Google sign-in that you already have. Run `agy` one time in a terminal and sign in. `agy` keeps
the sign-in in your system keyring (GNOME Keyring or KWallet). drgnx gives a session no way into the keyring: it starts
a small program of its own that gives `agy` that one entry and no other, and takes only a renewal of it. The keyring must
be unlocked. drgnx never reads the sign-in itself, and never opens a sign-in page for you.

> **Use Antigravity only in projects that you trust.** A command that Antigravity runs is in the same sandbox as
> Antigravity. Such a command can reach your Google sign-in, and a project's files can ask the agent to run one.

`/logout` in a drgnx session does not sign you out. Use `agy logout` in a terminal.

You can use a Gemini API key instead: put `env = ["GEMINI_API_KEY=YOUR_KEY"]` in the profile, in your own settings file
(`~/.config/drgnx/settings.toml`). drgnx gives the key to `agy` by its sign-in method `gemini-api-key` at each start. A session with a key gets no way to the keyring. The key is plain text in that file,
and the agent can read it. A Mac needs the key: the sign-in in the macOS Keychain does not work in drgnx.
`GOOGLE_API_KEY` and `GOOGLE_APPLICATION_CREDENTIALS` alone do not sign `agy` in, and drgnx says so.

drgnx has not tried either way with the real `agy`.

The session sees two entries of `~/.gemini/antigravity-cli`: `log` (it writes its logs there) and `installation_id`
(read only).

drgnx opens the network for `generativelanguage.googleapis.com:443`, `oauth2.googleapis.com:443` and
`daily-cloudcode-pa.googleapis.com:443` (the Antigravity model service). `agy` also tries some optional hosts
(`aicode.googleapis.com`, `www.googleapis.com`, `play.googleapis.com` and `lh3.googleusercontent.com`). drgnx refuses
them, and a prompt works without them. Each refusal shows as a `proxy-denied` event.

## Install

drgnx does not install `agy`. Install it as Google says. The hub looks for the program of the profile (`agy`) in the
folders of its `PATH`; a profile can also give its full path. When it is not there, "New agent" says that the agent is not
installed.

## Modes

`agy` has the modes `default`, `accept-edits`, `plan` and `auto`. drgnx switches only `default`.
The lock of `agy` is not proven: no source says how to make each tool ask the client. So:

- A chat session runs. It can only chat, in every preset, also in Autonomous: it reads, and it talks to its model. It
  changes no file, runs no command that changes something, uses no browser and takes no task. A worker or manager
  session is refused, and the refusal says why.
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

drgnx has no Gemini CLI provider. Antigravity CLI (`agy`) is the only Google agent it supports; use it for a personal
account. A profile whose command is `gemini` is not a known provider, so it gets no lock and no past-session history.
