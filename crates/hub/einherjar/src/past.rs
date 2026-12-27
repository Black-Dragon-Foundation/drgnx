//! Other agent CLIs' past sessions: the index is `fylgja::past` (re-exported here); the `agents/history/*` methods
//! read the hub's settings and start the resumed session.  A resume reads only a regular file under its CLI's own root,
//! by its real path ([`checked_file`]).

pub use fylgja::past::*;

use crate::dispatch::Caller;
use crate::host::Host;
use eitri::watch::{Kinds, Spec, Watch as OsWatch, watch_with};
use runstav::methods::past::{
    PastHits, PastOpened, PastProvider, PastRef, PastResume, PastResumed, PastScanned, PastSearch,
    PastSession, PastStatus,
};
use runstav::registry::Class;
use runstav::wire::Error;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use stofn::errors::{internal, invalid as err, refuse};

// ---- the jail's grant for a resumed session: in `dromi`, with the jail that reads it

pub use dromi::{Grant, checked_file};

// ---- methods

/// The hub's index and roots as the settings have them: `<state>/hub/history.db` and the home's CLIs that
/// `agents.history-providers` lists; with `agents.history` off the index is deleted and the answer is
/// false.
async fn ready(f: &dyn Host) -> Result<bool, Error> {
    let dirs = f
        .dirs()
        .get()
        .ok_or_else(|| internal("the store is not open"))?;
    let db = dirs.hub.join(DB);
    let roots = {
        let cur = f.settings().current();
        let v = &cur.loaded.values;
        if v.agents_history {
            Some(
                Roots::of(&dirs.home, stig::var)
                    .only(&v.agents_history_providers)
                    .within(v.agents_history_days),
            )
        } else {
            None
        }
    };
    let Some(roots) = roots else {
        let me = f.past().clone();
        crate::clock::blocking(move |b| me.off(b, &db))
            .await
            .map_err(|e| internal(format!("past sessions off: {e}")))?;
        return Ok(false);
    };
    if f.past().roots().as_ref() != Some(&roots) {
        // the index's store joins the hub's disks: a scan waits while the disk is saturated
        f.past().configure_on(db, roots, Some(f.past_disks()));
    }
    Ok(true)
}

/// The refusal while past sessions are off.
fn off() -> Error {
    err("past sessions are off (agents.history)")
}

/// Scan on a blocking thread.
pub async fn scan_now(f: &dyn Host) -> Result<u64, Error> {
    if !ready(f).await? {
        return Ok(0);
    }
    let me = f.past().clone();
    let (n, _changed) = crate::clock::blocking(move |b| me.scan_changed(b))
        .await
        .map_err(|e| internal(format!("the scan: {e}")))?
        .map_err(internal)?;
    Ok(n)
}

/// Scan the folders of PATHS (what the OS named) on a blocking thread.
async fn scan_named(f: &dyn Host, paths: Vec<PathBuf>) -> Result<u64, Error> {
    if !ready(f).await? {
        return Ok(0);
    }
    let me = f.past().clone();
    let (n, _changed) = crate::clock::blocking(move |b| me.scan_touched(b, &paths))
        .await
        .map_err(|e| internal(format!("the scan: {e}")))?
        .map_err(internal)?;
    Ok(n)
}

/// What the OS said about the CLIs' session folders.
enum Seen {
    /// These files or folders changed.
    Files(Vec<PathBuf>),
    /// Events were lost (an overflow, a watch error): any session may have changed.
    Lost,
}

/// The OS watch on the CLIs' session folders (`~/.claude/projects`, Codex's `sessions` and
/// `archived_sessions`). A folder that does not exist yet is covered by its nearest folder that does, so its making is
/// seen; [`Watch::set`] is called again after every word from the OS.
struct Watch {
    tx: tokio::sync::mpsc::UnboundedSender<Seen>,
    /// What the OS watches now: the folder, and whether the whole tree under it. Each is a subscriber of the process's
    /// one OS watch (`eitri::watch`); it ends as it drops.
    on: HashMap<(PathBuf, bool), OsWatch>,
}

impl Watch {
    fn start(tx: tokio::sync::mpsc::UnboundedSender<Seen>) -> villa::Result<Watch> {
        Ok(Watch {
            tx,
            on: HashMap::new(),
        })
    }

