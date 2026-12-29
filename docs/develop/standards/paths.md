# Paths

**The rule.** The editor's directories come from `stig`: `config()`, `state()`, `cache()`, `data()`, `runtime()`. No
other code reads `HOME`, an `XDG_` variable or `std::env::home_dir`.

**Doing it right.**

```rust
let keys = stig::config().join("keys.toml");
let log_dir = stig::state().join("log");
```

- Each comes from XDG (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_RUNTIME_DIR`), else
  the XDG default under `HOME`, then `drgnx`, then the profile when it is not the default: `DRGNX_PROFILE=dev` gives
  `~/.config/drgnx/dev`. An unknown profile is refused, never read as the default. A relative XDG value is ignored.
- `DRGNX_CONFIG_DIR` and `DRGNX_DATA_DIR` (absolute) name the config and data folder itself, as they are: no `drgnx` and
  no profile under them (a test hub, a relocated store). A relative value is ignored. The hub's own path rules
  (`runstav::paths`, over an environment given as a value) are `stig::Dirs::from_lookup` and nothing else.
- A Wayland client finds its compositor's socket in the system's runtime directory, which is not `stig::runtime()`:
  `stig::system_runtime_dir()` (a relative `XDG_RUNTIME_DIR` is ignored), and `stig::SYSTEM_RUNTIME_VAR` names the
  variable for a child that is pointed at another one. `stig::SYSTEM_DATA_DIRS_VAR` and `stig::SYSTEM_CONFIG_DIRS_VAR`
  name the system's search paths for a tool (a Jupyter kernel) that finds what other programs installed.
- `stig::DESKTOP_VAR` names the variable that has the name of the desktop. Read it with `stig::var`, and only for words
  that the user sees: it decides nothing.
- `stig::profile()` is the profile in use, and `Profile::name()` its name. `--profile` sets no variable of the process, so
  code that hands an environment to another part (the hub link) calls `Env::with_profile(stig::profile())` on it: the
  folders that part reads are then the profile's, as `stig::config()` and the others are.
- A test never resolves the real directories: `raun::Sandbox` calls `stig::init_for_test(temp)`, and every directory
  is under the temp root with the `test` profile.
- `Dirs::from_lookup` resolves from any environment, for code that must answer for another one.
- The GPU driver's shader cache: the editor's `main` calls `stig::own_driver_cache()` once, after the profile is chosen
  and before any thread starts. It sets `stig::DRIVER_CACHE_VAR` (`MESA_SHADER_CACHE_DIR`) to `driver/` in `cache()`,
  unless the user set it (`driver_cache_from` decides, over any environment). It is `unsafe`: it changes the process's
  environment, which only a single-threaded process may do.

**The process environment.** No code but `stig` calls `std::env::var`, `var_os`, `vars`, `vars_os`, `set_var` or
`remove_var`.

- To read one variable: `stig::var(name)` (text; None when it is not set or not UTF-8) or `stig::var_os(name)` (the
  value as the system holds it). `stig::vars()` lists them all. Each call reads the process environment now: there is
  no cache. Code that already has an `Env` (or a profile) uses `Env::get`, and `Env::process()` makes one from the
  process.
- To find a program: `Env::find_program(b, name)`, over that environment's own `PATH` (an empty entry is `.`).
- A process never changes its own environment. A test sets the environment of the child that it starts (the `env` of the
  `Spec`), or uses `raun`'s sandbox. Only `stig::own_driver_cache` sets a variable, once, before any thread starts.
- A build script reads cargo's variables with `stig::var` too (`stig` is a build-dependency).
- `env!` and `option_env!` read the compile-time environment and stay as they are.

**Enforced by:** clippy's `disallowed-methods` on `std::env::home_dir` and the six `std::env` functions above, and the scan rule `no-env-home` (a string
literal `"HOME"` or `"XDG_…"`). Owner: `stig`. Conformance: `crates/std/stig/tests/conformance.rs`.

**Why.** A dev build or a test that resolved the user's real folders has overwritten real work before. One resolver,
with the profile in the path, makes that impossible by construction.
