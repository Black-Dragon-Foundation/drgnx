//! The history of files in the editor (docs/develop/history.md): the one owner of the folder `text-history`, started
//! with the editor and ended with it, and the views that show it. The journals give it what they drop ([`skra::history`]).

pub(crate) mod act;
mod job;
pub(crate) mod page;
pub(crate) mod pointed;
pub(crate) mod source;
pub(crate) mod view;
mod words;

use std::path::Path;
use std::sync::Arc;

use skra::history::{History, Limits, Why};
use tidindi::{DedupTag, Level, Life, Notice, Notices};

use crate::frame::App;

pub(crate) use job::RowId as StepId;

/// The limits that SETTINGS say.
fn limits(settings: &skipan::Settings) -> villa::Result<Limits> {
    let read = |key: &str| settings.get::<i64>(key).map(i64::unsigned_abs);
    Ok(Limits {
        days: read("history.days")?,
        total: read("history.limit-mib")? << 20,
        ..Limits::default()
    })
}

impl App {
    /// The history of the files whose journals are under the streams folder STREAMS is kept in DIR from now on.
    pub(crate) fn keep_history(
        &mut self,
        b: &saman::Blocking,
        dir: &Path,
        streams: &Path,
    ) -> villa::Result<()> {
        let journals = runstav::paths::file_journals_in(streams);
        let limits = limits(self.settings.skipan())?;
        let history = History::start(b, dir.to_path_buf(), journals, limits)?;
        let settings = self.settings.shared();
        history.set_rule(Box::new(move |path| {
            is_off(&settings, path).then_some(Why::Off)
        }));
        say_damaged(history.clone(), self.notices.clone())?;
        self.history = Some(history);
        Ok(())
    }

    /// The history of files, when this editor keeps one.
    pub fn history(&self) -> Option<&History> {
        self.history.as_ref()
    }

    /// What the history owner has to do is done, and it ends. The run loop calls it when the editor ends.
    pub fn end_history(&mut self, b: &saman::Blocking) {
        if let Some(history) = self.history.take() {
            history.end(b);
        }
    }
}

/// Names the damaged history files that the owner of HISTORY could not mask, when its pass over the old ones ends. The wait
/// is on a thread of its own: no start waits for the pass.
fn say_damaged(history: History, notices: Arc<Notices>) -> villa::Result<()> {
    let started = saman::spawn_thread("app:old-history", move |b| {
        for pack in history.masked_old(b) {
            notices.post(Notice {
                source: "history".into(),
                level: Level::Warning,
                title: "A file of the history is damaged".to_owned(),
                text: format!(
                    "{} stays as it is. It can hold an old secret.",
                    pack.display()
                ),
                key: Some(DedupTag(format!("history:damaged:{}", pack.display()))),
                ..Notice::default()
            });
        }
    })?;
    drop(started);
    Ok(())
}

/// Whether SETTINGS keep the file PATH out of the history.
fn is_off(settings: &skipan::Settings, path: &Path) -> bool {
    let keep = settings.get::<bool>("history.keep").unwrap_or(true);
    let out = settings.get::<Vec<String>>("history.leave-out");
    !keep || left_out(&out.unwrap_or_default(), path)
}

/// Whether `history.leave-out` names PATH or a folder of it. Only absolute paths count.
fn left_out(out: &[String], path: &Path) -> bool {
    out.iter()
        .map(Path::new)
        .any(|p| p.is_absolute() && path.starts_with(p))
}

fn said(notices: &Notices, text: &str) {
    notices.post(Notice {
        source: "editor".into(),
        level: tidindi::Level::Info,
        life: Life::Session,
        title: "History".into(),
        text: text.to_owned(),
        key: Some(DedupTag("history-forget".into())),
        ..Notice::default()
    });
}
