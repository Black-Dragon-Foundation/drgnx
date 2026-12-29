//! What the search's process is given, beside what each service gets (docs/develop/hub.md, "Services"): the closed list.
//! Each name comes from the code that reads it.

use super::{engine, engine_pick, reads};
use bifrost::upstream::{CERT_VARS, PROXY_VARS};
use hrafn::GIT_CONFIG_VARS;

/// The variables of the hub's environment, by name: where the user's git settings are, which GPUs may be used, where the
/// machine's certificates are, and the grammars that a test run built beforehand.
///
/// No other variable of git crosses. `GIT_DIR` and its like point at one repository, and the search has many;
/// `GIT_CONFIG_COUNT` with its values can hold a token.
pub const ENV: &[&str] = &[
    GIT_CONFIG_VARS[0],
    GIT_CONFIG_VARS[1],
    GIT_CONFIG_VARS[2],
    engine_pick::VISIBLE_VARS[0],
    engine_pick::VISIBLE_VARS[1],
    engine_pick::VISIBLE_VARS[2],
    CERT_VARS[0],
    CERT_VARS[1],
    "DRGNX_PACK_LOCK",
    "DRGNX_PACK_GRAMMARS",
    #[cfg(feature = "test-hooks")]
    "DRGNX_TEST_SYS",
    #[cfg(feature = "test-hooks")]
    "DRGNX_TEST_POWER_ROOT",
    #[cfg(feature = "test-hooks")]
    "DRGNX_TEST_GIT",
    #[cfg(feature = "test-hooks")]
    "DRGNX_TEST_DISK_NEVER_MOVED",
];

/// The variables by their prefix: those of the GPU drivers and of the engine that it starts, whose names are no fixed set.
pub const ENV_PREFIXES: &[&str] = engine::ENV_PREFIXES;

/// The settings that it reads.
pub const SETTINGS: &[&str] = reads::NAMES;

/// The variables that can hold a password: they cross as secrets, never in the environment of a process.
pub const SECRETS: &[&str] = PROXY_VARS;

/// The hub's stores whose changes it follows: the overlays of the sessions, and the records whose anchors name files.
pub const FOLLOWS: &[&str] = &[straumr::STREAMS, urdr::graph::publish::STORE];
