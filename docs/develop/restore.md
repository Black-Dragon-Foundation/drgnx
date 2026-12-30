# drgnx opens as it was left

How the editor remembers its window, its tabs and your places in them, and how it brings them back.

## One editor

One editor process runs for each state folder, and each profile has a state folder of its own (`app/src/single.rs`).

- The editor holds the lock `<state>/windows/lock` until it ends. The same lock lets it be the one writer of the remembered
  places.
- It listens on `editor-HASH.sock`, beside the hub's socket (`runstav::paths::editor_socket`). HASH comes from the state folder.
- A second start finds the lock taken. It makes its path full, writes one line of JSON on the socket (`runstav::editor::Call`)
  and waits for the line `taken`. With `--wait` it stays for the line `closed`, which comes when the tab of its file is gone
  and no file is being written.
- The number `call` in the line is the form of the call. An editor that does not know the number answers `no`.
- Between the lock and the first `listen`, a start holds the *door*: the lock file beside the socket. So a start that finds
  the lock taken always finds the socket too, and two starts at the same moment need no clock.
- An editor that is killed lets the lock go. A start that asked it and got no answer waits for the lock and is the next
  editor.
- The one limit is 5 seconds for an editor that has the lock and says nothing. No event tells that a program hangs.

`App::run_calls` does what the calls ask, in the turn. A path that needs a project waits for the open before it, so two calls
at one time both get their path.
