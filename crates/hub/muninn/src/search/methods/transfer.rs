//! The vector packs' two methods (`search/export`, `search/import`): a root's vectors out as a pack, a pack's vectors
//! into this machine's caches. A child of [`super`] so it reads the hub's state as the other methods do.

use super::{Hub, error, internal, pack_error, project_error};
use crate::clock;
use crate::host::Host;
use crate::search as s;
use crate::search::project::Project;
use hrafn_embed::fingerprint::Fingerprint;
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The pack that a question for an export has written. It stays on the disk only when the question ends well: a pack that was
/// written under a list which is not in force any more can hold vectors of a file that the user keeps out now.
#[derive(Default)]
struct Written(Mutex<Option<PathBuf>>);

impl Written {
    /// The question's pack is at PATH now.
    fn at(&self, path: &Path) {
        *saman::lock(&self.0) = Some(path.to_path_buf());
    }

    /// The pack is the answer, so it stays.
    fn stays(&self) {
        *saman::lock(&self.0) = None;
    }

    /// The pack goes, when there is one.
    async fn goes(&self) -> Result<(), Error> {
        let Some(pack) = saman::lock(&self.0).take() else {
            return Ok(());
        };
        let at = pack.clone();
        let gone = clock::blocking(move |b| gone(b, &at)).await;
        gone.map_err(internal)?.map_err(|e| {
            internal(format!(
                "the deny-list changed while the pack {} was written, and it could not be removed ({e}): delete it, it can \
                 hold a file that you keep out",
                pack.display()
            ))
        })
    }
}

impl Drop for Written {
    /// A question that nobody waits for any more has no answer, so its pack goes too.
    fn drop(&mut self) {
        if let Some(pack) = saman::lock(&self.0).take() {
            clock::spawn("search:pack-goes", async move {
                let at = pack.clone();
                match clock::blocking(move |b| gone(b, &at)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => tracing::warn!("search: the pack {} stays: {e}", pack.display()),
                    Err(e) => tracing::warn!("search: the pack {} stays: {e}", pack.display()),
                }
            });
        }
    }
}

