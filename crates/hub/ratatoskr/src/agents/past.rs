//! Other agent CLIs' past sessions: the index is `fylgja::past` (re-exported here); the `agents/history/*` methods,
//! which read the hub's settings and start the resumed session, stay here.

pub use fylgja::past::*;

use crate::dispatch::Caller;
use crate::front::Front;
use runstav::methods::past::{
    PastHits, PastOpened, PastProvider, PastRef, PastResume, PastResumed, PastScanned, PastSearch,
    PastStatus,
};
use runstav::wire::Error;
use serde_json::json;
use std::sync::Arc;
use stofn::errors::{internal, invalid as err};

// ---- the jail's grant for a resumed session: in `dromi`, with the jail that reads it

pub use dromi::{Grant, checked_file, drop_grant, grant, put_grant};

// ---- methods

/// The hub's index and roots as the settings have them: `<state>/hub/history.db` and the home's CLIs that
/// `agents.history-providers` lists; with `agents.history` off the index is deleted and the answer is
/// false.
fn ready(f: &Front) -> Result<bool, Error> {
    let dirs = f
        .dirs
        .get()
        .ok_or_else(|| internal("the store is not open"))?;
    let cur = f.settings.current();
    let v = &cur.loaded.values;
    let db = dirs.hub.join(DB);
    if !v.agents_history {
        f.core.past.off(&db);
        return Ok(false);
    }
    let roots = Roots::of(&dirs.home, |n| std::env::var(n).ok())
        .only(&v.agents_history_providers)
        .within(v.agents_history_days);
    if f.core.past.roots().as_ref() != Some(&roots) {
        f.core.past.configure(db, roots);
    }
    Ok(true)
}

/// The refusal while past sessions are off.
fn off() -> Error {
    err("past sessions are off (agents.history)")
}

/// Scan on a blocking thread.
pub async fn scan_now(f: &Front) -> Result<u64, Error> {
    if !ready(f)? {
        return Ok(0);
    }
    let me = f.core.past.clone();
    let (n, _changed) = crate::clock::blocking(move || me.scan_changed())
        .await
        .map_err(|e| internal(format!("the scan: {e}")))?
        .map_err(internal)?;
    Ok(n)
}

/// The hub keeps the index current: a scan now, then one every few seconds (a scan reads only what changed).
pub async fn follow(f: Arc<Front>) {
    // the other agents' session files change under their own programs: nothing announces it here
    let mut due = stund::Schedule::every(
        "past sessions are files other programs write",
        std::time::Duration::from_secs(2),
    );
    loop {
        if f.dirs.get().is_some() {
            annall::done(scan_now(&f).await, "scan_now");
        }
        due.next().await;
    }
}

pub async fn search(f: &Front, _: &Caller, p: PastSearch) -> Result<PastHits, Error> {
    if !ready(f)? {
        return Err(off());
    }
    Ok(PastHits {
        hits: f.core.past.search(&p.query.0).map_err(internal)?,
    })
}

pub async fn open(f: &Front, _: &Caller, p: PastRef) -> Result<PastOpened, Error> {
    if !ready(f)? {
        return Err(off());
    }
    let (session, _path) = f.core.past.find(p.provider, &p.id.0).map_err(err)?;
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
pub fn profile_for(f: &Front, p: PastProvider) -> Option<String> {
    use crate::settings::profiles::Provider as P;
    let want = match p {
        PastProvider::Claude => P::Claude,
        PastProvider::Gemini => P::Gemini,
        PastProvider::Codex => P::Codex,
    };
    let cur = f.settings.current();
    cur.loaded
        .values
        .agents_profiles
        .iter()
        .chain(&crate::settings::defaults().profiles)
        .find(|pr| pr.provider() == Some(want))
        .map(|pr| pr.name.clone())
}

pub async fn rescan(
    f: &Front,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<PastScanned, Error> {
    Ok(PastScanned {
        sessions: scan_now(f).await?,
    })
}

/// Whether past sessions are on, how many are indexed, and the CLIs whose files drift from the formats read.
pub async fn status(
    f: &Front,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<PastStatus, Error> {
    if !ready(f)? {
        return Ok(PastStatus {
            on: false,
            sessions: 0,
            drift: Vec::new(),
        });
    }
    let me = f.core.past.clone();
    let drift = crate::clock::blocking(move || me.drift())
        .await
        .map_err(|e| internal(format!("the status: {e}")))?
        .map_err(internal)?;
    Ok(PastStatus {
        on: true,
        sessions: f.core.past.count() as u64,
        drift,
    })
}

pub async fn resume(f: &Front, c: &Caller, p: PastResume) -> Result<PastResumed, Error> {
    if !ready(f)? {
        return Err(off());
    }
    let (session, path) = f.core.past.find(p.provider, &p.id.0).map_err(err)?;
    let provider = provider_of(p.provider);
    let roots = f.core.past.roots().unwrap_or_default();
    let root = roots
        .root(provider)
        .ok_or_else(|| err("that CLI's folder is not known"))?
        .to_path_buf();
    let file = checked_file(&root, &path).map_err(err)?;
    let cwd = session
        .cwd
        .clone()
        .ok_or_else(|| err("the session's directory is not known: Resume in terminal"))?;
    let profile = match p.profile {
        Some(b) => b.0,
        None => profile_for(f, p.provider)
            .ok_or_else(|| err("no agent profile for that CLI: Resume in terminal"))?,
    };
    let sid = crate::agents::session::new_sid()?;
    put_grant(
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
    let (started, _) = crate::agents::session::open_with(
        &f.core.agents,
        f,
        start,
        c,
        None,
        Some(sid.clone()),
        &crate::agents::session::Attach::Resume(session.id.clone()),
    )
    .await
    .inspect_err(|_| {
        drop_grant(&sid);
    })?;
    Ok(PastResumed {
        session: started.id,
        route: p.route,
    })
}

#[cfg(test)]
mod tests;
