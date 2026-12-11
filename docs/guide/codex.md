# Codex in drgnx

drgnx runs OpenAI's Codex through codex-acp, as an agent with the provider `codex`. A Codex profile is one of two
kinds. The kind decides which sign-in Codex uses, where its files are, and whether a job may use the profile.

## A gateway profile

A Codex profile with an `ai` chain is a gateway profile. Its requests go through drgnx's gateway, with your provider
key, and never to OpenAI or ChatGPT directly:

```toml
[agents.profiles.codex-gw]
provider = "codex"
ai = "codex-openrouter"
model = "openai/gpt-5.2-codex"
```

- **Sign-in.** At each start drgnx signs Codex in through the gateway, with a token for that session only. The token
  stops when the session stops. You do not sign in, and drgnx never reads `~/.codex`.
- **Wire.** Codex speaks OpenAI's Responses API. The gateway sends its requests only to the providers of the chain that
  speak it: OpenRouter does. A chain with no such provider refuses the request with that reason.
- **Files.** Codex's home is drgnx's own folder, `agents/codex` in the hub's state folder, not `~/.codex`. Each session
  has its own copy of that folder: what Codex writes there (its log, its sessions) goes when the session ends. This
  needs the full sandbox (bubblewrap on Linux). Where drgnx has only the reduced sandbox, or on macOS, the session does
  not start, and drgnx tells you why.
- **Network.** The session reaches the gateway only, not an OpenAI or ChatGPT host.
- **Jobs.** A job may use a gateway profile.

Without a `model`, `codex-openrouter` follows the model of the `agent` role, as `claude-openrouter` does.

## A user-login profile

A Codex profile with no `ai` chain, or with `login = "user"`, uses your own ChatGPT sign-in in `~/.codex`:

```toml
[agents.profiles.codex-me]
provider = "codex"
login = "user"
```

- It is for your own chats only. **A job never runs on it**: a job's session on a user-login profile is refused at
  start ("a job never runs on your ChatGPT sign-in: use a gateway Codex profile").
- drgnx does not sign Codex in. Sign in with Codex itself.

## Where codex-acp comes from

drgnx runs a pinned codex-acp on a pinned Node, both checked against their digests
([develop/agent-tools.md](../develop/agent-tools.md)). The pin must offer the gateway sign-in: a codex-acp that does
not is refused at start, with its version.
