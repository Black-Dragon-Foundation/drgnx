# Places

**The rule.** Where the system expects a file comes from `stig::places`. This covers a man folder, a shell's completion
folder, a shell's start file, a system bin folder, a desktop-file folder, the icon folder, the Jupyter kernel folders,
the Vulkan ICD folders, the fontconfig cache and a browser's folder. Outside `stig`, no code writes the name of such a
place in a string.

**Doing it right.**

```rust
let answers = draugr::places::probe();          // run once, in a command the user runs; never in the hub
let places = stig::places::Places::resolve(&answers, stig::places::system(), &stig::Env::process());
for dir in places.get(stig::places::Place::ManDir) { /* ... */ }
let git = draugr::places::trusted_program("git")?;
```

- **Ask the system, do not guess.** `stig::places::PROBES` lists the questions: `manpath`, the user's own zsh
  (`print -l $fpath`), `pkg-config --variable=completionsdir bash-completion` and fish's vendor completion folders.
  `draugr::places` runs them (each with a limit of two seconds). `stig` cannot depend on `draugr`, so `stig` owns the
  list, the parsers (`parse_probe`) and the fallback table, and `draugr` runs the processes.
- **A per-system table is only the fallback.** `fallback(system, place)` answers when a probe has no answer: the program
  is missing, it failed, or its answer holds no absolute path. Example: on Fedora, `pkg-config` has no answer for
  bash-completion (its `.pc` file is in the `-devel` package), so the fallback folder is used. The systems are Fedora,
  openSUSE, Debian, Ubuntu, Arch, NixOS, other Linux, and macOS on Apple silicon and on Intel.
- **One parser of `os-release`.** `os_release()` follows the `/etc/os-release` link, then `usr/lib/os-release`.
  `system()` maps `ID` and then each word of `ID_LIKE` to a `System`.
- **A trusted program is found in a system bin folder only.** `draugr::places::trusted_program(name)` looks in
  `Places::get(SystemBin)` and never in `PATH`. The file must be a regular file owned by root and not writable by group
  or others, in folders that only root can change (`eitri::trusted_program`). A `git` that a user plants first in
  `PATH` is never used.
- **Windows: shape only.** A place is a kind and a path. No Unix-only type is in the API, and no rc-line format. A Windows
  backend can come later. Version 1 builds no Windows code.

**Enforced by:** the scan rule `no-system-place`: a string literal that starts with `/usr/`, `/etc/`, `/opt/`,
`/Library/` or `/run/current-system`, or that names `.zshrc`, `.bashrc`, `fpath`, `hicolor` or `share/applications`, is
refused outside `stig`, in code and in tests. The rule is enforced on a crate marked `places` in `standards.toml`. The
other crates list their sites with a count until the places audit moves each one. Owner: `stig`. Conformance:
`crates/std/stig/tests/places.rs`.

**Why.** A path that is right on Fedora is wrong on NixOS, on macOS and on an Intel Mac. The audit of 2026-12-08 found
32 such sites. With one owner, a new system is one change in one table.
