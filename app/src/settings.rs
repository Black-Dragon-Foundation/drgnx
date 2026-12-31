//! The editor's settings (docs/develop/settings.md): `skipan`, read-only. The editor reads the user's and the machine's
//! files and never writes one. A change the user makes goes to the hub (`settings/set`), the hub's one writer of the
//! files; the hub announces it on the bus store `settings`, and the editor reads the files again then. The keys are the
//! shipped file's `[[setting]]` tables (`settings/defaults.toml`), the one data the hub defines its copy from.
//!
//! With no hub the change applies at once as the editor's own override level (in memory) and one notice says that it is not
//! saved. An override stays for the session: the editor does not guess when the hub's file has caught up with it.

use crate::link::{Link, Msg};
use runstav::methods::settings::SetDone;
use serde_json::{Value, json};
use skipan::{Level, MACHINE_FILE, USER_FILE};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tidindi::{DedupTag, Life, Notice, Notices};

/// The shipped file: the editor's keys are its `[[setting]]` tables.
const SHIPPED: &str = include_str!("../../settings/defaults.toml");

/// How long the hub has to answer a write.
const WRITE_DEADLINE: Duration = Duration::from_secs(10);

pub mod find;
pub(crate) mod page;
pub(crate) mod view;

/// The files the editor reads (the hub's config folder), and the one it keeps itself.
#[derive(Clone, Debug)]
pub struct Files {
    pub user: PathBuf,
    pub machine: PathBuf,
    /// The list of recent projects (`recent.toml`): the editor's own, in its state folder.
    pub recent: PathBuf,
    /// The folder of the journals of the text that is typed (`<state>/hub/streams`), which the hub's streams service reads.
    pub streams: PathBuf,
    /// The folder of the clipboard's pieces, which only the editor reads; none: only the memory has them.
    pub pieces: Option<PathBuf>,
    /// The folder of what an update put aside (`<data>/backup`), for the page that deletes a text; none: it names none.
    pub backups: Option<PathBuf>,
}

impl Files {
    /// The files in CONFIG, the hub's config folder; the recent list and the journals are in CONFIG too (a run uses
    /// [`Files::recent_in`]).
    pub fn in_dir(config: &Path) -> Files {
        Files {
            user: config.join(USER_FILE),
            machine: config.join(MACHINE_FILE),
            recent: config.join(RECENT_FILE),
            streams: runstav::stores::streams_under(config),
            pieces: None,
            backups: None,
        }
    }

    /// The same files, with the recent list, the journals and the pieces in STATE, the editor's state folder.
    pub fn recent_in(mut self, state: &Path) -> Files {
        self.recent = state.join(RECENT_FILE);
        self.streams = runstav::stores::streams_under(&state.join("hub"));
        self.pieces = Some(state.join("text-history").join("pieces"));
        self
    }
}

/// The name of the recent projects' list.
const RECENT_FILE: &str = "recent.toml";

/// Where a change went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// To the hub: it writes the file and announces it; the editor reads it then.
    Sent,
    /// Into the editor's memory, not saved.
    InMemory,
}

/// The editor's settings.
pub struct Settings {
    inner: Arc<skipan::Settings>,
    link: Option<Link>,
    notices: Arc<Notices>,
    /// The follow of the bus store `settings`: it ends with the settings.
    _follow: Option<saman::Task<()>>,
}

impl Settings {
    /// The settings with no file and no hub: the shipped defaults, and every change in memory.
    pub fn in_memory(notices: Arc<Notices>) -> villa::Result<Settings> {
        Ok(Settings {
            inner: Arc::new(defined()?),
            link: None,
            notices,
            _follow: None,
        })
    }

    /// The settings read from FILES (no wait on the hub), changed through LINK, and read again at each change of the
    /// bus store `settings`.
    pub fn open(
        b: &saman::Blocking,
        files: &Files,
        link: Link,
        notices: Arc<Notices>,
    ) -> villa::Result<Settings> {
        let inner = defined()?;
        inner.attach(Level::User, &files.user)?;
        inner.attach(Level::Machine, &files.machine)?;
        // the user's files can be links (a dotfiles repository): read through them, as the hub does
        for level in [Level::User, Level::Machine] {
            inner.read_files_with(level, Arc::new(skipan::read_own));
        }
        for problem in inner.reload(b)? {
            tracing::warn!("settings: {problem}");
        }
        let inner = Arc::new(inner);
        let follow = follow(&inner, &link);
        Ok(Settings {
            inner,
            link: Some(link),
            notices,
            _follow: Some(follow),
        })
    }

