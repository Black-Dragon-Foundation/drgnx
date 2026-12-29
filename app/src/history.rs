//! The history of files in the editor (docs/develop/history.md): the one owner of the folder `text-history`, started
//! with the editor and ended with it. The journals give it what they drop ([`skra::history`]).

use std::path::Path;

use skra::history::{History, Limits, Why};

use crate::frame::App;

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
        history.set_rule(Box::new(move |_| {
            let keep = settings.get::<bool>("history.keep").unwrap_or(true);
            (!keep).then_some(Why::Off)
        }));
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
