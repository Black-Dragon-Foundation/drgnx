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

/// [`env_stamp`] for a task of the hub: the first read runs the three tools and waits for them, so it runs on a blocking
/// thread, never on a worker (a worker that waits for the tools holds the others at the same once-cell).  After the
/// first read this is a plain read.
pub async fn env_stamp_ready() -> &'static str {
    crate::clock::blocking(env_stamp)
        .await
        .unwrap_or("none\nnone\nnone")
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
            assert_eq!(stamp.lines().count(), 3, "{stamp}");
            assert!(
                during > 0,
                "the runtime's tasks stood still while the tools ran"
            );
        })
    }
}