/// The file AT is not there after this.
fn gone(b: &saman::Blocking, at: &Path) -> std::io::Result<()> {
    match eitri::fs::remove_file(b, at) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Hub {
    /// `search/export`: the vectors of ROOT's tree (or BRANCH's, or every tree's) as a vector pack.
    pub(super) async fn export(
        &self,
        host: &dyn Host,
        p: &w::ExportParams,
    ) -> Result<w::ExportAnswer, Error> {
        let written = Written::default();
        let asked = self.steady(|| self.export_once(host, p.clone(), &written));
        let answer = asked.await;
        if answer.is_ok() {
            written.stays();
        } else {
            written.goes().await?;
        }
        answer
    }

    /// One try of [`Hub::export`]; its pack is WRITTEN.
    async fn export_once(
        &self,
        host: &dyn Host,
        p: w::ExportParams,
        written: &Written,
    ) -> Result<w::ExportAnswer, Error> {
        // the one of the try before, which the list moved under
        written.goes().await?;
        let all = p.all_trees == Some(true);
        if all && p.branch.is_some() {
            return Err(error(
                ErrorCode::InvalidParams,
                "a branch or all trees, not both",
                Some("branch"),
            ));
        }
        let root = PathBuf::from(p.root.as_str());
        let list = self.deny().await?;
        if list.bypassed().is_some() {
            return Err(error(
                ErrorCode::NotAllowed,
                "no pack is written while you bypass a problem of the deny-list: it can hold a file that you keep out",
                None,
            ));
        }
        let (project, of) = self.view_of(host, &root, false).await?;
        let scope = if all {
            hrafn::ExportScope::AllTrees
        } else if let Some(b) = &p.branch {
            hrafn::ExportScope::View(Self::branch_view(&project, b).await?)
        } else {
            hrafn::ExportScope::View(of.view)
        };
        // without `out` the pack goes into the repo's own `.drgnx/packs/`, under a temporary name until its sha is known
        let given = p.out.as_ref().map(|o| PathBuf::from(o.as_str()));
        let write_to = match &given {
            Some(o) => o.clone(),
            None => {
                let dir = project.base_root().join(".drgnx/packs");
                let d = dir.clone();
                clock::blocking(move |b| eitri::fs::create_dir_all(b, d))
                    .await
                    .map_err(internal)?
                    .map_err(internal)?;
                dir.join(format!("pending-{}.vpack", std::process::id()))
            }
        };
        let created = clock::wall_secs() as i64;
        let history = if p.wants_history() {
            project.history_sync().await.map_err(project_error)?;
            Some(project.history().await.map_err(project_error)?)
        } else {
            None
        };
        let done = s::packs::export_with(
            project.caches(),
            project.store(),
            scope,
            &write_to,
            created,
            (None, None),
            history.as_deref(),
        )
        .await
        .map_err(pack_error)?;
        written.at(&done.path);
        // not the look of this question, which is as old as the question: a long history can be in the pack, and it stays on
        // the disk
        let stands = self.dirs()?.deny.stands(&list).await;
        stands.map_err(|why| internal(format!("no pack is written: {why}")))?;
        let mut path = done.path.clone();
        if given.is_none() {
            let to = write_to.with_file_name(format!("{}.vpack", &done.sha256[..16]));
            let (from, dest) = (write_to.clone(), to.clone());
            clock::blocking(move |b| eitri::fs::rename(b, from, dest))
                .await
                .map_err(internal)?
                .map_err(internal)?;
            written.at(&to);
            path = to;
        }
        Ok(w::ExportAnswer {
            path: runstav::types::AbsPath::new(path.to_string_lossy().into_owned())
                .map_err(internal)?,
            sha256: done.sha256,
            keys: done.keys,
            warning: s::packs::WARNING.to_string(),
        })
    }

    /// `search/import`: FILE's vectors merged into the caches, for the keys a repo store of this machine references.
    pub(super) async fn import(
        self: &Arc<Self>,
        host: &dyn Host,
        p: w::ImportParams,
    ) -> Result<w::ImportAnswer, Error> {
        let dirs = self.dirs()?;
        let caches = dirs.caches.clone();
        if let Some(root) = &p.root {
            let project = self.project(host, Path::new(root.as_str())).await?;
            project.fresh_for_query().await.map_err(project_error)?;
        }
        // what this machine can make query vectors for: the servers that answer, and the built-in model
        let mut known: Vec<Fingerprint> = Vec::new();
        for server in self.servers(host).await {
            if let Some(id) = self.probed(&server).await {
                known.push(id.fp);
            }
        }
        if Self::builtin_on(host)? {
            known.push(s::builtin_identity(hrafn_embed::default_model()).fp);
        }
        // the local engine (Wave 7), when the embed role names it and it may run: its vectors are this machine's too
        if let Some((_, engine)) = self.engine(host).await {
            known.push(engine.identity().fp);
        }
        let mut projects: Vec<Arc<Project>> = Vec::new();
        for slot in self.projects.all() {
            // after the open that runs now
            let read = slot
                .turn(|held| async move {
                    let project = held.as_ref().map(|o| o.project.clone());
                    (held, project)
                })
                .await;
            if let Ok(project) = read {
                projects.extend(project);
            }
        }
        let open: Vec<s::packs::HeldStore<'_>> = projects
            .iter()
            .map(|p| s::packs::HeldStore {
                store: p.store(),
                root: p.base_root(),
            })
            .collect();
        // the open projects' histories as read so far (no read here: a first one of a large repo takes minutes): a
        // pack's history row of a commit none of them has is dropped
        let mut histories = Vec::new();
        for pr in &projects {
            histories.push(pr.history().await.map_err(project_error)?);
        }
        let hist: Vec<&s::history::History> = histories.iter().map(|h| h.as_ref()).collect();
        let now_ms = (clock::wall_secs() * 1000.0) as i64;
        let got = s::packs::import_with(
            &caches,
            Path::new(p.file.as_str()),
            &open,
            &hist,
            &known,
            p.keep_all == Some(true),
            now_ms,
        )
        .await
        .map_err(pack_error)?;
        Ok(w::ImportAnswer {
            fingerprint: got.fingerprint,
            label: got.label,
            keys_in_pack: got.keys_in_pack,
            kept: got.kept,
            skipped_unreferenced: got.skipped_unreferenced,
            already_had: got.already_had,
        })
    }
}
