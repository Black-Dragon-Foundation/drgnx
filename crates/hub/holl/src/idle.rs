//! Restart-when-idle (design 3.2; review C3): the hub notices that its binary on disk changed and restarts, but only
//! between turns.
//!
//! - At start the executable's path is resolved **once** ([`resolve_exe`]) and its `(dev, inode, mtime)` recorded
//!   ([`ExeWatch`]).  At each tick that **path** is statted, never `/proc/self/exe`: that link follows the running
//!   inode, which a rename-replace leaves alone, so it never changes.
//! - A changed stamp makes `<path> version --json` run (5 s deadline).  Only an answer with another `commit` counts;
//!   a missing, half-written or failing file is logged and looked at again at the next tick.
//! - Then the `notice` event goes out, and the hub exits 75 as soon as it is idle: none of its sessions runs a turn, and none has a
//!   closed step still to be written.  A hub is never restarted while anything is busy.

use crate::front::Front;
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long `<path> version --json` has to answer.
pub const VERSION_DEADLINE: Duration = Duration::from_secs(5);

/// The `notice` event's id (the editor's notices replace by id).
pub const NOTICE_ID: &str = "restart-when-idle";

pub use kvedja::idle::{resolve_exe, stable_path, start_exe, watch_path, watch_target};

/// What identifies a file's content for the watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
}

impl Stamp {
    fn of(b: &saman::Blocking, path: &Path) -> std::io::Result<Stamp> {
        Ok(Stamp::of_meta(&eitri::fs::metadata(b, path)?))
    }

    /// [`Stamp::of`] for an async caller.
    async fn of_async(path: &Path) -> std::io::Result<Stamp> {
        Ok(Stamp::of_meta(&eitri::fs::metadata_async(path).await?))
    }

    fn of_meta(m: &std::fs::Metadata) -> Stamp {
        Stamp {
            dev: m.dev(),
            ino: m.ino(),
            mtime: (m.mtime(), m.mtime_nsec()),
        }
    }
}

/// The watch on the resolved executable path.
#[derive(Debug)]
pub struct ExeWatch {
    path: PathBuf,
    start: Stamp,
}

impl ExeWatch {
    /// Watch PATH, recording its stamp now.
    pub fn new(b: &saman::Blocking, path: &Path) -> std::io::Result<ExeWatch> {
        Ok(ExeWatch {
            path: path.to_path_buf(),
            start: Stamp::of(b, path)?,
        })
    }

    /// The watched path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stamp of the path now (none while it is missing).
    pub fn stamp(&self, b: &saman::Blocking) -> Option<Stamp> {
        Stamp::of(b, &self.path).ok()
    }

    /// [`ExeWatch::stamp`] for an async caller.
    pub async fn stamp_async(&self) -> Option<Stamp> {
        Stamp::of_async(&self.path).await.ok()
    }

    /// Does the file at the path differ from the one at start?  A missing file has not changed.
    pub fn changed(&self, b: &saman::Blocking) -> bool {
        self.stamp(b).is_some_and(|s| s != self.start)
    }

    /// The stamp at start.
    pub fn start(&self) -> Stamp {
        self.start
    }
}

/// What `<path> version --json` says of the file at the path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Build {
    /// Another commit than the running one.
    Other(String),
    /// The running commit again (a touch, a re-install of the same build).
    Same,
    /// No answer: missing, half written, failing, too slow.
    Unknown,
}

/// What the watch looks at besides the file: the build behind it and the turns running.  Used inside this crate
/// only (static dispatch, from a spawned task), so the futures' auto traits are known where they matter.
#[allow(async_fn_in_trait)]
pub trait Source {
    /// The stamp of the path now.
    async fn stamp(&self) -> Option<Stamp>;
    /// What the build at the path is.
    async fn build(&self) -> Build;
    /// The turns running; none when that cannot be told.
    async fn busy(&self) -> Option<u64>;
}

/// What a tick found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// The `notice` to send: the turns the restart waits for (none inside: not known).
    pub notice: Option<Option<u64>>,
    /// Exit 75 now.
    pub restart: bool,
}

/// The decision, one tick at a time.
#[derive(Debug)]
pub struct Watcher {
    start: Option<Stamp>,
    /// The stamp of the build that proved to be another one.
    confirmed: Option<Stamp>,
    /// The count the last notice gave.
    told: Option<Option<u64>>,
}

impl Watcher {
    pub fn new(start: Option<Stamp>) -> Watcher {
        Watcher {
            start,
            confirmed: None,
            told: None,
        }
    }