    /// The OS watches the folders ROOTS keep sessions in, and only those. Whether that changed what is watched.
    fn set(&mut self, b: &saman::Blocking, roots: &Roots) -> bool {
        let mut want: HashSet<(PathBuf, bool)> = HashSet::new();
        let mut each = |dir: PathBuf| {
            let mut at = dir.as_path();
            if eitri::fs::is_dir(b, at) {
                want.insert((dir.clone(), true));
                return;
            }
            while let Some(p) = at.parent() {
                at = p;
                if eitri::fs::is_dir(b, at) {
                    want.insert((at.to_path_buf(), false));
                    return;
                }
            }
        };
        if let Some(r) = &roots.claude {
            each(r.join("projects"));
        }
        if let Some(r) = &roots.codex {
            each(r.join("sessions"));
            each(r.join("archived_sessions"));
        }
        let mut moved = false;
        let before = self.on.len();
        // a watch that is no longer wanted ends as it drops
        self.on.retain(|k, _| want.contains(k));
        moved |= self.on.len() != before;
        for (dir, deep) in want {
            if self.on.contains_key(&(dir.clone(), deep)) {
                continue;
            }
            let spec = Spec {
                path: dir.clone(),
                kinds: Kinds::CHANGES,
                recursive: deep,
            };
            let tx = self.tx.clone();
            let made = watch_with(spec, move |ev| {
                let seen = if ev.kinds.intersects(Kinds::OVERFLOW) {
                    Seen::Lost
                } else {
                    Seen::Files(vec![ev.path])
                };
                if tx.send(seen).is_err() {
                    tracing::debug!("past sessions: the watch ended");
                }
            });
            match made {
                Ok(w) => {
                    self.on.insert((dir, deep), w);
                    moved = true;
                }
                Err(e) => {
                    tracing::info!(dir = %dir.display(), "past sessions: a folder is not watched: {e}")
                }
            }
        }
        moved
    }
}

/// The hub keeps the index current: a full scan at the start and when the OS lost events (or the settings changed),
/// and for each session file the OS names a scan of its folder, after the quiet of a burst of writes. Nothing looks on
/// a timer.
pub async fn follow(f: Arc<dyn Host>) {
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let mut watch = match Watch::start(tx) {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!("past sessions: {}", e.message());
            None
        }
    };
    // the settings decide whether sessions are read, and from which CLIs: a change is a full scan
    let bus = f.bus();
    let mut settings = bus.subscribe(
        bus.heads()
            .into_iter()
            .filter(|c| c.store.as_str() == hattr::BUS_STORE),
    );
    // what is owed: every folder (the start, events lost, the watch moved), or the folders of these paths
    let mut all = true;
    let mut named: Vec<PathBuf> = Vec::new();
    loop {
        if f.dirs().get().is_some() {
            match ready(&*f).await {
                Ok(true) => {
                    if let Some(roots) = f.past().roots()
                        && let Some(mut w) = watch.take()
                    {
                        let hop = saman::blocking::FS
                            .run("past-watch", move |b| {
                                let changed = w.set(b, &roots);
                                (w, changed)
                            })
                            .await;
                        match hop {
                            Ok((w, changed)) => {
                                watch = Some(w);
                                all |= changed;
                            }
                            Err(e) => tracing::warn!("past sessions: {e}"),
                        }
                    }
                    let done = if all {
                        scan_now(&*f).await
                    } else {
                        scan_named(&*f, std::mem::take(&mut named)).await
                    };
                    annall::done(done, "past scan");
                }
                Ok(false) => {}
                Err(e) => tracing::warn!("past sessions: {}", e.message),
            }
            all = false;
            named.clear();
        }
        // the OS's word or a settings change ends the wait
        tokio::select! {
            word = seen.recv() => match word {
                Some(Seen::Files(paths)) => named.extend(paths),
                Some(Seen::Lost) => all = true,
                None => return,
            },
            _ = settings.next() => all = true,
        }
        // a burst of writes (a session's transcript grows by the line) is one scan
        stund::Schedule::every(
            "a burst of session writes is one scan",
            std::time::Duration::from_millis(500),
        )
        .next()
        .await;
        while let Ok(word) = seen.try_recv() {
            match word {
                Seen::Files(paths) => named.extend(paths),
                Seen::Lost => all = true,
            }
        }
    }
}

/// What an agent is told when it asks for past sessions.
pub const USERS_ONLY: &str = "past sessions are for the user only: an agent cannot search or read them. Use notes and \
    memories (`memory op=recall` without a tier, `work op=note`)";

/// The past sessions' text is the user's alone, and no list can judge a transcript: the reads refuse every other caller
/// themselves, so that no new tool opens a way to them.
fn users_only(c: &Caller) -> Result<(), Error> {
    if c.class == Class::User {
        Ok(())
    } else {
        Err(refuse(USERS_ONLY))
    }
}

