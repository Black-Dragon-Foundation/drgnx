# Platform

**The rule.** A fact about the operating system is read in one place, a platform module. Every other file of a crate
marked `platform` in `standards.toml` is the same on every system: it asks the platform and gets an answer, or a typed
"not available" with a reason. It never tests the system itself.

**What counts.** A condition on the system: `target_os`, `target_family`, `target_vendor`, `unix` and `windows`, in
`#[cfg(..)]`, in `#[cfg_attr(..)]` and in `cfg!(..)`, also inside `all`, `any` and `not`. Moving a test from
`cfg(target_os = "linux")` to `cfg(unix)` does not pass it. `cfg(test)`, `feature` and `target_arch` are not read.

**Also counted** (the condition is not the only way to know the system): a string that is a path under `/proc` or `/sys`,
and a name of D-Bus (`zbus`), of inotify or of netlink. A line of documentation may name them.

**A platform module** is a file under a folder named `linux`, `darwin` or `platform`, or a file with one of those names.
The path is the whole definition: no table lists a site, so no site can be an exception. Two lines that only pick a
module are allowed outside them: a `mod name;` line in any file (`#[cfg(target_os = "linux")] mod linux;`) and a `use`
line of a `mod.rs` or `lib.rs` (`#[cfg(target_os = "macos")] pub use darwin::*;`). A module with a body is code.

**Doing it right.**

- A feature that one system has and another lacks is one function of the platform, with one answer per system. The
  system that lacks it returns a typed error (`villa::Error::unavailable(reason)`) or a typed absence the caller must
  handle (`None`, `false` in a fact the hub reads), never an empty success.
- A trait that a platform implements (`serve::platform::Platform`) has no default body for a feature a system may lack:
  each platform says its own answer, so a new platform cannot inherit a silent one.
- Tests follow the rule. A test that needs Linux is in a file under a platform folder, or it calls the platform and
  asserts the typed "not available" it gets elsewhere. `cfg(test)` modules have no exception.
- Code that is the same on every system and holds no condition (the parsers, `result.json`, the phases) is in a neutral
  module, not in `linux/` (in `sleipnir`, `jobs`).

**Enforced by:** the rule `platform-boundary`, on a crate marked `platform` in `standards.toml`. A crate not marked is
not read by it. A crate is marked when it has no finding, and is never unmarked. Owner: `sleipnir`. Conformance:
`xtask/tests/standards.rs`.

**Why.** The runner's decisions are the same everywhere and its machine facts are not. A condition spread over the
neutral code is a silent fallback waiting for the next system, and nothing checks that the other system still builds.
The `clippy-macos` check stage type-checks the Mac code on the desktop, and this rule keeps that code in one place.
