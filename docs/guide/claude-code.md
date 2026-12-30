# Claude Code in drgnx

drgnx runs Anthropic's Claude Code through the program `claude-agent-acp`, as an agent with the provider `claude`. The
built-in profile `claude` uses it with your own sign-in or API key. Other built-in profiles run it on another service, with
the key of that service: `claude (OpenRouter)` and `claude (Ollama)`, for example.

## Sign in

drgnx does not sign Claude Code in. It uses the sign-in that Claude Code keeps in `~/.claude` (or in the folder that
`CLAUDE_CONFIG_DIR` names).

1. Start `claude` in a terminal, outside drgnx, and sign in there.
2. In the Agents panel, start the agent again. Your message is still in the field.

When Claude Code says that a login expired, do the same: sign in again in a terminal, then go on in the panel.

A profile with an `ai` chain, such as `claude (OpenRouter)`, needs no sign-in to Claude. It uses the key of its service.

## Install

drgnx does not install Claude Code or `claude-agent-acp`. Install them as their makers say. The hub looks for
`claude-agent-acp` in the folders of the `PATH` of your login shell. When it is not there and `claude` is, "New agent"
says that drgnx needs `claude-agent-acp` to talk to Claude.

If the program is in another folder, give a profile its full path:

```toml
[agents.profiles.claude-here]
provider = "claude"
command = ["/full/path/to/claude-agent-acp"]
```

Then open "New agent" again. The list of agents is read each time.