pub async fn search(f: &dyn Host, c: &Caller, p: PastSearch) -> Result<PastHits, Error> {
    users_only(c)?;
    let scope = format!("agents/history/search|{}", p.query.0);
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        runstav::methods::past::PAST_DEFAULT_LIMIT,
        runstav::methods::past::PAST_MAX_LIMIT,
        &scope,
    )?;
    if !ready(f).await? {
        return Err(off());
    }
    let me = f.past().clone();
    let query = p.query.0;
    let hits = crate::clock::blocking(move |b| me.search(b, &query))
        .await
        .map_err(|e| internal(format!("the search: {e}")))?
        .map_err(internal)?;
    // best first; a hit is named by its place in that order
    let (hits, info) = runstav::page::page_offset(hits, &page, &scope)?;
    Ok(PastHits {
        hits,
        next: info.next,
        remaining: info.remaining,
    })
}

/// The session of REF and its file, read from the index on a blocking thread.
async fn found(f: &dyn Host, p: PastProvider, id: String) -> Result<(PastSession, PathBuf), Error> {
    let me = f.past().clone();
    crate::clock::blocking(move |b| me.find(b, p, &id))
        .await
        .map_err(|e| internal(format!("the session: {e}")))?
        .map_err(err)
}

pub async fn open(f: &dyn Host, c: &Caller, p: PastRef) -> Result<PastOpened, Error> {
    users_only(c)?;
    if !ready(f).await? {
        return Err(off());
    }
    let (session, _path) = found(f, p.provider, p.id.0).await?;
    let provider = provider_of(p.provider);
    let view = format!("{VIEW}{}:{}", provider.name(), session.id);
    Ok(PastOpened {
        argv: resume_argv(p.provider, &session.id),
        resume_here: profile_for(f, p.provider).is_some(),
        view,
        session,
    })
}

/// The agent profile a provider's sessions resume on: the first (the user's, then the built-in ones) whose provider
/// it is.
pub fn profile_for(f: &dyn Host, p: PastProvider) -> Option<String> {
    use crate::settings::profiles::Provider as P;
    let want = match p {
        PastProvider::Claude => P::Claude,
        PastProvider::Codex => P::Codex,
    };
    let cur = f.settings().current();
    cur.loaded
        .values
        .agents_profiles
        .iter()
        .chain(&crate::settings::defaults().profiles)
        .find(|pr| pr.provider() == Some(want))
        .map(|pr| pr.name.clone())
}

pub async fn rescan(
    f: &dyn Host,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<PastScanned, Error> {
    Ok(PastScanned {
        sessions: scan_now(f).await?,
    })
}

/// Whether past sessions are on, how many are indexed, and the CLIs whose files drift from the formats read.
pub async fn status(
    f: &dyn Host,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<PastStatus, Error> {
    if !ready(f).await? {
        return Ok(PastStatus {
            on: false,
            sessions: 0,
            drift: Vec::new(),
        });
    }
    let me = f.past().clone();
    let drift = crate::clock::blocking(move |b| me.drift(b))
        .await
        .map_err(|e| internal(format!("the status: {e}")))?
        .map_err(internal)?;
    Ok(PastStatus {
        on: true,
        sessions: f.past().count() as u64,
        drift,
    })
}

pub async fn resume(f: &dyn Host, c: &Caller, p: PastResume) -> Result<PastResumed, Error> {
    if !ready(f).await? {
        return Err(off());
    }
    let (session, path) = found(f, p.provider, p.id.0).await?;
    let provider = provider_of(p.provider);
    let roots = f.past().roots().unwrap_or_default();
    let root = roots
        .root(provider)
        .ok_or_else(|| err("that CLI's folder is not known"))?
        .to_path_buf();
    let (checked_root, checked_path) = (root.clone(), path.clone());
    let file = crate::clock::blocking(move |b| checked_file(b, &checked_root, &checked_path))
        .await
        .map_err(|e| internal(format!("the session's file: {e}")))?
        .map_err(err)?;
    let cwd = session
        .cwd
        .clone()
        .ok_or_else(|| err("the session's directory is not known: Resume in terminal"))?;
    let profile = match p.profile {
        Some(b) => b.0,
        None => profile_for(f, p.provider)
            .ok_or_else(|| err("no agent profile for that CLI: Resume in terminal"))?,
    };
    let sid = crate::session::new_sid()?;
    f.agent_hub().put_grant(
        &sid,
        Grant {
            provider,
            root,
            file,
            route: p.route,
        },
    );
    let start: runstav::methods::agents::StartParams =
        serde_json::from_value(json!({"profile": profile, "cwd": cwd}))
            .map_err(|e| err(format!("the session's start: {e}")))?;
    let (started, _) = crate::session::open_with(
        f.agent_hub(),
        f,
        start,
        c,
        None,
        Some(sid.clone()),
        &crate::session::Attach::Resume(session.id.clone()),
    )
    .await
    .inspect_err(|_| {
        f.agent_hub().drop_grant(&sid);
    })?;
    Ok(PastResumed {
        session: started.id,
        route: p.route,
    })
}
