//! The local machine's toolchain, as the hub's own local jobs see it: the stamp of the tools' versions that joins a
//! result's facts, and the tool variables a session's sandbox keeps. A container job's toolchain is its image's (a
//! preset names its tools); these two read this machine's. This file is a named plugin of the agnosticism lint
//! (`vordr/tests/agnostic.rs`), so no other file of the layer names a tool.

use std::sync::OnceLock;

/// The Emacs build and the Rust toolchain on this machine (`emacs`, `rustc`, `cargo` `--version`'s first lines, `none`
/// for one that is missing), read once: as `core/drgnx-affected.el`'s stamp.
pub fn env_stamp() -> &'static str {
    static STAMP: OnceLock<String> = OnceLock::new();
    STAMP.get_or_init(|| {
        let tool = |p: &str| {
            crate::proc::Command::new(p)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .map(|l| l.trim().to_string())
                })
                .unwrap_or_else(|| "none".into())
        };
        [tool("emacs"), tool("rustc"), tool("cargo")].join("\n")
    })
}

/// The variables a session's job keeps inside its sandbox: the tool paths, nothing else of the hub's.
pub(super) const TOOL_VARS: [&str; 5] = ["PATH", "LANG", "TERM", "CARGO_HOME", "RUSTUP_HOME"];

/// The environment a session's job gets inside its sandbox: [`TOOL_VARS`] as SHELL has them, nothing else of the hub's.
pub(super) fn tool_env(shell: &crate::shell_env::ShellEnv) -> Vec<(String, String)> {
    TOOL_VARS
        .iter()
        .filter_map(|k| {
            shell
                .var_os(k)
                .and_then(|v| v.into_string().ok())
                .map(|v| (k.to_string(), v))
        })
        .collect()
}
