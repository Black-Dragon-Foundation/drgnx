//! The mirrors worker (`docs/develop/records.md`, "Who edits a mirror"): the hub's one sender of mirror events (the OS
//! watch, the follower's record changes, claims, adoption, the user's answers, the start-up pass).  Every move holds
//! the mirrors' queue ([`super::mirror`]), so no two moves ever run at once and they run in the order they came: no
//! gate or timer map is kept.  Every move is broadcast as one `mirror-state`, and the hooks' mirrors list is written
//! through whenever the set of mirrors changes.  The file changes come from the OS watch on the mirrors' folders
//! (`ratatoskr::records::watch`), never from a poll.

use super::mirror::{self, DetachWhy, Event, State};
use norn::store::CoordDb;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Who hears each move: the event's name and body (the hub broadcasts them).
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The mirrors worker of one store.
#[derive(Clone)]
pub struct Worker {
    /// Whose lane every move takes (the one the hub holds).
    mirrors: super::Mirrors,
    db: CoordDb,
    hub: PathBuf,
    emit: Emit,
}

/// The broadcast body of PATH's STATE: its path, state word and hold reason.
pub fn state_body(path: &Path, state: &State) -> Value {
    json!({
        "path": path.to_string_lossy(),
        "state": state.word(),
        "reason": state.reason(),
    })
}

impl Worker {
    /// The worker over DB, its moves in MIRRORS' lane, its mirrors list under HUB (the hub's state folder), telling
    /// EMIT of each move.
    pub fn start(mirrors: super::Mirrors, db: CoordDb, hub: PathBuf, emit: Emit) -> Worker {
        Worker {
            mirrors,
            db,
            hub,
            emit,
        }
    }

    pub fn db(&self) -> &CoordDb {
        &self.db
    }

    /// EVENT for the mirror at PATH, after every event sent before it: the mirror's state after it.
    pub async fn send(&self, path: &Path, event: Event) -> villa::Result<State> {
        let sent = self.moved(path, event).await;
        self.tell_kept();
        sent
    }

    async fn moved(&self, path: &Path, event: Event) -> villa::Result<State> {
        let db = &self.db;
        let lane = self.mirrors.lane();
        let changes_set = matches!(event, Event::Adopt | Event::Forget(_));
        let s = match event {
            Event::Adopt => adopt(lane, db, path).await?,
            Event::FileSeen { author } => mirror::file_seen(lane, db, path, author).await?,
            Event::RecordsChanged => mirror::records_changed(lane, db, path).await?,
            Event::Resolve(r) => mirror::resolve(lane, db, path, r).await?,
            Event::Forget(why) => mirror::forget(lane, db, path, why).await?,
            Event::Restart => mirror::restart_one(lane, db, path).await?,
            Event::Written { .. } => {
                return Err(villa::Error::invalid(
                    "`written` is the render's own move, never sent",
                ));
            }
        };
        (self.emit)("mirror-state", state_body(path, &s));
        if changes_set {
            self.write_list().await?;
        }
        Ok(s)
    }

    /// Every mirror finished from its row (the hub's start), each one told; then the list written.
    pub async fn restart(&self) -> villa::Result<Vec<(PathBuf, State)>> {
        let all = mirror::restart(self.mirrors.lane(), &self.db).await;
        // also when a mirror failed: the ones before it may have kept a save
        self.tell_kept();
        let all = all?;
        for (p, s) in &all {
            (self.emit)("mirror-state", state_body(p, s));
        }
        self.write_list().await?;
        Ok(all)
    }

    /// Another deny list is in force: the mirrors that ended are looked at again too, because one of them may have a text in
    /// its swap file that waited ([`mirror::look_at_ended`]).
    pub async fn look_at_ended(&self) -> villa::Result<()> {
        let looked = mirror::look_at_ended(self.mirrors.lane(), &self.db).await;
        self.tell_kept();
        looked
    }

    /// The user hears of the saves that the moves put beside their files since the last word: one notice, with the number
    /// of files.
    pub fn tell_kept(&self) {
        let n = self.mirrors.lane().take_kept();
        if n > 0 {
            let body = json!({
                "source": "hub",
                "level": "warning",
                "key": "records-save-kept",
                "life": "event",
                "text": mirror::saves_beside(n),
            });
            (self.emit)("notice", body);
        }
    }

    /// The hooks' list (`mirrors.json`): every mirror that is not detached.
    pub async fn write_list(&self) -> villa::Result<()> {
        let live = mirror::live(&self.db).await?;
        let file = list_file(&self.hub);
        if let Some(dir) = file.parent() {
            let at = dir.to_path_buf();
            crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, &at)
                    .map_err(|e| villa::Error::internal(format!("{}: {e}", at.display())))
            })
            .await??;
        }
        let body = json!({
            "mirrors": live.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        });
        eitri::fs::write_async(&file, format!("{body}\n"))
            .await
            .map_err(|e| villa::Error::internal(format!("{}: {e}", file.display())))
    }
}

/// The file at PATH adopted (again): under the root its row names, else the folder above its `docs/`.
async fn adopt(lane: &mirror::MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<State> {
    let root = match mirror::root_of(db, path).await? {
        Some(r) => r,
        None => path
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "docs"))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                villa::Error::invalid(format!(
                    "{} is under no `docs/` folder: adopt it with `records adopt`",
                    path.display()
                ))
            })?,
    };
    let ledger = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".ledger.md"));
    let r = super::adopt::adopt(lane, db, &root, &[path.to_path_buf()], false, ledger).await?;
    if let Some(p) = r.problems.first() {
        return Err(villa::Error::invalid(p.to_string()));
    }
    mirror::state(db, path)
        .await?
        .ok_or_else(|| villa::Error::internal(format!("{} was not adopted", path.display())))
}

/// A detach reason by its word (`forgot`, `ignored`, `too-big`).
pub fn detach_why(word: &str) -> Option<DetachWhy> {
    serde_json::from_value(json!(word)).ok()
}

/// The mirrors list the hooks read (`<hub state>/records/mirrors.json`), written through by the move that adds or ends
/// a mirror: its path under HUB.
pub fn list_file(hub: &Path) -> PathBuf {
    hub.join("records/mirrors.json")
}

#[cfg(test)]
mod tests;
