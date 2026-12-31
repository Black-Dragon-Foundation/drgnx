//! The process of one private view (`private-view serve`): the deny list's rule for `gleipnir::view`, the mount, and the
//! talk with the hub that started it (docs/develop/gleipnir.md, "The private view"). Linux only.
//!
//! - **The rule has no list of its own.** The deny list is the hub's (`SharedDeny::of_hub`): each question is a look at
//!   the hub, and with no word from the hub nothing is given out. The names of secret files are
//!   [`norn::deny::why_private`], as at every other door.
//! - **The talk is one JSON object on each line.** To the hub on stdout: `serving` or `failed`, then `look` for each
//!   look at the list. From the hub on stdin: `answer`, and `moved` when another list is in force. The process ends, and
//!   the mount with it, when stdin closes.

use std::collections::BTreeMap;
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gleipnir::view::serve::mount;
use gleipnir::view::{Answer, Rule, View};
use norn::deny::SharedDeny;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// The deny list as the rule of a view.
pub struct DenyRule(pub SharedDeny);

impl Rule for DenyRule {
    fn refuses(&self, path: PathBuf) -> Answer<'_> {
        Box::pin(async move {
            let list = match self.0.look().await.search() {
                Ok(list) => list,
                Err(why) => return Some(why.to_string()),
            };
            let judged = saman::spawn_blocking("private-view-rule", move |b| {
                let listed = list.refusal(b, &path);
                norn::deny::why_private(b, &path, listed)
            });
            judged.await.unwrap_or_else(|e| Some(e.to_string()))
        })
    }

    fn number(&self) -> u64 {
        self.0.number()
    }
}

/// The looks that wait for the hub's answer, by their number.
#[derive(Default)]
struct Waiting {
    last: u64,
    looks: BTreeMap<u64, oneshot::Sender<villa::Result<Value>>>,
}

fn say(line: &Value) {
    annall::out_line(&line.to_string());
}

fn gone() -> villa::Error {
    villa::Error::unavailable("the hub does not answer")
}

/// The deny list whose looks go to the hub.
fn asks_hub(waiting: Arc<Mutex<Waiting>>) -> SharedDeny {
    SharedDeny::of_hub(Box::new(move |has| {
        let (answer, answered) = oneshot::channel();
        let number = {
            let mut waiting = saman::lock(&waiting);
            waiting.last += 1;
            let number = waiting.last;
            waiting.looks.insert(number, answer);
            number
        };
        say(&json!({"look": number, "has": has}));
        Box::pin(async move { answered.await.map_err(|_| gone())? })
    }))
}

/// The lines of standard input, until it closes.
fn lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    drop(saman::spawn_thread("private-view:hub", move |_b| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    }));
    rx
}

/// Serve the folder ROOT, a true path, on the folder AT until standard input closes.
pub fn run(b: &saman::Blocking, root: &Path, at: &Path) -> villa::Result<()> {
    saman::apart(
        b,
        "private-view",
        serve(root.to_path_buf(), at.to_path_buf()),
    )?
}

async fn serve(root: PathBuf, at: PathBuf) -> villa::Result<()> {
    let waiting = Arc::new(Mutex::new(Waiting::default()));
    let deny = asks_hub(waiting.clone());
    let pool = saman::Handle::current()?;
    let started = async {
        let view = View::new(root, DenyRule(deny.clone()))
            .await
            .map_err(|e| format!("{e:?}"))?;
        saman::spawn_blocking("private-view-mount", move |_b| mount(view, &at, pool))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    };
    let mounted = match started.await {
        Ok(mounted) => mounted,
        Err(why) => {
            say(&json!({"failed": why}));
            return Err(villa::Error::unavailable(why));
        }
    };
    say(&json!({"serving": true}));
    let mut lines = lines();
    // a look waits for a line of the loop below, so it runs beside it and says here when the new list is in force
    let (moved, mut looked) = mpsc::unbounded_channel();
    loop {
        tokio::select! {
            line = lines.recv() => {
                let Some(line) = line else { break };
                let Ok(line) = serde_json::from_str::<Value>(&line) else { break };
                if let Some(number) = line["answer"].as_u64() {
                    let answer = match line["error"].as_str() {
                        Some(why) => Err(villa::Error::unavailable(why.to_owned())),
                        None => Ok(line["list"].clone()),
                    };
                    let waiter = saman::lock(&waiting).looks.remove(&number);
                    if let Some(waiter) = waiter {
                        saman::delivered(waiter.send(answer), "a look at the deny list");
                    }
                } else if line["moved"] == json!(true) {
                    let (deny, moved) = (deny.clone(), moved.clone());
                    saman::spawn("private-view:look", async move {
                        // a look that fails refuses everything, so the open files are judged again in both cases
                        drop(deny.look().await);
                        saman::delivered(moved.send(()), "a new deny list");
                    })
                    .detach("ends with its answer");
                }
            }
            Some(()) = looked.recv() => mounted.rejudge(),
        }
    }
    drop(mounted);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gleipnir::view::Refused;

    fn run_test(test: impl AsyncFnOnce(&saman::Blocking)) {
        saman::entry(|b| saman::block_on_current(test(b))).unwrap();
    }

    fn private<T: std::fmt::Debug>(got: Result<T, Refused>) {
        assert!(matches!(got, Err(Refused::Private(_))), "{got:?}");
    }

    #[test]
    fn the_users_list_holds_in_a_view_as_it_is_saved() {
        run_test(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let base = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let (home, config, root) = (base.join("home"), base.join("config"), base.join("p"));
            for folder in [&home, &config, &root] {
                eitri::fs::create_dir_all(b, folder).unwrap();
            }
            for name in ["a.txt", "b.txt", "c.txt"] {
                eitri::replace_file(b, &root.join(name), b"text").unwrap();
            }
            let deny = |name: &str| {
                let entry = json!({"kind": "file", "path": root.join(name)});
                let text = json!({"version": 1, "entries": [entry]}).to_string();
                let at = config.join(norn::deny::DENY_FILE);
                eitri::replace_file(b, &at, text.as_bytes()).unwrap();
            };
            deny("a.txt");
            let rule = DenyRule(SharedDeny::load(b, &home, &config));
            let view = View::new(root.clone(), rule).await.unwrap();
            private(view.open(Path::new("a.txt")).await);
            let open = view.open(Path::new("b.txt")).await.unwrap();
            deny("b.txt");
            // the question for another file is the look that brings the new list in force
            view.open(Path::new("c.txt")).await.unwrap();
            private(view.read(&open, 0, 16).await);
            private(view.open(Path::new("b.txt")).await);
            // a list that cannot be read: nothing is given out
            let broken = config.join(norn::deny::DENY_FILE);
            eitri::replace_file(b, &broken, b"no json").unwrap();
            private(view.open(Path::new("c.txt")).await);
        });
    }

    #[test]
    fn no_word_from_the_hub_refuses_every_open() {
        run_test(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            eitri::replace_file(b, &root.join("a.txt"), b"text").unwrap();
            let silent = SharedDeny::of_hub(Box::new(|_| Box::pin(async { Err(gone()) })));
            let view = View::new(root, DenyRule(silent)).await.unwrap();
            private(view.open(Path::new("a.txt")).await);
            private(view.list(Path::new("")).await);
        });
    }
}
