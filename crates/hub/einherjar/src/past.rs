//! Other agent CLIs' past sessions: the index is `fylgja::past` (re-exported here); the `agents/history/*` methods
//! read the hub's settings and start the resumed session.  A resume reads only a regular file under its CLI's own root,
//! by its real path ([`checked_file`]).

pub use fylgja::past::*;

use crate::dispatch::Caller;
use crate::host::Host;
use eitri::watch::{Kinds, Spec, Watch as OsWatch, watch_with};
use runstav::methods::agents::Entry;
use runstav::methods::past::{
    PastHit, PastHits, PastNeedsYes, PastOpened, PastRef, PastResume, PastResumed, PastScanned,
    PastSearch, PastSession, PastStatus,
};
use runstav::registry::Class;
use runstav::wire::Error;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use stofn::errors::{internal, invalid as err, refuse};

// ---- the jail's grant for a resumed session: in `dromi`, with the jail that reads it

pub use dromi::{Grant, checked_file};

// ---- methods

/// The hub's index and roots as the settings have them: `<state>/hub/history.db` and the home's CLIs that
/// `agents.history-providers` lists; with `agents.history` off the index is deleted and the answer is
/// false.
pub(crate) async fn ready(f: &dyn Host) -> Result<bool, Error> {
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
    /// The last [`Watch::set`] could not watch one of them.
    failed: bool,
}

impl Watch {
    fn start(tx: tokio::sync::mpsc::UnboundedSender<Seen>) -> villa::Result<Watch> {
        Ok(Watch {
            tx,
            on: HashMap::new(),
            failed: false,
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
        // the notes of the sessions that run
        for program in PROGRAMS {
            if let (Some(notes), Some(r)) = (program.notes(), roots.root(program.provider())) {
                each(r.join(notes));
            }
        }
        if let Some(r) = &roots.codex {
            each(r.join("sessions"));
            each(r.join("archived_sessions"));
        }
        let mut moved = false;
        self.failed = false;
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
                    self.failed = true;
                    tracing::info!(dir = %dir.display(), "past sessions: a folder is not watched: {e}")
                }
            }
        }
        moved
    }
}

/// What the list was last told of the sessions that run in terminals. No session is kept for the list: it reads them
/// again when it is asked. This says only when to ask.
struct Terminals {
    tx: tokio::sync::mpsc::UnboundedSender<Seen>,
    told: BTreeMap<String, (Now, bool)>,
    /// The processes whose end is waited for: a program that is killed leaves its note.
    awaited: HashSet<u32>,
}

impl Terminals {
    async fn tell(&mut self, f: &dyn Host) {
        let live = crate::running::terminals(f).await;
        let now: BTreeMap<String, (Now, bool)> = live
            .iter()
            .map(|t| {
                let id = format!("{}:{}", t.provider.name(), t.run.session);
                (id, (t.run.now, t.run.background))
            })
            .collect();
        if now != self.told {
            let ids: BTreeSet<String> = self.told.keys().chain(now.keys()).cloned().collect();
            f.agent_hub().list.changed(ids);
            self.told = now;
        }
        self.awaited
            .retain(|pid| live.iter().any(|t| t.run.pid == *pid));
        for t in &live {
            let pid = t.run.pid;
            let Ok(process) = i32::try_from(pid) else {
                continue;
            };
            if !self.awaited.insert(pid) {
                continue;
            }
            let tx = self.tx.clone();
            crate::clock::spawn("past:terminal-ends", async move {
                if let Err(e) = draugr::exit::ended(process, None).await {
                    tracing::debug!(
                        pid,
                        "the end of a program in a terminal not waited for: {e}"
                    );
                    return;
                }
                if tx.send(Seen::Files(Vec::new())).is_err() {
                    tracing::debug!("past sessions: the watch ended");
                }
            });
        }
    }
}

/// The hub keeps the index current: a full scan at the start and when the OS lost events (or the settings changed),
/// and for each session file the OS names a scan of its folder, after the quiet of a burst of writes. Nothing looks on
/// a timer.
pub async fn follow(f: Arc<dyn Host>) {
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let mut terminals = Terminals {
        tx: tx.clone(),
        told: BTreeMap::new(),
        awaited: HashSet::new(),
    };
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
                                f.past()
                                    .set_unwatched(watch.as_ref().is_some_and(|w| w.failed));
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
                    terminals.tell(&*f).await;
                }
                Ok(false) => terminals.tell(&*f).await,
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
pub(crate) fn users_only(c: &Caller) -> Result<(), Error> {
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
    let hits = hits(f, p.query.0).await?;
    // best first; a hit is named by its place in that order
    let (hits, info) = runstav::page::page_offset(hits, &page, &scope)?;
    Ok(PastHits {
        hits,
        next: info.next,
        remaining: info.remaining,
    })
}

