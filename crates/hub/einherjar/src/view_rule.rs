//! What the private view of a chat asks (`gleipnir::view`): the user's deny list, from the list's one owner, and the
//! names of secret files ([`norn::deny::why_private`]). There is no rule of its own. No server of a view is wired yet.
//!
//! In the process of a view the list is the hub's (`SharedDeny::of_hub`): each question is a look at the hub, and with no
//! word from the hub nothing is given out. The hub's events move the list's number, so an open file is judged again.

use std::path::PathBuf;

use gleipnir::view::{Answer, Rule};
use norn::deny::SharedDeny;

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

#[cfg(test)]
mod tests {
    use super::*;
    use gleipnir::view::{Refused, View};
    use std::path::Path;

    fn run(test: impl AsyncFnOnce(&saman::Blocking)) {
        saman::entry(|b| saman::block_on_current(test(b))).unwrap();
    }

    fn private<T: std::fmt::Debug>(got: Result<T, Refused>) {
        assert!(matches!(got, Err(Refused::Private(_))), "{got:?}");
    }

    #[test]
    fn the_users_list_holds_in_a_view_as_it_is_saved() {
        run(async |b| {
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
                let entry = serde_json::json!({"kind": "file", "path": root.join(name)});
                let text = serde_json::json!({"version": 1, "entries": [entry]}).to_string();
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
        run(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            eitri::replace_file(b, &root.join("a.txt"), b"text").unwrap();
            let silent = SharedDeny::of_hub(Box::new(|_| {
                Box::pin(async { Err(villa::Error::unavailable("the hub does not answer")) })
            }));
            let view = View::new(root, DenyRule(silent)).await.unwrap();
            private(view.open(Path::new("a.txt")).await);
            private(view.list(Path::new("")).await);
        });
    }
}
