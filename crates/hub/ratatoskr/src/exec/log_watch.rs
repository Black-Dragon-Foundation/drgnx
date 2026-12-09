//! The OS watch on a running job's log (`Hooks::log_watch`, docs/develop/hub.md, "The log feed"): a plain local job's
//! process writes its log itself, so the feed learns that it grew from the OS (`notify`, as the hub's other watches),
//! never from a timer. One watch of the log's folder (not recursive) for each followed job; it ends when dropped.

use notify::{EventKind, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::Arc;

/// Calls TELL now, with B (the file may have grown before the watch began), and at each change of the file at PATH,
/// until the returned watch is dropped; the watch's own thread (no runtime owns it) gives the later tells their token.
/// None: the folder cannot be watched (it is gone, or the OS refuses): the log is pushed at the job's end then.
pub fn watch(
    b: &saman::Blocking,
    path: &Path,
    tell: crate::exec::LogTell,
) -> Option<Box<dyn Send>> {
    let dir = path.parent()?;
    let file = path.to_path_buf();
    let tell: Arc<dyn Fn(&saman::Blocking) + Send + Sync> = Arc::from(tell);
    let on_event = tell.clone();
    let told = move || {
        if let Err(e) = saman::entry(|b| on_event(b)) {
            tracing::warn!("jobs: a log's growth was not told: {e}");
        }
    };
    let mut watcher =
        match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            match res {
                Ok(ev) if matches!(ev.kind, EventKind::Access(_)) => {}
                Ok(ev) if ev.paths.contains(&file) => told(),
                Ok(_) => {}
                // events were lost: the file may have grown
                Err(_) => told(),
            }
        }) {
            Ok(w) => w,
            Err(e) => {
                tracing::info!("jobs: the log is not watched: {e}");
                return None;
            }
        };
    if let Err(e) = watcher.watch(dir, RecursiveMode::NonRecursive) {
        tracing::info!(dir = %dir.display(), "jobs: the log's folder is not watched: {e}");
        return None;
    }
    tell(b);
    Some(Box::new(watcher))
}

#[cfg(test)]
mod tests;
