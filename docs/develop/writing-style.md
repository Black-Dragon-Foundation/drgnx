# Writing style: how the text reaches an agent

User page: [guide/writing-style.md](../guide/writing-style.md).

## Where the parts are

- `hattr::styles`: the style files (`settings/styles/*.md` shipped, `<config>/styles/<name>.md` the user's), the parser
  (front matter, 16 KiB, no `{{`) and `resolve`. The setting `ai.writing-style` is a `RUNTIME` entry. Its decoder
  (`overrides::from_json`) is pure and takes any name. `check_style` checks the name against the styles that exist (it
  lists the user's folder, so it takes the blocking token). It runs where the store already blocks: `Settings::set_level`
  (`settings/set`), `config/settings` (`check_set_styles`, on the FS class) and the read of the files (`load::reload`,
  which adds a problem of the file at the setting's line). It is in `PER_PROJECT` and in the trust table as class A.
- `las::LaunchPlan::with_style`: the one function that puts the text into a launch plan, per provider. It returns the plan
  and a `StyleApplied` (the style's name, the way, the connection's text and fallback, and whether subagents get it).
- `hermod::Conn::set_style`: the connection's standing text. It goes into `session/new`, `session/load`, `session/resume`
  and `session/fork` as the ACP `systemPrompt` (`mode: append`) when `initialize` advertises
  `sessionCapabilities.systemPrompt`. Else the fallback chosen by `las` applies: `_meta.systemPrompt.append` (Claude) or a
  block before the session's first prompt. `style_route()` tells which way the connection took.
- `einherjar::session::spawn`: `resolve_style` (the session's `style`, else the setting for the project), `prepare` (calls
  `with_style` after `with_locks`) and `launch_steps` (calls `set_style` after `initialize`). The session's own `style` is
  in its notes (`meta.style`), so a resume resolves it again.
- `runstav`: `StartParams.style` and `Snapshot.style` (`SessionStyle`).

## Rules

- The text goes into no file in a project and into none of the user's own instruction files.
- Codex's `developer_instructions` is not used: the spawn is made before `initialize`, so the hub cannot know there if
  the adapter has `systemPrompt`. The first-prompt block is the fallback.
- The mock personalities (`ratatoskr-mock acp`) log what they got as a `style` line. `--system-prompt` makes the Claude and
  Codex personalities advertise the field. The rows are in `test/conformance/style/`.
