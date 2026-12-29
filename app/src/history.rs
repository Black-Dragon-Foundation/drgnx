//! The history of files in the editor (docs/develop/history.md): the one owner of the folder `text-history`, started
//! with the editor and ended with it. The journals give it what they drop ([`skra::history`]).

use std::path::Path;

use skra::history::{History, Limits, Why};
use tidindi::{DedupTag, Life, Notice, Notices};

use crate::frame::{App, Changed};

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
            let keep = settings.get::<bool>("history.keep").unwrap_or(true);
            let out = settings
                .get::<Vec<String>>("history.leave-out")
                .unwrap_or_default();
            (!keep || left_out(&out, path)).then_some(Why::Off)
        }));
        self.history = Some(history);
        Ok(())
    }

    /// `history.forget-file` and `history.forget-project`: asks one time, then deletes. With nothing to ask through,
    /// the history stays and a notice says so.
    pub(crate) fn history_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        let history = self
            .history
            .clone()
            .ok_or_else(|| villa::Error::unavailable("This editor keeps no history."))?;
        let whole = id == "history.forget-project";
        let path = if whole {
            let root = self.project.as_ref().map(|p| p.root().to_path_buf());
            root.ok_or_else(|| villa::Error::invalid("No project is open."))?
        } else {
            let view = self.edited_view(os)?;
            self.file_of_view(view)
                .ok_or_else(|| villa::Error::invalid("Open a file first."))?
        };
        let pool = self.link.as_ref().map(|link| link.pool().clone());
        let (Some(pool), Some(ask)) = (pool, self.ask.clone()) else {
            said(&self.notices, NOT_ASKED);
            return Ok(self.all_dirty());
        };
        let notices = self.notices.clone();
        pool.spawn("app:history-forget", async move {
            match confirmed(ask, &path, whole).await {
                Ok(Answer::Delete) => {}
                Ok(Answer::Keep) => return,
                Ok(Answer::Nobody) => return said(&notices, NOT_ASKED),
                Err(e) => return said(&notices, &format!("The history stays: {e}")),
            }
            let done = saman::spawn_blocking("app:history-forget", move |b| {
                if whole {
                    history.forget_project(b, &path)
                } else {
                    history.forget_file(b, &path)
                }
            })
            .await;
            said(
                &notices,
                if matches!(done, Ok(true)) {
                    "The history is deleted."
                } else {
                    "The history could not be deleted."
                },
            );
        })
        .detach("a delete ends with a notice");
        Ok(self.all_dirty())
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

const NOT_ASKED: &str = "The history stays: drgnx cannot ask you yet.";

/// Whether `history.leave-out` names PATH or a folder of it. Only absolute paths count.
fn left_out(out: &[String], path: &Path) -> bool {
    out.iter()
        .map(Path::new)
        .any(|p| p.is_absolute() && path.starts_with(p))
}

enum Answer {
    Delete,
    Keep,
    /// No user answered.
    Nobody,
}

async fn confirmed(ask: spurn::Ask, path: &Path, whole: bool) -> villa::Result<Answer> {
    let (title, of) = if whole {
        ("Delete the history of this project?", "the files under")
    } else {
        ("Delete the history of this file?", "the file")
    };
    let q = spurn::Question::new(
        title,
        &format!(
            "This removes the older changes of {of} {} from drgnx. The files and unsaved text stay.",
            path.display()
        ),
        vec![
            spurn::Choice::new("delete", "Delete the history"),
            spurn::Choice::new("keep", "Keep it"),
        ],
        "keep",
        None,
        spurn::Origin::User,
    )?;
    let a = ask.choose(q).await?;
    Ok(match a.by {
        spurn::AnswerBy::User if a.choice == "delete" => Answer::Delete,
        spurn::AnswerBy::User => Answer::Keep,
        _ => Answer::Nobody,
    })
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

bod::command! {
    id: "history.forget-file",
    title: "Delete the history of this file",
    doc: "Delete the older changes that drgnx kept of the file with the keys. The file and its unsaved text stay.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "history": "forget-file" })),
}

bod::command! {
    id: "history.forget-project",
    title: "Delete the history of this project",
    doc: "Delete the older changes that drgnx kept of all files of the project. The files and unsaved texts stay.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "history": "forget-project" })),
}