    /// Whether a new build was confirmed and waits for the hub to be idle.
    pub fn pending(&self) -> bool {
        self.confirmed.is_some()
    }

    /// Look once.  A changed file is checked with `version` first; once it is another build, the notice goes out
    /// (again whenever the count changes) and the hub restarts the first time nothing is busy.
    pub async fn tick(&mut self, src: &impl Source) -> Tick {
        let Some(now) = src.stamp().await else {
            // missing: nothing to restart into, whatever was seen before
            if self.confirmed.take().is_some() {
                tracing::warn!("the new binary is gone again: not restarting");
            }
            return Tick::default();
        };
        if Some(now) == self.start {
            self.confirmed = None;
            return Tick::default();
        }
        if self.confirmed != Some(now) {
            self.confirmed = None;
            match src.build().await {
                Build::Other(commit) => {
                    tracing::info!(commit, "the binary on disk is another build");
                    self.confirmed = Some(now);
                }
                // the same build again: this stamp is the baseline from now on
                Build::Same => self.start = Some(now),
                // missing, half written, failing: looked at again at the next tick
                Build::Unknown => {}
            }
            if self.confirmed.is_none() {
                return Tick::default();
            }
        }
        let busy = src.busy().await;
        let mut tick = Tick::default();
        // idle only on a positive answer of zero: an answer that does not come is not idle
        if busy == Some(0) {
            tick.restart = true;
        }
        if self.told != Some(busy) {
            self.told = Some(busy);
            tick.notice = Some(busy);
        }
        tick
    }
}

/// `<path> version --json` against COMMIT, the running build's.
pub async fn build_at(path: &Path, commit: &str, build_id: &str) -> Build {
    let mut cmd = crate::proc::Command::new(path);
    cmd.args(["version", "--json"]).deadline(VERSION_DEADLINE);
    let run = async {
        let out = cmd.output_async().await.ok()?;
        let text =
            String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(1 << 16)]).into_owned();
        out.status.success().then_some(text)
    };
    let text = match crate::clock::timeout(VERSION_DEADLINE, run).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            tracing::warn!("{} version failed", path.display());
            return Build::Unknown;
        }
        Err(_) => {
            tracing::warn!("{} version did not answer in 5 s", path.display());
            return Build::Unknown;
        }
    };
    let json = serde_json::from_str::<Value>(&text).ok();
    let found = json
        .as_ref()
        .and_then(|v| v.get("commit")?.as_str().map(str::to_string));
    let id = json
        .as_ref()
        .and_then(|v| v.get("build_id")?.as_str().map(str::to_string));
    match found {
        // the commit alone cannot tell a rebuild of the same checkout (`unknown`, the same `HEAD-dirty`): the build
        // id, made at compile time, can; a file that names none is from before it, so another build
        Some(c) if c == commit && id.as_deref() == Some(build_id) => Build::Same,
        Some(c) if c == commit => {
            Build::Other(format!("{c} (build {})", id.as_deref().unwrap_or("?")))
        }
        Some(c) => Build::Other(c),
        None => {
            tracing::warn!("{} version said no commit", path.display());
            Build::Unknown
        }
    }
}

/// The notice for N turns still running (none: not known).
pub fn notice(n: Option<u64>) -> Value {
    let text = match n {
        Some(0) => "drgnx was updated; the hub restarts now".to_string(),
        Some(1) => {
            "drgnx was updated; the hub restarts when its 1 running turn finishes".to_string()
        }
        Some(n) => format!("drgnx was updated; the hub restarts when its {n} running turns finish"),
        None => "drgnx was updated; the hub restarts when its running turns finish".to_string(),
    };
    json!({
        "source": "hub",
        "level": "warning",
        "key": NOTICE_ID,
        "life": "condition",
        "text": text,
        "command": "hub-restart-now",
    })
}

/// The real source: the watch, this build's commit and the hub's sessions.
struct Real {
    watch: ExeWatch,
    /// The hub's own sessions: a running turn of theirs delays a restart, an idle chat does not.
    front: Arc<Front>,
}

impl Source for Real {
    async fn stamp(&self) -> Option<Stamp> {
        self.watch.stamp_async().await
    }

    async fn build(&self) -> Build {
        build_at(
            &self.watch.path,
            crate::version::commit(),
            crate::version::build_id(),
        )
        .await
    }

    async fn busy(&self) -> Option<u64> {
        Some(self.front.core.agents.busy_count())
    }
}

