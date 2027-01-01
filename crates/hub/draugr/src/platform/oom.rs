//! The `oom_score_adj` of a process that wants the kernel to end it before its parent, and of its children, which get
//! the parent's value back: a child inherits it (docs/develop/hub.md, "Services"). Linux only.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};

/// No value: the children keep what they inherit.
const KEEP: i32 = i32::MIN;

/// The value that each child gets at its start.
static CHILDREN: AtomicI32 = AtomicI32::new(KEEP);

fn file(pid: &str) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/oom_score_adj"))
}

/// This process's `oom_score_adj` is at least SCORE from now on, and each child that it starts from now on gets the
/// value that it had. It is never lowered: a process that already has SCORE or more keeps its value. Nothing changes
/// where the value cannot be read or written.
pub fn raise(b: &saman::Blocking, score: i32) {
    if !cfg!(target_os = "linux") {
        return;
    }
    // by the id: eitri does not follow the link `/proc/self`
    let own = file(&std::process::id().to_string());
    let had = eitri::read_file(b, &own, 32)
        .ok()
        .and_then(|text| String::from_utf8_lossy(&text).trim().parse::<i32>().ok());
    let Some(had) = had.filter(|had| *had < score) else {
        return;
    };
    match eitri::fs::write(b, &own, score.to_string()) {
        Ok(()) => CHILDREN.store(had, Ordering::Release),
        Err(e) => tracing::warn!("oom_score_adj was not set: {e}"),
    }
}

/// The child PID gets its value, where one is set.
pub(crate) fn write_child(b: &saman::Blocking, pid: i32) {
    let score = CHILDREN.load(Ordering::Acquire);
    if score == KEEP {
        return;
    }
    // a child that ended already has no file
    if let Err(e) = eitri::fs::write(b, file(&pid.to_string()), score.to_string()) {
        tracing::debug!(pid, "oom_score_adj of a child was not set: {e}");
    }
}

/// [`write_child`] for an async start.
pub(crate) async fn child_started(pid: i32) {
    if CHILDREN.load(Ordering::Acquire) == KEEP {
        return;
    }
    let written = saman::blocking::FS
        .run("draugr-oom", move |b| write_child(b, pid))
        .await;
    if let Err(e) = written {
        tracing::debug!(pid, "oom_score_adj of a child was not set: {e}");
    }
}
