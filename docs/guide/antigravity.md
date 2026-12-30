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

Sign in yourself, outside drgnx: run `agy` once in a terminal and sign in, or set `GEMINI_API_KEY` (or Google
application default credentials) in the profile's environment. The hub never calls the agent's `authenticate`
method and never signs in for you. The agent's list of sign-in methods is in the session snapshot, field
`agent.authMethods`.

`agy` keeps a Google sign-in in your system keychain (the Secret Service: GNOME Keyring or KWallet), not in a file.
On Linux, each `agy` session gets its own keychain bus: drgnx starts `xdg-dbus-proxy` for the session, and the proxy
lets the session reach the keychain service only. The session cannot reach systemd or any other service on your
session bus. The bus stops when the session stops.

- Install `xdg-dbus-proxy` (Fedora, Debian and Ubuntu: the package `xdg-dbus-proxy`). If it is missing, drgnx refuses
  to start the session and says why.
- The session sees two entries of `~/.gemini/antigravity-cli`: `log` (it writes its logs there) and `installation_id`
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

drgnx has no Gemini CLI provider. Antigravity CLI (`agy`) is the only Google agent it supports; use it for a personal
account. A profile whose command is `gemini` is not a known provider, so it gets no lock and no past-session history.