/// The OS's word that the file at PATH changed: a watch on its folder (not on the file: a rename-replace makes a new
/// file at the path), filtered to its name.
fn watch_file(path: &Path) -> villa::Result<crate::dirwatch::DirWatch> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_owned())) else {
        return Err(villa::Error::invalid(
            "the executable has no folder or name",
        ));
    };
    crate::dirwatch::DirWatch::of(&[dir.to_path_buf()], move |n| n == name.as_os_str())
}

/// The watch with the executable's first stamp.  The hub takes it before it serves: a binary that changes after a client
/// can see the hub is a change, never the baseline.  None: restart-when-idle is off, and the log says why.
pub async fn start_watch() -> Option<ExeWatch> {
    let Some(path) = start_exe() else {
        tracing::warn!("no resolved executable path: restart-when-idle is off");
        return None;
    };
    let exe = path.to_path_buf();
    let data = runstav::paths::data_dir(&runstav::paths::Env::process());
    // the target and its first stamp: files, read on a blocking thread
    let found = crate::clock::blocking(move |b| {
        let path = watch_target(b, &exe, &data);
        ExeWatch::new(b, &path).map_err(|e| (path, e))
    })
    .await;
    match found {
        Ok(Ok(w)) => Some(w),
        Ok(Err((path, e))) => {
            tracing::warn!(
                "cannot stat {}: {e}: restart-when-idle is off",
                path.display()
            );
            None
        }
        Err(e) => {
            tracing::warn!("cannot stat the executable: {e}: restart-when-idle is off");
            None
        }
    }
}

