# Writing style

A writing style is a text that tells an agent how to write its prose. drgnx gives the text to every agent it starts, so
all replies, commit messages, documents and notes use one style. The first style is `ste100` (ASD-STE100 Simplified
Technical English).

A style changes prose only. Code, code comments, commands, identifiers, paths, error text and quoted words stay as they are.

## Choose a style

Set `ai.writing-style` to the name of a style. An empty value (the default) means no style, and then drgnx adds no text.

```toml
[ai]
writing-style = "ste100"
```

- The setting works in your user file and in a project file (`.drgnx/settings.toml`). A repository may set it, because it
  only chooses among styles that exist and adds no text.
- A name that no style has is refused when you set it (`settings set`, the editor's settings). The message lists the
  names that exist. When you write such a name in your settings file by hand, the hub shows a problem of that file at its
  line, and a session that starts with that name is refused.
- One session can use another style, or none. Give `style` to `agents/start`: a name, or `""` for no style. When you give
  none, the setting decides.

The style applies to **new** sessions. A session that is already running keeps the style it started with. A session that
you resume starts a new agent process, and that process reads the setting again (or the session's own `style`).

## Your own styles

Put a Markdown file in the `styles` folder of your config folder: `<config>/styles/<name>.md`.

```markdown
---
name: plain
description: Short, plain words
---

Write short sentences. Use plain words.
```

- The front matter must have `name`, the same as the file name. The name is lower case letters, digits and `-`, up to 40 characters.
- The text must not be empty, must be at most 16 KiB, and must not contain `{{`.
- A file with the name of a shipped style (for example `ste100.md`) replaces it.

## How each agent gets the text

| Agent | Way | What the session reports |
|---|---|---|
| Claude Code | The ACP `systemPrompt` field when the adapter advertises it, else `_meta.systemPrompt`. The text also goes to its subagents (`extraArgs`). | `system-prompt` or `meta` |
| Codex | The ACP `systemPrompt` field when the adapter advertises it, else a block before the first prompt. | `system-prompt` or `first-prompt` |
| Kimi Code | A read-only `AGENTS.md` in its hub-owned home. | `file` |
| DeepSeek Harness | `personaSuffix` in its boot overlay. | `overlay` |
| Antigravity CLI | A read-only global rule file with `trigger: always_on`, bound inside its sandbox only. | `file` |
| Other agents | A block before the first prompt. | `first-prompt` |

drgnx never writes into your project and never edits your own instruction files (`~/.claude`, `~/.gemini`, `AGENTS.md`).

The session snapshot (`agents/list` and `agents/get`) has a `style` field: `{name, via, subagents}`. It is absent when the
session has no style.

API roles: the editor puts the style into the system message of a `chat` request. It asks the hub with `config/style`
(`{project?}`), and the hub answers `{name, text}` for the style in effect, or `{}` when there is none. The `edit`,
`complete` and `embed` roles get no style.

Claude Code records its system prompt on its first request and keeps it after a resume until the next compaction. A resumed
Claude Code session can run an older style than the setting.
