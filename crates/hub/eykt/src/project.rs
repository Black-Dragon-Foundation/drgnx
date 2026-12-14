//! The project of a folder, asked of norn's table (its door): the one definition of a project is norn's.

use std::path::{Path, PathBuf};

use norn::project::{Door, State, Why};
use norn::store::CoordDb;

/// A folder's project as norn's table answers it.
pub struct Found {
    /// The graph entity's id: `project:` and the minted id.
    pub id: String,
    /// The entity's `n`.
    pub n: i64,
    /// The project's main checkout.
    pub root: PathBuf,
}

/// The workspace a session in DIR counts its identities in: its project's id (the same for every checkout of one
/// repository, whatever folder it is in), else DIR itself (a folder in no repository, or git unable to answer).
pub async fn workspace_of(db: &CoordDb, dir: &Path) -> String {
    match project_of(db, dir).await {
        Ok(Some(found)) => found.id,
        _ => dir.to_string_lossy().into_owned(),
    }
}

/// The project of DIR through norn's door (a minted id, never made up by the caller): `None` outside a git repository;
/// an error naming git when git cannot answer or the folder matches two projects, which a caller never reads as "no
/// project".
pub async fn project_of(db: &CoordDb, dir: &Path) -> villa::Result<Option<Found>> {
    let who = Door::new(db.clone()).identify(dir).await.map_err(|e| {
        villa::Error::new(e.kind(), format!("the project of {}: {e}", dir.display()))
    })?;
    found(who, dir)
}

/// [`project_of`] for a caller that answers `None` for a folder that is no repository anyway (an outside agent's attach):
/// such a folder is never written to the table, so the answer waits for no commit.
pub async fn repo_of(db: &CoordDb, dir: &Path) -> villa::Result<Option<Found>> {
    let who = Door::new(db.clone())
        .identify_repo(dir)
        .await
        .map_err(|e| {
            villa::Error::new(e.kind(), format!("the project of {}: {e}", dir.display()))
        })?;
    who.map_or(Ok(None), |who| found(who, dir))
}

/// The answer for WHO, the door's identity of DIR.
fn found(who: norn::project::Identity, dir: &Path) -> villa::Result<Option<Found>> {
    // a place the table knows keeps its project while git is slow, but a project's hooks can be guards: never an answer
    // from a git that did not answer
    if let Some(why) = &who.git_error {
        return Err(villa::Error::unavailable(format!(
            "the project of {}: {why}",
            dir.display()
        )));
    }
    Ok(match who.state {
        State::Provisional(Why::NoGit) => None,
        _ => Some(Found {
            id: format!("project:{}", who.id),
            n: who.n,
            root: who.root,
        }),
    })
}
