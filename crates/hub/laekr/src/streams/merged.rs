//! What git did to a checkout, in its trunk: a merge git made (a job's tree took a task's branch) is one take of the files
//! it changed, by the `git` outside writer, with the cause step `git-merge`. The take is the file on disk as git left it,
//! against the trunk's text, so what the merge changed is what the take holds and the text of both sides stays.

use spor::RepoBranch;
use std::path::PathBuf;

use spor::{Cause, Store};

use super::door::tool_writer;

/// The cause step of a merge's take.
pub const STEP: &str = "git-merge";

/// The merge git just made in the checkout TARGET (a job's tree), its head then OLD, taken into the trunk of the branch the
/// checkout is on: the files the merge changed. Best effort: a failure is logged, never the merge's.
pub async fn record(f: &dyn crate::host::Host, target: &std::path::Path, old: Option<String>) {
    let (Some(old), Some(svc)) = (old, crate::streams::service_of(f)) else {
        return;
    };
    let t = target.to_path_buf();
    let paths = crate::clock::blocking(move |b| {
        let new = crate::snapshot::head_of(b, &t).filter(|n| *n != old)?;
        let (git_dir, _) = stofn::gitdirs::git_dirs(b, &t)?;
        crate::git_actions::blob::changed_paths(b, &git_dir, &t, &old, &new).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(paths) = paths else { return };
    take(svc, target, paths).await;
}

/// The files `paths` of the checkout `target` that git put back to the text of its index (a discard), taken as git's
/// change. Best effort, as [`record`].
pub async fn restored(f: &dyn crate::host::Host, target: &std::path::Path, paths: &[String]) {
    if let Some(svc) = crate::streams::service_of(f) {
        take(svc, target, paths.to_vec()).await;
    }
}

async fn take(svc: std::sync::Arc<super::Service>, target: &std::path::Path, paths: Vec<String>) {
    let Some(branch) = svc.repo_branch_at(target).await else {
        return;
    };
    let (root, paths): (PathBuf, Vec<PathBuf>) = (
        target.to_path_buf(),
        paths.into_iter().map(PathBuf::from).collect(),
    );
    match svc
        .call(move |b, st| record_merge(b, st, &branch, &root, &paths))
        .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(e)) | Err(e) => {
            tracing::warn!(target = %target.display(), "git's change is not recorded: {e}");
        }
    }
}

/// The files `paths` of the checkout `root`, as the trunk of `branch` takes them after git merged there: the events the
/// trunk took.
pub(crate) fn record_merge(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    root: &std::path::Path,
    paths: &[PathBuf],
) -> villa::Result<u32> {
    let paths: Vec<PathBuf> = paths
        .iter()
        .filter(|p| {
            !p.is_absolute()
                && p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                && !p.starts_with(".git")
        })
        .cloned()
        .collect();
    let s = st.trunk(branch)?;
    let writer = tool_writer(st, "git", root)?;
    let cause = Cause {
        step: Some(STEP.to_owned()),
        ..Cause::default()
    };
    let top = bru::Top::of(b, root);
    Ok(bru::take_disk_dir(b, st, s, &top, &paths, writer, &cause)?.events)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use spor::{Cause, TakeFrom};

    use super::*;
    use crate::streams::edit::{By, whole_text_events};
    use crate::streams::revert::user_writer;

    // pattern: D
    #[test]
    fn a_git_merge_is_one_take_by_the_git_writer() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("work");
            eitri::fs::create_dir_all(b2, &root).unwrap();
            let svc = crate::streams::Service::open(
                b2,
                &dir.path().join("streams"),
                straumr::Bus::new(straumr::Limits::default()),
            )
            .unwrap();
            saman::Executor::new(2).unwrap().block_on(async {
                svc.open_project(&root, "main").await.unwrap();
                let at = root.clone();
                let seeded = svc
                    .call(move |b, st| -> villa::Result<()> {
                        let key = crate::streams::sessions::repo_branch(b, &at, "main");
                        let (s, user) = (st.trunk(&key)?, user_writer(st)?);
                        let evs = whole_text_events(
                            b,
                            st,
                            s,
                            By(user, None),
                            Path::new("a.txt"),
                            Some("one\n"),
                            None,
                        )?;
                        st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
                        Ok(())
                    })
                    .await;
                seeded.unwrap().unwrap();
                // git merged a branch that added a line to a.txt and a file b.txt
                eitri::fs::write_async(root.join("a.txt"), "one\nmerged\n")
                    .await
                    .unwrap();
                eitri::fs::write_async(root.join("b.txt"), "new\n")
                    .await
                    .unwrap();
                let r = root.clone();
                let paths = vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")];
                let (events, texts, who) = svc
                    .call(move |b, st| -> villa::Result<_> {
                        let key = crate::streams::sessions::repo_branch(b, &r, "main");
                        let events = record_merge(b, st, &key, &r, &paths)?;
                        let s = st.trunk(&key)?;
                        let text = |st: &mut Store, p: &str| {
                            st.text(b, s, Path::new(p))
                                .map(|t| t.map(|b| String::from_utf8_lossy(&b).into_owned()))
                        };
                        let (ta, tb) = (text(st, "a.txt")?, text(st, "b.txt")?);
                        let last = st.takes(b, s)?.pop().expect("a take");
                        let writer = st
                            .writer_at(b, s, last.index)?
                            .and_then(|w| st.writer_of(w));
                        Ok((events, (ta, tb), (last.cause.step, writer.map(|w| w.name))))
                    })
                    .await
                    .unwrap()
                    .unwrap();
                assert!(events > 0, "the merge's files were taken");
                assert_eq!(texts.0.as_deref(), Some("one\nmerged\n"));
                assert_eq!(texts.1.as_deref(), Some("new\n"));
                assert_eq!(who.0.as_deref(), Some(STEP));
                assert_eq!(who.1.as_deref(), Some("outside:git"));
            });
        })
        .unwrap();
    }
}
