# Kimi Code in drgnx

drgnx runs Moonshot's Kimi Code (`kimi acp`) as an agent with the provider `kimi`. A Kimi Code profile is one of two
kinds. The kind decides which sign-in Kimi Code uses, and whether a job may use the profile.

## Install

drgnx does not install Kimi Code. Install it as Moonshot says. The hub looks for the program `kimi` in the folders of its
`PATH`; a profile can also give its full path. When it is not there, "New agent" says that the agent is not installed.

## A gateway profile

The built-in profile `kimi` has an `ai` chain (`kimi-moonshot`). Its requests go through drgnx's gateway, with your
Moonshot key (`MOONSHOT_API_KEY`), and Kimi Code never sees your own sign-in. A job may use it.

## A profile on your own sign-in

A Kimi Code profile with `login = "user"` and no `ai` chain uses your own Kimi Code sign-in (`/login` in Kimi Code, kept
in `~/.kimi-code/credentials`). Add it to your settings:

```toml
[agents.profiles.kimi-me]
provider = "kimi"
login = "user"
command = ["kimi", "acp"]
```

- **For your own chats only.** A job never runs on it: a job's session on this profile is refused at start ("a job never
  runs on your Kimi Code sign-in: use a gateway Kimi profile").
- **No sign-in by drgnx.** drgnx does not sign Kimi Code in. Sign in with Kimi Code itself first. With no
  `~/.kimi-code/credentials` folder the session does not start, and drgnx tells you why.
- **Files.** Kimi Code's home in the session is drgnx's own folder, `agents/kimi-code-user` in the hub's state folder, with
  its own root for each session: what Kimi Code writes there (its session index, its cache, its log) goes when the
  session ends. Of your own `~/.kimi-code`, the session sees one folder, `credentials`, read-write (Kimi Code
  refreshes its token in place). It does not see your `AGENTS.md`, `mcp.json`, skills, plugins, hooks or history. This
  needs the full sandbox (bubblewrap on Linux). Where drgnx has only the reduced sandbox, or on macOS, the session does
  not start, and drgnx tells you why.
- **Config.** drgnx writes the session's `config.toml`. It holds drgnx's own rules, and from your file only the sign-in:
  your `default_model`, each provider that has an `oauth` table (never its `api_key`), and those providers' models.
  Your other providers, their keys and your hooks are not in it.
- **Network.** The session reaches Kimi's model service (`api.kimi.com`) and its sign-in host (`auth.kimi.com`), and
  your `agents.net-hosts` tier. It does not reach another model host.
