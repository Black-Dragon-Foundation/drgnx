//! The arguments of `sandbox check` and `sandbox run` (the command line's parser is the hub's `cli`).

use std::path::PathBuf;

/// `sandbox check`'s arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct SandboxCheckArgs {
    pub json: bool,
    pub tier: gleipnir::Tier,
    /// `--bwrap PATH` (test-hooks only): the only bwrap looked at, held to the same rules.
    pub bwrap: Option<PathBuf>,
}

/// `sandbox run`'s arguments (test-hooks only).
#[cfg(feature = "test-hooks")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxRunArgs {
    /// The spec, as `gleipnir::Spec` JSON.
    pub spec: PathBuf,
    /// Where `{"refused", "layers", "exit"}` is written.
    pub result: PathBuf,
    pub tier: gleipnir::Tier,
    pub bwrap: Option<PathBuf>,
    /// Write `opened\n` here once the sources are opened, then wait for one line back.
    pub pause_before_spawn: Option<PathBuf>,
    pub landlock_omit: Vec<PathBuf>,
    pub landlock_abi_cap: Option<u8>,
    /// `--settings-guards`: close your config files and pin the write roots' settings files, as a job will
    /// (`crate::sandbox_settings`).
    pub settings_guards: bool,
    /// `--browser-probe ARG`, one per argument: the browser host's argv in place of the plan's, so the escape probe
    /// runs under the browser layer (the spec has a `browser`; the run makes the socketpair and holds the hub's end).
    pub browser_probe: Vec<String>,
    pub command: Vec<String>,
}