/// The hits for QUERY, best first, without those that a conversation of drgnx stands for. The caller has asked
/// [`ready`].
pub(crate) async fn hits(f: &dyn Host, query: String) -> Result<Vec<PastHit>, Error> {
    let me = f.past().clone();
    let hits = crate::clock::blocking(move |b| me.search(b, &query))
        .await
        .map_err(|e| internal(format!("the search: {e}")))?
        .map_err(internal)?;
    // a program that drgnx ran wrote its own file too: that conversation is in drgnx's list
    let ours = match f.agent_hub().db() {
        Some(db) => {
            let own = crate::session::store::own_ids(db).await.map_err(internal)?;
            let me = f.past().clone();
            let sizes = crate::clock::blocking(move |b| me.sizes(b))
                .await
                .map_err(|e| internal(format!("the search: {e}")))?
                .map_err(internal)?;
            stands_for(own, sizes).await?
        }
        None => Default::default(),
    };
    let hits: Vec<PastHit> = hits
        .into_iter()
        .filter(|h| {
            let s = &h.session;
            let key = format!("{}:{}", s.program.word, s.id);
            s.live.is_some() || !(ours.contains(&s.id) || ours.contains(&key))
        })
        .collect();
    Ok(hits)
}

/// The conversations that drgnx's sessions stand for, which are not listed a second time: the id of each session's own,
/// and `WORD:ID` of one that was copied, while its file is as it was copied. In doubt both are listed: when the copy is
/// gone, and when the terminal wrote more (SIZES: the bytes of each file now).
async fn stands_for(
    own: Vec<crate::session::store::Own>,
    sizes: HashMap<String, u64>,
) -> Result<HashSet<String>, Error> {
    crate::clock::blocking(move |b| {
        let there = own.into_iter().filter(|o| {
            o.copy
                .as_ref()
                .is_none_or(|c| eitri::fs::present(b, PathBuf::from(c)))
        });
        there
            .filter_map(|o| match o.from {
                Some((key, mark)) => (sizes.get(&key) == Some(&mark)).then_some(key),
                None => Some(o.acp),
            })
            .collect()
    })
    .await
    .map_err(|e| internal(format!("the copies: {e}")))
}

/// The copy that session SID goes on in, made now from the past session of G.
async fn make_copy(kept: PathBuf, g: Grant) -> Result<dromi::Copied, Error> {
    crate::clock::blocking(move |b| {
        dromi::keep_past(b, &g, &kept).map_err(|e| e.message().to_owned())
    })
    .await
    .map_err(|e| internal(format!("the copy: {e}")))?
    .map_err(err)
}

/// The session of REF and its file, read from the index on a blocking thread.
async fn found(f: &dyn Host, p: Provider, id: String) -> Result<(PastSession, PathBuf), Error> {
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
    let provider = provider_by(&p.program.0).map_err(err)?;
    let (session, _path) = found(f, provider, p.id.0).await?;
    let view = format!("{VIEW}{}:{}", provider.name(), session.id);
    Ok(PastOpened {
        argv: provider.program().command(&session.id),
        resume_here: profile_for(f, provider).is_some(),
        view,
        session,
    })
}

/// P as the settings name it.
fn settings_provider(p: Provider) -> crate::settings::profiles::Provider {
    use crate::settings::profiles::Provider as P;
    match p {
        Provider::Claude => P::Claude,
        Provider::Codex => P::Codex,
    }
}

