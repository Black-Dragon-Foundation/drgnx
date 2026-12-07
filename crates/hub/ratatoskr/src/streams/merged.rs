//! What git did to a checkout, in its trunk: a merge git made (a job's tree took a task's branch) is one take of the files
//! it changed, by the `git` outside writer, with the cause step `git-merge`. The take is the file on disk as git left it,
//! against the trunk's text, so what the merge changed is what the take holds and the text of both sides stays.

use std::path::PathBuf;

use spor::Store;

/// The cause step of a merge's take.
pub(crate) const STEP: &str = "git-merge";

/// The files `paths` of the checkout `root`, as the trunk of `branch` takes them after git merged there: the events the
/// trunk took.
pub(crate) fn record_merge(
    _st: &mut Store,
    _branch: &str,
    _root: &std::path::Path,
    _paths: &[PathBuf],
) -> villa::Result<u32> {
    Ok(0)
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
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        std::fs::create_dir_all(&root).unwrap();
        let svc = crate::streams::Service::open(
            &dir.path().join("streams"),
            straumr::Bus::new(straumr::Limits::default()),
        )
        .unwrap();
        saman::Executor::new(2).unwrap().block_on(async {
            svc.open_project(&root, "main").await.unwrap();
            let seeded = svc
                .call(|st| -> villa::Result<()> {
                    let (s, user) = (st.trunk("main")?, user_writer(st)?);
                    let evs =
                        whole_text_events(st, s, user, None, Path::new("a.txt"), Some("one\n"))?;
                    st.take(s, &evs, &Cause::default(), TakeFrom::Tool)?;
                    Ok(())
                })
                .await;
            seeded.unwrap().unwrap();
            // git merged a branch that added a line to a.txt and a file b.txt
            eitri::fs::write(root.join("a.txt"), "one\nmerged\n").unwrap();
            eitri::fs::write(root.join("b.txt"), "new\n").unwrap();
            let r = root.clone();
            let paths = vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")];
            let (events, texts, who) = svc
                .call(move |st| -> villa::Result<_> {
                    let events = record_merge(st, "main", &r, &paths)?;
                    let s = st.trunk("main")?;
                    let text = |st: &mut Store, p: &str| {
                        st.text(s, Path::new(p))
                            .map(|t| t.map(|b| String::from_utf8_lossy(&b).into_owned()))
                    };
                    let (a, b) = (text(st, "a.txt")?, text(st, "b.txt")?);
                    let last = st.takes(s)?.pop().expect("a take");
                    let writer = st.writer_at(s, last.index)?.and_then(|w| st.writer_of(w));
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
    }
}