    /// The `skipan` settings, to read. The editor writes none of their files: a change is [`Settings::change`].
    pub fn skipan(&self) -> &skipan::Settings {
        &self.inner
    }

    /// The same settings, shared, for a reader that follows them (the theme switch).
    pub fn shared(&self) -> Arc<skipan::Settings> {
        Arc::clone(&self.inner)
    }

    /// KEY to VALUE, as the user asked. With the hub ready it goes to the hub (and shows when the bus announces it);
    /// else it applies at once in memory, with one notice that it is not saved. A value the setting refuses is an error.
    pub fn change(&self, b: &saman::Blocking, key: &str, value: Value) -> villa::Result<Applied> {
        if let Some(link) = &self.link
            && link.hub().state().is_ready()
        {
            let call = link.hub().call::<_, SetDone>(
                "settings/set",
                &json!({"key": key, "value": value, "level": "user"}),
                WRITE_DEADLINE,
            );
            let (inner, notices, link) = (self.inner.clone(), self.notices.clone(), link.clone());
            let key = key.to_owned();
            link.pool()
                .clone()
                .spawn("app:settings-set", async move {
                    if let Err(e) = call.await {
                        // the hub did not save it: the value stays in memory
                        let why = format!("the hub did not save it: {e}");
                        let name = key.clone();
                        // keeping it in memory writes the notice's file: on the FS class
                        let kept = saman::blocking::FS
                            .run("app:settings-keep", move |b| {
                                keep(b, &inner, &notices, &key, value, &why)
                            })
                            .await;
                        match kept {
                            Ok(Ok(())) => link.tell(Msg::Settings),
                            Ok(Err(e)) | Err(e) => tracing::warn!("setting {name}: {e}"),
                        }
                    } else {
                        // saved: a value that an earlier failed save left in memory would hide it
                        inner.clear_override(&key);
                        link.tell(Msg::Settings);
                    }
                })
                .detach("a write ends with the hub's answer");
            return Ok(Applied::Sent);
        }
        keep(
            b,
            &self.inner,
            &self.notices,
            key,
            value,
            "the hub is not running",
        )?;
        Ok(Applied::InMemory)
    }
}

/// The settings with the shipped keys defined and the files' unknown keys (the hub's) skipped.
fn defined() -> villa::Result<skipan::Settings> {
    let s = skipan::Settings::new();
    s.skip_unknown_keys();
    skipan::define_shipped(&s, SHIPPED)?;
    Ok(s)
}

/// The task that reads the files again when the head of `settings` on the bus moves, and tells the UI thread. A burst of
/// changes wakes it once: the files are read at the newest version. The subscription is queued before this returns.
fn follow(inner: &Arc<skipan::Settings>, link: &Link) -> saman::Task<()> {
    let mut heads = link.hub().heads(&["settings"]);
    let (inner, link) = (Arc::clone(inner), link.clone());
    link.pool()
        .clone()
        .spawn("app:settings-follow", async move {
            while heads.changed().await.is_ok() {
                let s = Arc::clone(&inner);
                match saman::spawn_blocking("app:settings-reload", move |b| s.reload(b)).await {
                    Ok(Ok(problems)) => {
                        for p in problems {
                            tracing::warn!("settings: {p}");
                        }
                    }
                    Ok(Err(e)) | Err(e) => tracing::warn!("the settings did not reload: {e}"),
                }
                link.tell(Msg::Settings);
            }
        })
}

/// KEY's VALUE as the editor's override, with the one notice that it is not saved (WHY says why).
fn keep(
    b: &saman::Blocking,
    inner: &skipan::Settings,
    notices: &Notices,
    key: &str,
    value: Value,
    why: &str,
) -> villa::Result<()> {
    inner.set_override(b, key, value, None, "editor")?;
    notices.post(Notice {
        source: "editor".into(),
        level: tidindi::Level::Warning,
        life: Life::Session,
        title: "A setting is not saved".into(),
        text: format!(
            "`{key}` changed for this session only, and is not saved: {why}. Start the hub, or set it again."
        ),
        key: Some(DedupTag("settings-not-saved".into())),
        ..Notice::default()
    });
    Ok(())
}
