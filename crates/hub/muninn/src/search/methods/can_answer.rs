//! Whether a question can have a complete answer now ([`Hub::can_answer`]): what a caller asks before it sends somebody
//! here in place of the files, on each tool call of an agent. It opens no project, so asking costs nothing, and "no" for
//! a project that is not open is the truth: its first question opens it.

use super::{Host, Hub, project_id};
use crate::index::CanAnswer;

impl Hub {
    /// Whether the question Q has a complete answer now; else why not, in words.
    pub(crate) async fn can_answer(&self, host: &dyn Host, q: CanAnswer) -> Result<(), String> {
        let (_, id) = project_id(host, &q.root).await.map_err(|e| e.to_string())?;
        let Some(project) = self.opened(&id) else {
            return Err(
                "the index of this project is not open: its first question opens it".into(),
            );
        };
        project.can_answer(&q).await.map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: real (a hub with its stores and a git repository in a temporary folder); nothing waits.
    use super::super::engine::tests::repo;
    use super::super::kit_tests::rig;
    use super::*;
    use crate::index::AnswerOp;

    /// To ask opens nothing, and an open project is asked itself.
    #[test]
    fn to_ask_whether_a_project_can_answer_does_not_open_it() {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let root = repo(b, dir.path());
                let ask = async || {
                    let q = CanAnswer {
                        root: root.clone(),
                        op: AnswerOp::Read,
                        paths: vec!["a.txt".into()],
                        names: Vec::new(),
                    };
                    hub.can_answer(&*host, q).await
                };
                let said = ask().await.expect_err("nothing is open");
                assert!(said.contains("is not open"), "{said}");
                let id = project_id(&*host, &root).await.unwrap().1;
                assert!(hub.opened(&id).is_none(), "the question opened it");
                hub.project(&*host, &root).await.unwrap();
                // its first pass can still run: whatever it says, it is the project that says it
                let said = format!("{:?}", ask().await);
                assert!(!said.contains("is not open"), "{said}");
                hub.close_projects().await;
                host.end().await;
            })
        })
        .unwrap();
    }
}