/// The task: look when the executable's folder changed, and when a session changed while a new build waits for the
/// hub to be idle; send the notice; ask the front for a restart when idle.  Ends when it has.  Never on an interval.
pub async fn run(front: Arc<Front>, watch: ExeWatch) {
    let mut state = Watcher::new(Some(watch.start()));
    let src = Real {
        watch,
        front: front.clone(),
    };
    let mut folder = match watch_file(src.watch.path()) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("{}: restart-when-idle is off", e.message());
            return;
        }
    };
    let mut moved = front.tool_hub.cell.watch_sessions();
    loop {
        let t = state.tick(&src).await;
        if let Some(n) = t.notice {
            front.broadcast("notice", notice(n));
        }
        if t.restart {
            tracing::info!("the binary changed and nothing is busy: restarting");
            front.ask_restart();
            return;
        }
        // a session's change matters only while a new build waits for the hub to be idle
        let waiting = state.pending();
        tokio::select! {
            word = folder.changed() => {
                if !word {
                    return;
                }
            }
            changed = moved.changed(), if waiting => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A program that answers `version --json` with TEXT.
    async fn version_program(dir: &Path, text: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("ratatoskr");
        eitri::fs::write_async(&p, format!("#!/bin/sh\ncat <<'E'\n{text}\nE\n"))
            .await
            .unwrap();
        eitri::fs::set_permissions_async(&p, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        p
    }

    /// The same commit is another build when its build id differs (a rebuild that says `unknown` or the same
    /// `HEAD-dirty`), or when the file names none (a build from before the id); only the same pair is the same build.
    #[test]
    fn the_same_commit_with_another_build_id_is_another_build() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let p = version_program(dir.path(), r#"{"commit":"abc","build_id":"7"}"#).await;
            assert_eq!(build_at(&p, "abc", "7").await, Build::Same);
            assert!(matches!(build_at(&p, "abc", "6").await, Build::Other(_)));
            assert!(matches!(build_at(&p, "xyz", "7").await, Build::Other(_)));
            let p = version_program(dir.path(), r#"{"commit":"abc"}"#).await;
            assert!(matches!(build_at(&p, "abc", "7").await, Build::Other(_)));
        })
    }

    /// A source the test drives: the stamp, what the build says and the turns.
    struct Fake {
        stamp: Cell<Option<Stamp>>,
        commit: Cell<Option<&'static str>>,
        busy: Cell<Option<u64>>,
        asked: Cell<u32>,
    }

    impl Source for Fake {
        async fn stamp(&self) -> Option<Stamp> {
            self.stamp.get()
        }
        async fn build(&self) -> Build {
            self.asked.set(self.asked.get() + 1);
            match self.commit.get() {
                Some(c) => Build::Other(c.to_string()),
                None => Build::Unknown,
            }
        }
        async fn busy(&self) -> Option<u64> {
            self.busy.get()
        }
    }

    fn stamp(n: u64) -> Stamp {
        Stamp {
            dev: 1,
            ino: n,
            mtime: (n as i64, 0),
        }
    }

    fn fake(now: Option<Stamp>) -> Fake {
        Fake {
            stamp: Cell::new(now),
            commit: Cell::new(None),
            busy: Cell::new(Some(0)),
            asked: Cell::new(0),
        }
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        saman::Executor::new(1).unwrap().block_on(f)
    }

    // `the_path_is_statted_not_proc_self_exe` runs a child process, which a fork inside this test binary would let
    // hold the lock tests' descriptors until its exec: it is in tests/server.rs.

    #[test]
    fn a_hub_is_never_restarted_while_anything_is_busy_or_unknown() {
        let src = fake(Some(stamp(2)));
        src.commit.set(Some("newer"));
        let mut w = Watcher::new(Some(stamp(1)));
        // busy: a notice, no restart, however many ticks
        src.busy.set(Some(2));
        let t = block(w.tick(&src));
        assert_eq!(
            t,
            Tick {
                notice: Some(Some(2)),
                restart: false
            }
        );
        for _ in 0..3 {
            assert_eq!(
                block(w.tick(&src)),
                Tick::default(),
                "told once, still waiting"
            );
        }
        // the count changes: told again, still no restart
        src.busy.set(Some(1));
        assert_eq!(
            block(w.tick(&src)),
            Tick {
                notice: Some(Some(1)),
                restart: false
            }
        );
        // nothing answers: not idle
        src.busy.set(None);
        assert!(!block(w.tick(&src)).restart);
        // idle: restart
        src.busy.set(Some(0));
        assert!(block(w.tick(&src)).restart);
    }

    #[test]
    fn an_unchanged_missing_or_unconfirmed_binary_never_restarts() {
        let mut w = Watcher::new(Some(stamp(1)));
        // unchanged
        let src = fake(Some(stamp(1)));
        assert_eq!(block(w.tick(&src)), Tick::default());
        assert_eq!(src.asked.get(), 0, "no version run for an unchanged file");
        // missing
        let src = fake(None);
        assert_eq!(block(w.tick(&src)), Tick::default());
        // changed, but version gives no other commit (broken, or the same build)
        let src = fake(Some(stamp(2)));
        src.busy.set(Some(0));
        assert_eq!(block(w.tick(&src)), Tick::default());
        assert_eq!(block(w.tick(&src)), Tick::default());
        assert_eq!(src.asked.get(), 2, "asked again at each tick");
        // then it turns out to be another build
        src.commit.set(Some("newer"));
        assert_eq!(
            block(w.tick(&src)),
            Tick {
                notice: Some(Some(0)),
                restart: true
            }
        );
    }

    #[test]
    fn the_same_build_again_becomes_the_baseline() {
        struct Same(Cell<u32>);
        impl Source for Same {
            async fn stamp(&self) -> Option<Stamp> {
                Some(stamp(2))
            }
            async fn build(&self) -> Build {
                self.0.set(self.0.get() + 1);
                Build::Same
            }
            async fn busy(&self) -> Option<u64> {
                Some(0)
            }
        }
        let src = Same(Cell::new(0));
        let mut w = Watcher::new(Some(stamp(1)));
        assert_eq!(block(w.tick(&src)), Tick::default());
        assert_eq!(block(w.tick(&src)), Tick::default());
        assert_eq!(src.0.get(), 1, "version ran once, not at every tick");
    }

    #[test]
    fn a_confirmed_binary_that_vanishes_is_forgotten() {
        let src = fake(Some(stamp(2)));
        src.commit.set(Some("newer"));
        src.busy.set(Some(1));
        let mut w = Watcher::new(Some(stamp(1)));
        assert_eq!(block(w.tick(&src)).notice, Some(Some(1)));
        src.stamp.set(None);
        src.busy.set(Some(0));
        assert_eq!(
            block(w.tick(&src)),
            Tick::default(),
            "gone: no restart into nothing"
        );
    }

    #[test]
    fn the_notice_names_the_command_and_the_turns() {
        let n = notice(Some(3));
        assert_eq!(n["key"], NOTICE_ID);
        assert_eq!(n["command"], "hub-restart-now");
        assert_eq!(n["life"], "condition");
        assert_eq!(
            n["text"],
            "drgnx was updated; the hub restarts when its 3 running turns finish"
        );
        assert!(
            runstav::events::event("notice").is_some_and(|e| (e.check)(&n).is_ok()),
            "it fits the registry's notice"
        );
    }
}