/// The agent profile a provider's sessions resume on: the first (the user's, then the built-in ones) whose provider
/// it is.
pub fn profile_for(f: &dyn Host, p: Provider) -> Option<String> {
    let want = settings_provider(p);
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

/// The session PROVIDER:ID, its CLI's root and its file, checked to be under that root.
async fn file_of(
    f: &dyn Host,
    p: Provider,
    id: String,
) -> Result<(PastSession, PathBuf, PathBuf), Error> {
    if !ready(f).await? {
        return Err(off());
    }
    let (session, path) = found(f, p, id).await?;
    let roots = f.past().roots().unwrap_or_default();
    let root = roots
        .root(p)
        .ok_or_else(|| err("that CLI's folder is not known"))?
        .to_path_buf();
    let checked_root = root.clone();
    let file = crate::clock::blocking(move |b| checked_file(b, &checked_root, &path))
        .await
        .map_err(|e| internal(format!("the session's file: {e}")))?
        .map_err(err)?;
    Ok((session, root, file))
}

/// The past session that the conversation TALK names, `claude:ID` or `codex:ID`; none for a session of drgnx, whose id has
/// no colon.
pub(crate) fn named(talk: &str) -> Option<(Provider, String)> {
    let (word, id) = talk.split_once(':')?;
    Some((Provider::from_name(word)?, id.to_owned()))
}

/// C may read the conversation TALK: a past session is for the user only. An id of drgnx has no colon, so one with
/// a colon is a past session, also when its program is not a known one.
pub(crate) fn may_read(c: &Caller, talk: &str) -> Result<(), Error> {
    if talk.contains(':') {
        users_only(c)
    } else {
        Ok(())
    }
}

/// The sessions that went on from a conversation of a terminal.
async fn saved(f: &dyn Host) -> Result<HashSet<String>, Error> {
    let Some(db) = f.agent_hub().db() else {
        return Ok(HashSet::new());
    };
    let ids = crate::session::store::saved_ids(db)
        .await
        .map_err(internal)?;
    Ok(ids.into_iter().collect())
}

/// C may read what session SID says. The text of a conversation of a terminal stays the user's after it went on here.
pub async fn may_read_session(f: &dyn Host, c: &Caller, sid: &str) -> Result<(), Error> {
    if c.class != Class::User && (sid.contains(':') || saved(f).await?.contains(sid)) {
        return Err(refuse(USERS_ONLY));
    }
    Ok(())
}

/// LIST, an array of sessions or rows, as C may see it: a program gets no row of a session that went on from a
/// terminal, since its title and its last words are of that conversation.
pub async fn seen_by(f: &dyn Host, c: &Caller, list: &mut Value) -> Result<(), Error> {
    if c.class != Class::User
        && let Some(rows) = list.as_array_mut()
        && !rows.is_empty()
    {
        let saved = saved(f).await?;
        // a row of a terminal names its program
        rows.retain(|r| {
            r["program"].is_null() && r["id"].as_str().is_none_or(|id| !saved.contains(id))
        });
    }
    Ok(())
}

/// The file of the past session PROVIDER:ID and the folder that it worked in, for its conversation.
pub(crate) async fn talk_file(
    f: &dyn Host,
    p: Provider,
    id: String,
) -> Result<(PathBuf, Option<PathBuf>), Error> {
    let (session, _, file) = file_of(f, p, id).await?;
    Ok((file, session.cwd.map(PathBuf::from)))
}

/// The entries of the past session in FILE of the CLI P, that worked in CWD, as a conversation of drgnx has them: a step
/// on a private file without its text, and no secret.
pub(crate) async fn talk_entries(
    f: &dyn Host,
    p: Provider,
    file: PathBuf,
    cwd: Option<PathBuf>,
) -> Result<Vec<Entry>, Error> {
    let read = crate::clock::blocking(move |b| {
        let all = entries_at(b, p, &file)?;
        let entries = all.into_iter().map(step_of);
        let entries = entries.filter_map(|v| serde_json::from_value::<Entry>(v).ok());
        Ok::<Vec<(u64, Entry)>, std::io::Error>((0..).zip(entries).collect())
    });
    let entries = read
        .await
        .map_err(internal)?
        .map_err(|e| internal(format!("the session's file: {e}")))?;
    let judged = crate::private_entry::judged(Some(f), cwd, entries).await;
    let shown = crate::clock::blocking(move |_| {
        let shown = judged.into_iter().map(|(_, mut e)| {
            // its output cannot be asked for: `agents/tool-output` reads the sessions of drgnx
            e.rest.remove("id");
            e.rest
                .values_mut()
                .for_each(crate::transcript::redact_value);
            e
        });
        shown.collect()
    });
    shown.await.map_err(internal)
}

/// V, an entry of a CLI's session file. A step there has the name of its tool as the title: it gets the kind of its work,
/// a title that says what it did, the file it names, and an edit its comparison.
fn step_of(mut v: Value) -> Value {
    if v["type"] != "tool" {
        return v;
    }
    let tool = v["title"].as_str().unwrap_or("").to_owned();
    // Codex gives the input as the text of an object
    let input = match &v["rawInput"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    };
    let text = |keys: &[&str]| {
        let mut found = keys.iter().filter_map(|k| input[*k].as_str());
        found.find(|s| !s.is_empty()).map(str::to_owned)
    };
    // a patch of Codex is a text: the first file it names, and the lines it takes and puts
    let patch = v["rawInput"].as_str().filter(|_| tool == "apply_patch");
    let patch = patch.map(str::to_owned).or_else(|| text(&["input"]));
    let patched = patch.as_deref().and_then(|p| {
        p.lines().find_map(|l| {
            let (verb, path) = l.strip_prefix("*** ")?.split_once(" File: ")?;
            matches!(verb, "Add" | "Update" | "Delete").then(|| path.to_owned())
        })
    });
    let lines = |sign: char| {
        let lines = patch.iter().flat_map(|p| p.lines());
        lines
            .filter_map(|l| l.strip_prefix(sign))
            .map(|l| format!("{l}\n"))
            .collect::<String>()
    };
    let path = text(&["file_path", "notebook_path", "path"]).or(patched);
    let kind = match tool.as_str() {
        // an edit that names no file is a step with its name only
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "apply_patch" if path.is_none() => {
            "other"
        }
        "Read" | "NotebookRead" => "read",
        "Grep" | "Glob" | "LS" | "WebSearch" => "search",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "apply_patch" => "edit",
        "Bash" | "shell" | "shell_command" | "exec_command" => "execute",
        _ => "other",
    };
    let of = match kind {
        "execute" => text(&["command", "cmd"]),
        "search" => text(&["pattern", "query"]).or_else(|| path.clone()),
        _ => path.clone(),
    };
    if let Some(of) = of {
        let line = of.lines().next().unwrap_or("");
        v["title"] = if kind == "execute" {
            json!(line)
        } else {
            json!(format!("{tool} {line}"))
        };
    }
    v["kind"] = json!(kind);
    if let Some(path) = path {
        if kind == "edit" {
            let old = text(&["old_string"]).unwrap_or_else(|| lines('-'));
            let new = text(&["new_string", "content"]).unwrap_or_else(|| lines('+'));
            v["content"] = json!([{"type": "diff", "path": path, "oldText": old, "newText": new}]);
        }
        v["locations"] = json!([{ "path": path }]);
    }
    // as an object, so that the look at private files finds the names in it
    if !input.is_null() {
        v["rawInput"] = input;
    }
    v
}

pub async fn resume(f: &dyn Host, c: &Caller, p: PastResume) -> Result<PastResumed, Error> {
    let provider = provider_by(&p.program.0).map_err(err)?;
    let (session, root, file) = file_of(f, provider, p.id.0).await?;
    let cwd = match p.folder {
        Some(folder) => folder.as_str().to_owned(),
        None => session
            .cwd
            .clone()
            .ok_or_else(|| err("the session's directory is not known: Resume in terminal"))?,
    };
    let at = PathBuf::from(&cwd);
    let there = crate::clock::blocking(move |b| eitri::fs::is_dir(b, at))
        .await
        .map_err(internal)?;
    if !there {
        return Ok(PastResumed {
            session: None,
            needs_yes: None,
            folder_gone: Some(cwd),
        });
    }
    let profile = match p.profile {
        Some(b) => b.0,
        None => profile_for(f, provider)
            .ok_or_else(|| err("no agent profile for that CLI: Resume in terminal"))?,
    };
    // nothing starts on another service than the file names, or on one that nothing names, without the user's yes
    let to = service_of(f, provider, &profile, &root)?;
    let at = file.clone();
    let from = crate::clock::blocking(move |b| services_at(b, provider, &at))
        .await
        .map_err(internal)?
        .map_err(|e| internal(format!("the session's file: {e}")))?;
    let own = provider.program().own_service();
    let plain = to == own && from.len() == 1 && from.contains(own);
    let said_yes = p
        .yes
        .is_some_and(|y| y.profile.0 == profile && y.to.0 == to);
    if !plain && !said_yes {
        let from: Vec<String> = from.into_iter().collect();
        return Ok(PastResumed {
            session: None,
            needs_yes: Some(PastNeedsYes {
                from: from.join(", "),
                to,
                profile,
            }),
            folder_gone: None,
        });
    }
    let sid = crate::session::new_sid()?;
    let original = (file.clone(), session.cwd.clone().map(PathBuf::from));
    let grant = Grant {
        provider,
        root,
        file,
    };
    let start: runstav::methods::agents::StartParams =
        serde_json::from_value(json!({"profile": profile, "cwd": cwd}))
            .map_err(|e| err(format!("the session's start: {e}")))?;
    let dirs = f
        .dirs()
        .get()
        .ok_or_else(|| internal("the store is not open"))?;
    let kept = dromi::kept_dir(&dirs.hub, &sid);
    let copy = make_copy(kept.clone(), grant.clone()).await?;
    f.agent_hub().put_grant(&sid, grant);
    // in the session's first row: whoever reads the row, or hears of it, knows that it holds your conversation
    let notes = json!({
        "copy": copy.at.to_string_lossy(),
        "from": {"program": provider.name(), "id": session.id, "mark": copy.mark},
    });
    let started = crate::session::open_with(
        f.agent_hub(),
        f,
        start,
        c,
        None,
        Some(sid.clone()),
        &crate::session::Attach::Copy(session.id.clone()),
        Some(notes),
    )
    .await;
    let started = match started {
        Ok((started, _)) => started,
        Err(e) => {
            f.agent_hub().drop_grant(&sid);
            // a session that did not start keeps no copy of your conversation
            let gone = crate::clock::blocking(move |b| eitri::fs::remove_dir_all(b, &kept)).await;
            if let Ok(Err(e)) = gone {
                tracing::warn!(sid, "the copy of a start that failed stays: {e}");
            }
            return Err(e);
        }
    };
    // the text stays here when the program deletes its own file
    match talk_entries(f, provider, original.0, original.1).await {
        Ok(entries) => {
            if let Some(s) = f.agent_hub().find_cell(&sid).ok().and_then(|c| c.process()) {
                s.earlier(entries, copy.left_out);
            }
        }
        Err(e) => tracing::warn!(sid, "the earlier messages not written: {e:?}"),
    }
    Ok(PastResumed {
        session: Some(started.id),
        needs_yes: None,
        folder_gone: None,
    })
}

/// Whether the scripted agent of a test stands for the program P.
#[cfg(feature = "test-hooks")]
fn scripted(command: &[String], p: Provider) -> bool {
    let name = command
        .first()
        .and_then(|c| std::path::Path::new(c).file_name());
    name.is_some_and(|n| n == "ratatoskr-mock")
        && command
            .get(1..4)
            .is_some_and(|a| a == ["acp", "--as", p.program().word()])
}

#[cfg(not(feature = "test-hooks"))]
fn scripted(_: &[String], _: Provider) -> bool {
    false
}

/// Who would read a conversation that goes on with the agent profile NAME of the program P, whose files are under ROOT.
/// The program's own service only when the profile is known to change nothing: the command of a shipped profile of that
/// program, with no variable but that profile's own and the one that names ROOT. Any other command or variable can choose
/// who answers, so it is another service.
fn service_of(
    f: &dyn Host,
    p: Provider,
    name: &str,
    root: &std::path::Path,
) -> Result<String, Error> {
    let cur = f.settings().current();
    let profile = cur
        .loaded
        .values
        .agents_profiles
        .iter()
        .chain(&crate::settings::defaults().profiles)
        .find(|pr| pr.name == name)
        .ok_or_else(|| err(format!("no agent profile {name}")))?;
    let its_own = profile.provider() == Some(settings_provider(p));
    let shipped: Vec<_> = crate::settings::defaults()
        .profiles
        .iter()
        .filter(|s| s.command == profile.command)
        .collect();
    let folder = format!("{}={}", p.program().folder_variable(), root.display());
    let unchanged = its_own
        && (!shipped.is_empty() || scripted(&profile.command, p))
        && profile
            .env
            .iter()
            .all(|e| *e == folder || shipped.iter().any(|s| s.env.contains(e)));
    if !unchanged {
        return Ok("another service".to_owned());
    }
    if profile.ai.is_none() {
        return Ok(p.program().own_service().to_owned());
    }
    let mut services: Vec<String> = Vec::new();
    for (id, _) in f.settings().gateway_chain(profile) {
        let name = service_name(&id).to_owned();
        if !services.contains(&name) {
            services.push(name);
        }
    }
    Ok(match services.is_empty() {
        true => "another service".to_owned(),
        false => services.join(" or "),
    })
}
