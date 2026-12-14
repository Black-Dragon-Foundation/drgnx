# drgnx's folders

drgnx keeps its files in five folders. Each follows the XDG variables; without them it is the XDG default under your
home folder.

| Folder | Where (default profile) | What is in it |
|---|---|---|
| config | `$XDG_CONFIG_HOME/drgnx` (`~/.config/drgnx`) | your settings (`settings.toml`, `machine.toml`), keys, the chrome you changed |
| state | `$XDG_STATE_HOME/drgnx` (`~/.local/state/drgnx`) | logs, history, sessions, the recent projects, the render plan's calibration |
| cache | `$XDG_CACHE_HOME/drgnx` (`~/.cache/drgnx`) | what can be made again; the GPU driver's shader cache is `driver/` in it |
| data | `$XDG_DATA_HOME/drgnx` (`~/.local/share/drgnx`) | what drgnx installs: the program's versions, packs, grammars, models, the stores |
| runtime | `$XDG_RUNTIME_DIR/drgnx` | sockets and locks for this login |

- **A profile** other than the default adds its name under each folder: `drgnx --profile dev` (or `DRGNX_PROFILE=dev`)
  uses `~/.config/drgnx/dev` and so on, so a development build never touches your own files.
- `DRGNX_CONFIG_DIR` and `DRGNX_DATA_DIR` (absolute paths) name the config and the data folder themselves.
- **The GPU driver's cache.** When drgnx draws on the GPU, the driver (Mesa) keeps the shaders it compiled. drgnx sets
  `MESA_SHADER_CACHE_DIR` to `driver/` in its cache folder when it starts, so nothing goes to
  `~/.cache/mesa_shader_cache`. When you set `MESA_SHADER_CACHE_DIR` yourself, your value wins.
- **The font cache.** fontconfig keeps a cache of the fonts it scanned. drgnx starts fontconfig with the system's
  configuration and its own cache folder first, so a cache that fontconfig must write goes to `fontconfig/` in the cache
  folder, never to `~/.cache/fontconfig`. The system's own cache folders are still read.
- The `render.gpu` setting (`auto`, `never`, `always`) says when drgnx draws on the GPU; a change applies from the next
  frame.
