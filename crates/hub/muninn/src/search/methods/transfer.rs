//! The vector packs' two methods (`search/export`, `search/import`): a root's vectors out as a pack, a pack's vectors
//! into this machine's caches. A child of [`super`] so it reads the hub's state as the other methods do.

use super::{Hub, error, internal, pack_error, project_error};
use crate::clock;
use crate::host::Host;
use crate::search as s;
use crate::search::packs::Pending;
use crate::search::project::Project;
use hrafn_embed::fingerprint::Fingerprint;
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The pack that a question for an export makes, under its temporary name from before the first byte. It gets its last
/// name only when the question ends well: a pack that was written under a list which is not in force any more can hold
/// vectors of a file that the user keeps out now.
#[derive(Default)]
struct Written(Mutex<Option<Arc<Pending>>>);

impl Written {
    /// The question's pack is PACK.
    fn holds(&self, pack: Arc<Pending>) {
        *saman::lock(&self.0) = Some(pack);
    }

    fn pack(&self) -> Option<Arc<Pending>> {
        saman::lock(&self.0).clone()
    }

    /// The pack goes, when there is one.
    async fn goes(&self) -> Result<(), Error> {
        self.goes_with(Pending::gone).await
    }

    /// [`Written::goes`] by REMOVE. The pack is the question's until it is gone: the look of a try can end a question during
    /// the removal ([`Hub::steady`]), which cancels a removal that did not begin yet.
    async fn goes_with(
        &self,
        remove: impl FnOnce(&saman::Blocking, &Path) -> std::io::Result<()> + Send + 'static,
    ) -> Result<(), Error> {
        let Some(pack) = self.pack() else {
            return Ok(());
        };
        let at = pack.path().to_path_buf();
        let gone = clock::blocking(move |b| remove(b, &at)).await;
        gone.map_err(internal)?.map_err(|e| {
            internal(format!(
                "the deny-list changed while the pack {} was written, and it could not be removed ({e}): delete it, it can \
                 hold a file that you keep out",
                pack.path().display()
            ))
        })?;
        pack.kept();
        saman::lock(&self.0).take();
        Ok(())
    }
}

/// One try's pack: its answer, which names the last name.
struct Made {
    answer: w::ExportAnswer,
    to: PathBuf,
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
        let made = match answer {
            Ok(made) => made,
            Err(e) => {
                written.goes().await?;
                return Err(e);
            }
        };
        // the last step: from the rename on the export is done, and a file that was there before is replaced only here
        let Some(pack) = written.pack() else {
            return Err(internal("the export wrote no pack"));
        };
        let to = made.to.clone();
        let named =
            clock::blocking(move |b| eitri::fs::rename(b, pack.path(), &to).map(|()| pack.kept()))
                .await;
        if let Err(e) = named.map_err(internal).and_then(|r| r.map_err(internal)) {
            written.goes().await?;
            return Err(e);
        }
        Ok(made.answer)
    }

    /// One try of [`Hub::export`]; its pack is WRITTEN.
    async fn export_once(
        &self,
        host: &dyn Host,
        p: w::ExportParams,
        written: &Written,
    ) -> Result<Made, Error> {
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
        // without `out` the pack goes into the repo's own `.drgnx/packs/`, under its sha
        let given = p.out.as_ref().map(|o| PathBuf::from(o.as_str()));
        let dir = project.base_root().join(".drgnx/packs");
        let pending = match &given {
            Some(o) => Pending::beside(o),
            None => {
                let d = dir.clone();
                clock::blocking(move |b| eitri::fs::create_dir_all(b, d))
                    .await
                    .map_err(internal)?
                    .map_err(internal)?;
                Pending::beside(&dir.join("pack.vpack"))
            }
        };
        written.holds(pending.clone());
        let created = clock::wall_secs() as i64;
        let history = if p.wants_history() {
            project.history_sync().await.map_err(project_error)?;
            Some(project.history().await.map_err(project_error)?)
        } else {
            None
        };
        let done = s::packs::export_held(
            project.caches(),
            project.store(),
            scope,
            (pending.path(), Some(pending.clone())),
            created,
            (None, None),
            history.as_deref(),
        )
        .await
        .map_err(pack_error)?;
        // not the look of this question, which is as old as the question: a long history can be in the pack, and it stays on
        // the disk
        let stands = self.dirs()?.deny.stands(&list).await;
        stands.map_err(|why| internal(format!("no pack is written: {why}")))?;
        let to = given.unwrap_or_else(|| dir.join(format!("{}.vpack", &done.sha256[..16])));
        let answer = w::ExportAnswer {
            path: runstav::types::AbsPath::new(to.to_string_lossy().into_owned())
                .map_err(internal)?,
            sha256: done.sha256,
            keys: done.keys,
            warning: s::packs::WARNING.to_string(),
        };
        Ok(Made { answer, to })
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

#[cfg(test)]
mod tests {
    //! test-pattern: handshake (C): the removal and the write each wait on a gate that the test holds; each wait is bounded.

    use super::*;
    use crate::search::packs::held_write;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::oneshot;

    const LIMIT: Duration = Duration::from_secs(30);

    fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
    }

    /// The removal that a try's end cancels half-way is not forgotten: the question still removes the pack.
    #[test]
    fn a_pack_whose_removal_is_ended_is_still_the_questions_to_remove() {
        run(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("pending.vpack");
            eitri::fs::write(b, &file, "rows").unwrap();
            let written = Written::default();
            written.holds(Pending::at(file.clone()));
            let (started, starts) = oneshot::channel();
            let (go, goes) = mpsc::channel::<()>();
            // held at its start until the test is over, so it removes nothing
            let held = written.goes_with(move |b, _| {
                annall::done(started.send(()), "the removal started");
                annall::done(saman::recv_timeout(b, &goes, LIMIT), "the gate");
                Ok(())
            });
            tokio::select! {
                biased;
                r = held => panic!("{r:?}"),
                s = starts => s.unwrap(),
            }
            written.goes().await.unwrap();
            assert!(eitri::fs::metadata(b, &file).is_err());
            drop(go);
        });
    }

    /// The caller goes away while the pack is written: the writer ends after it, and no file stays.
    #[test]
    fn a_pack_written_after_its_caller_left_is_removed() {
        run(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("pending.vpack");
            let pack = Pending::at(file.clone());
            let written = Written::default();
            written.holds(pack.clone());
            let (started, starts) = oneshot::channel();
            let (ended, ends) = oneshot::channel();
            let (go, goes) = mpsc::channel::<()>();
            let at = file.clone();
            let question = held_write(
                Some(pack),
                move |b| {
                    annall::done(started.send(()), "the write started");
                    saman::recv_timeout(b, &goes, LIMIT).unwrap();
                    eitri::fs::write(b, &at, "rows").unwrap();
                },
                move || {
                    annall::done(ended.send(()), "the write ended");
                },
            );
            tokio::select! {
                biased;
                r = question => panic!("{r:?}"),
                s = starts => s.unwrap(),
            }
            drop(written);
            go.send(()).unwrap();
            ends.await.unwrap();
            assert!(eitri::fs::metadata(b, &file).is_err());
        });
    }
}
