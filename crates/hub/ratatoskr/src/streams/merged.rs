//! What git did to a checkout, in its trunk: a merge git made (a job's tree took a task's branch) is one take of the files
//! it changed, by the `git` outside writer, with the cause step `git-merge`. The take is the file on disk as git left it,
//! against the trunk's text, so what the merge changed is what the take holds and the text of both sides stays.

use std::path::PathBuf;

use spor::{Cause, Store};

/// The cause step of a merge's take.
pub(crate) const STEP: &str = "git-merge";

/// The merge git just made in the checkout TARGET (a job's tree), its head then OLD, taken into the trunk of the branch the
/// checkout is on: the files the merge changed. Best effort: a failure is logged, never the merge's.
pub(crate) async fn record(f: &crate::front::Front, target: &std::path::Path, old: Option<String>) {
    let (Some(old), Some(svc)) = (old, crate::streams::service_of(f)) else {
        return;
    };
    let t = target.to_path_buf();
    let paths = crate::clock::blocking(move |b| {
        let new = crate::timeline::snapshot::head_of(b, &t).filter(|n| *n != old)?;
        let (git_dir, _) = stofn::gitdirs::git_dirs(b, &t)?;
        crate::git_actions::blob::changed_paths(&git_dir, &t, &old, &new).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(paths) = paths else { return };
    let Some(branch) = svc
        .opened_branch(target)
        .or_else(|| crate::streams::sessions::head_branch(target))
    else {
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
            tracing::warn!(target = %target.display(), "the merge is not recorded: {e}");
        }
    }
}

/// The files `paths` of the checkout `root`, as the trunk of `branch` takes them after git merged there: the events the
/// trunk took.
pub(crate) fn record_merge(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &str,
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
    let writer = bru::outside_writer(st, "git")?;
    let seen = st.stream_version(b, s)?;
    let cause = Cause {
        step: Some(STEP.to_owned()),
        ..Cause::default()
    };
    let by = bru::By {
        writer,
        seen: &seen,
        cause: &cause,
    };
    Ok(bru::ingest_dir(b, st, s, root, &paths, by)?.events)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use spor::{Cause, TakeFrom};

    use super::*;
    use crate::streams::edit::whole_text_events;
    use crate::streams::revert::user_writer;

    // pattern: D
    #[test]
    fn a_git_merge_is_one_take_by_the_git_writer() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("work");
            std::fs::create_dir_all(&root).unwrap();
            let svc = crate::streams::Service::open(
                b2,
                &dir.path().join("streams"),
                straumr::Bus::new(straumr::Limits::default()),
            )
            .unwrap();
            saman::Executor::new(2).unwrap().block_on(async {
                svc.open_project(&root, "main").await.unwrap();
                let seeded = svc
                    .call(|b, st| -> villa::Result<()> {
                        let (s, user) = (st.trunk("main")?, user_writer(st)?);
                        let evs = whole_text_events(
                            b,
                            st,
                            s,
                            user,
                            None,
                            Path::new("a.txt"),
                            Some("one\n"),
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
                        let events = record_merge(b, st, "main", &r, &paths)?;
                        let s = st.trunk("main")?;
                        let text = |st: &mut Store, p: &str| {
                            st.text(b, s, Path::new(p))
                                .map(|t| t.map(|b| String::from_utf8_lossy(&b).into_owned()))
                        };
                        let (a, b) = (text(st, "a.txt")?, text(st, "b.txt")?);
                        let last = st.takes(b, s)?.pop().expect("a take");
                        let writer = st
                            .writer_at(b, s, last.index)?
                            .and_then(|w| st.writer_of(w));
                        Ok((events, (a, b), (last.cause.step, writer.map(|w| w.name))))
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
