//! The local machine's toolchain, as the hub's own local jobs see it: the stamp of the tools' versions that joins a
//! result's facts, and the tool variables a session's sandbox keeps. A container job's toolchain is its image's (a
//! preset names its tools); these two read this machine's. This file is a named plugin of the agnosticism lint
//! (`vordr/tests/agnostic.rs`), so no other file of the layer names a tool.

use std::path::Path;

/// The Rust toolchain on this machine (`rustc` and `cargo` `--version`'s first lines, `none` for one that is missing).
/// Read at each call, never kept: a toolchain that changes under a running hub (an update, a switch) gives a new stamp
/// at once, so no result is kept as fresh under the old one (fresh over cached; no cache until a measurement asks).
/// It runs the tools and waits for them: a task of the hub reads it through [`env_stamp_ready`].
pub fn env_stamp(b: &saman::Blocking) -> String {
    stamp_of(b, &[Path::new("rustc"), Path::new("cargo")])
}

/// The stamp of TOOLS: the first line of each one's `--version`, a line each.
fn stamp_of(b: &saman::Blocking, tools: &[&Path]) -> String {
    let tool = |p: &Path| {
        crate::proc::Command::new(p)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output(b)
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
    tools.iter().map(|p| tool(p)).collect::<Vec<_>>().join("\n")
}

/// [`env_stamp`] for a task of the hub: it runs the tools and waits for them, so it runs on a blocking thread, never on
/// a worker.
pub async fn env_stamp_ready() -> String {
    crate::clock::blocking(move |b| env_stamp(b))
        .await
        .unwrap_or_else(|_| "none\nnone".into())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // the tools of the first read run off the runtime: a task of the one-thread runtime goes on while they run. Each
    // test is its own process (nextest), so this read is the first one.
    #[test]
    fn the_first_read_of_the_stamp_does_not_hold_the_runtime() {
        saman::block_on_current(async {
            let ticks = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (t, s) = (ticks.clone(), stop.clone());
            let ticker = saman::spawn("test-stamp-ticker", async move {
                while !s.load(Ordering::Acquire) {
                    t.fetch_add(1, Ordering::AcqRel);
                    tokio::task::yield_now().await;
                }
            });
            let stamp = env_stamp_ready().await;
            let during = ticks.load(Ordering::Acquire);
            stop.store(true, Ordering::Release);
            ticker.await.unwrap();
            assert_eq!(stamp.lines().count(), 2, "{stamp}");
            assert!(
                !stamp.contains("emacs"),
                "the stamp names no editor: {stamp}"
            );
            assert!(
                during > 0,
                "the runtime's tasks stood still while the tools ran"
            );
        })
    }

    // the stamp follows the tools: the same path, a toolchain that changed under it, a new stamp (and a tool that is
    // gone reads `none`)
    #[test]
    fn a_changed_toolchain_gives_a_new_stamp() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let rustc = d.path().join("rustc");
            let cargo = d.path().join("cargo");
            let script = |v: &str| format!("#!/bin/sh\necho '{v}'\necho second line\n");
            hlaup::write(&rustc, script("rustc 1.95.0")).unwrap();
            hlaup::write(&cargo, script("cargo 1.95.0")).unwrap();
            let tools = [rustc.as_path(), cargo.as_path()];
            let before = stamp_of(b, &tools);
            assert_eq!(before, "rustc 1.95.0\ncargo 1.95.0");
            hlaup::write(&rustc, script("rustc 1.96.0")).unwrap();
            let after = stamp_of(b, &tools);
            assert_eq!(after, "rustc 1.96.0\ncargo 1.95.0");
            assert_ne!(before, after);
            let gone = stamp_of(b, &[d.path().join("none").as_path(), cargo.as_path()]);
            assert_eq!(gone, "none\ncargo 1.95.0");
        })
        .unwrap();
    }
}
