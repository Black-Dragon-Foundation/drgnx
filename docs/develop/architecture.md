# Architecture overview

drgnx is a native editor written in Rust. One Cargo workspace holds the whole product, in layers that depend only
downward:

1. **`crates/std/`**: one crate per cross-cutting standard (errors, output, paths, time, files, processes,
   concurrency, secrets, commands, keys, settings, UI tokens, test harness). The owner crate is the only way to do its
   concern; `cargo xtask standards` refuses any other way ([standards](standards/README.md)).
2. **`crates/core/`**: text and models (`hlidskjalf`, `rodd`): the buffer model, row fitting and the face table.
3. **`crates/hub/`**: the hub and its services. The hub (crate `holl`, run by the binary `ratatoskr`) is the one owner of the state that outlives a
   window: projects, sessions, search ([Hrafn](hrafn-index.md)), the stores, the job runners, the agents and the
   sandbox. Clients talk to it over the wire methods that `runstav` registers ([the hub](hub.md)).
4. **`crates/ui/`**: drawing, the windowing shell, views and the UI kit (`glitnir`, `skel`, `sja`, `ritari`, `smidja`,
   `tafl`). The app is a client of the hub, like any other client.
5. **`crates/ext/`**: the extension API and its hosts (`mal`, `sattr`); extensions are written in Luau.
6. **`app/`**: the editor binary.

Two rules shape every layer:

- **The command registry** (`bod`): one registry entry per command, with a doc, generates menus, the palette, key sheets
  and the docs. Key profiles (VS Code, Emacs, Vim, and `keys.toml`) give the commands their keys ([keys](standards/keys.md)).
- **One owner, one writer** for every entity with a lifecycle ([standards: state](standards/state.md)): a rendered doc or a
  cache is never a second truth.

User configuration lives in `~/.config/drgnx` (`settings.toml`, `keys.toml`, `init.luau`), never inside the checkout.
