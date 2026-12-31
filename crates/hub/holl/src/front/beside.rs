//! The part of a connection's line that runs a slow call beside it ([`crate::turns`]).

use super::*;

impl Front {
    /// The front that a call beside a connection's line shares.
    pub(crate) fn know_self(self: &Arc<Self>) {
        self.me.get_or_init(|| Arc::downgrade(self));
    }

    /// Answers CALL, which LINE holds: here, or beside the line when its method is a slow one.
    pub(super) async fn run(&self, s: &mut Session, out: &Arc<Outbox>, line: &str, call: Call) {
        // a front with no owner that shares it runs every call here. So does a hub under the test sequencer: it serves
        // one call at a time, and writes an answer only as part of the step that asked.
        let me = self.me.get().and_then(std::sync::Weak::upgrade);
        #[cfg(feature = "test-hooks")]
        let me = me.filter(|_| crate::sequencer::current().is_none());
        let beside = me.zip(crate::turns::lane_of(call.method.name, line));
        let Some((me, lane)) = beside else {
            return self.answer(s, out, call).await;
        };
        match self.turns.take(s.conn, &lane) {
            Ok(turn) => {
                let (mut s, out) = (s.aside(), out.clone());
                s.replaced = Some(turn.replaced());
                crate::clock::spawn("front:beside", async move {
                    let turn = turn.wait().await;
                    // a listing whose connection is gone would leave a watch that nothing ends
                    if !(turn.gone() && call.method.name == "explorer/list") {
                        me.answer(&mut s, &out, call).await;
                    }
                    drop(turn);
                });
            }
            Err(crate::turns::Full) => {
                let error = Error::new(
                    ErrorCode::Unavailable,
                    "Too many calls wait for the hub. This call did not run: send it again.",
                );
                self.refused(s.conn, s.class, Some(call.method.name), &error);
                if let Some(id) = call.id {
                    let name = Some(call.method.name);
                    out.push(answer_line(s.conn, name, id, Err(error), call.ignored));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{answers, front_on};
    use super::*;
    use crate::hello::Socket;
    use serde_json::json;
    use std::time::Duration;

    /// Proves: while a git that hangs runs, the same connection gets its answers to `ping` and `term/key`; a second
    /// call of the same repository waits for the first and is answered after it.
    #[test]
    fn a_git_that_hangs_holds_no_other_call_and_keeps_the_order() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("r");
            let release = dir.path().join("release");
            let filter = format!(
                "while [ ! -f '{}' ]; do sleep 0.02; done; cat",
                release.display()
            );
            let at = root.clone();
            crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, &at).unwrap();
                for args in [
                    &["init", "-q"][..],
                    &["config", "filter.slow.clean", &filter],
                ] {
                    let done = crate::proc::Command::new("git")
                        .args(args)
                        .current_dir(&at)
                        .status(b)
                        .unwrap();
                    assert!(done.success(), "git {args:?}");
                }
                eitri::fs::write(b, at.join(".gitattributes"), "slow filter=slow\n").unwrap();
                eitri::fs::write(b, at.join("slow"), "x\n").unwrap();
                eitri::fs::write(b, at.join("other"), "y\n").unwrap();
            })
            .await
            .unwrap();
            let f = Arc::new(front_on(dir.path()).await);
            f.know_self();
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let out = Arc::new(Outbox::new(s.conn));
            let stage = |id: u32, path: &str| {
                json!({"id": id, "method": "git/stage", "params": {"root": root, "paths": [path]}})
                    .to_string()
            };
            f.line(&mut s, &out, &stage(1, "slow")).await;
            f.line(&mut s, &out, &stage(2, "other")).await;
            f.line(&mut s, &out, r#"{"id":3,"method":"ping"}"#).await;
            let key = r#"{"id":4,"method":"term/key","params":{"id":"none","key":"a"}}"#;
            f.line(&mut s, &out, key).await;
            let ids = |all: &[Value]| all.iter().map(|a| a["id"].clone()).collect::<Vec<_>>();
            assert_eq!(ids(&answers(&out)), [json!(3), json!(4)]);
            let at = release.clone();
            crate::clock::blocking(move |b| eitri::fs::write(b, &at, "").unwrap())
                .await
                .unwrap();
            let mut got = Vec::new();
            stund::real::timeout(Duration::from_secs(60), async {
                while got.len() < 2 {
                    got.extend(answers(&out));
                    stund::real::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the calls of the repository end");
            assert_eq!(ids(&got), [json!(1), json!(2)]);
            assert!(got.iter().all(|a| a.get("error").is_none()), "{got:?}");
            f.end_now().await;
        })
    }
}
