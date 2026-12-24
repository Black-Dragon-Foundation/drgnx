//! The merge queue's tools for a bound outside agent (work tracking §7): `queue_read` (the queue, in order, with each
//! merge's tasks and waits) and `queue_write` (add, order, gating, ready, refuse), in `runstav::methods::queue`'s shapes.
//! A write is the manager's: the guard reads the caller's role again at every call (the tool table's `Manager` row;
//! `norn::bindings::role_at`, the nearest binding of the folder or one above it).

use mimir::BoxFuture;
use mimir::Tool;
use runstav::methods::Empty;
use runstav::methods::queue::QueueWrite;
use serde_json::json;

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity};
use norn::write::merges::{self, NewMerge};

fn rows(conn: &urdr::Connection) -> Result<serde_json::Value, norn::store::CoordError> {
    let all: Vec<serde_json::Value> = merges::list(conn)?
        .into_iter()
        .map(|m| {
            let reason = match &m.state {
                norn::lifecycle::merge::State::Refused { why } => Some(why.text()),
                _ => None,
            };
            json!({"id": m.id, "repo": m.repo, "branch": m.branch, "head": m.head, "target": m.target,
                   "state": m.state.word(), "position": m.position, "tasks": m.tasks, "waits_for": m.waits_for,
                   "gate_run": m.gate_run, "reason": reason})
        })
        .collect();
    Ok(json!({ "merges": all }))
}

pub struct QueueRead;

impl CoordTool for QueueRead {
    type Args = Empty;
    const NAME: &'static str = "queue_read";
    const DESCRIPTION: &'static str = "The merge queue: open merges in order with their tasks and waits, then landed and refused ones.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        _who: &'a Identity,
        _args: Empty,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            coord
                .db()
                .read(rows)
                .await
                .map(|v| v.to_string())
                .map_err(|e| e.to_string())
        })
    }
}

/// `queue_write`'s arguments: one object for every op (an MCP tool's input is an object).
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct QueueWriteArgs {
    /// add, order, gating, ready or refuse
    op: String,
    /// The merge (all but add)
    id: Option<String>,
    /// add: a folder of the repository (default: the folder you work in)
    repo: Option<String>,
    /// add: the branch, its head commit and the target branch
    branch: Option<String>,
    head: Option<String>,
    target: Option<String>,
    /// add: the tasks it carries
    tasks: Option<Vec<String>>,
    /// add: merges that land first
    waits_for: Option<Vec<String>>,
    /// order: 1 is next
    position: Option<u32>,
    /// gating: the gate run; ready: the green run on the head
    run: Option<String>,
    /// refuse: why
    reason: Option<String>,
}

/// A's op as the wire's change; an add's repository is HOME (the caller's folder) when it names none.
fn change(a: QueueWriteArgs, home: Option<&std::path::Path>) -> Result<QueueWrite, String> {
    let need = |v: Option<String>, what: &str| v.ok_or_else(|| format!("{} needs {what}", a.op));
    Ok(match a.op.as_str() {
        "add" => QueueWrite::Add {
            repo: need(
                a.repo
                    .clone()
                    .or_else(|| home.map(|h| h.to_string_lossy().into_owned())),
                "repo",
            )?,
            branch: need(a.branch.clone(), "branch")?,
            head: need(a.head.clone(), "head")?,
            target: need(a.target.clone(), "target")?,
            tasks: a.tasks.clone().unwrap_or_default(),
            waits_for: a.waits_for.clone().unwrap_or_default(),
        },
        "order" => QueueWrite::Order {
            id: need(a.id.clone(), "id")?,
            position: a.position.ok_or("order needs position")?,
        },
        "gating" => QueueWrite::Gating {
            id: need(a.id.clone(), "id")?,
            run: need(a.run.clone(), "run")?,
        },
        "ready" => QueueWrite::Ready {
            id: need(a.id.clone(), "id")?,
            run: need(a.run.clone(), "run")?,
        },
        "refuse" => QueueWrite::Refuse {
            id: need(a.id.clone(), "id")?,
            reason: need(a.reason.clone(), "reason")?,
        },
        other => {
            return Err(format!(
                "{other:?} is not a queue op: add, order, gating, ready or refuse"
            ));
        }
    })
}

pub struct QueueWriteTool;

impl CoordTool for QueueWriteTool {
    type Args = QueueWriteArgs;
    const NAME: &'static str = "queue_write";
    const DESCRIPTION: &'static str = "Change the merge queue (the manager's): op add, order, gating, ready (needs a green run on the head) or refuse.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: QueueWriteArgs,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let home = match who {
                Identity::Outside { home, .. } => home.clone(),
                _ => None,
            };
            let args = change(args, home.as_deref())?;
            // an add's folder as its repository's common git dir, read before the write (git never runs under it)
            let repo = match &args {
                QueueWrite::Add { repo, .. } => {
                    let dir = std::path::PathBuf::from(repo);
                    let found = saman::spawn_blocking("queue-repo", move |b| {
                        norn::project::repo_of(b, &dir)
                    })
                    .await
                    .map_err(|e| format!("git: {e}"))?
                    .map_err(|e| format!("git: {e}"))?;
                    Some(found.ok_or_else(|| format!("{repo} is not in a git repository"))?)
                }
                _ => None,
            };
            // only a manager gets here: the guard read the role (the tool table's `Manager` row)
            let watched = integration_branches(coord);
            let caller =
                norn::scope::Caller::from_identity(who, &norn::project::ProjectCache::default());
            let id = coord
                .db()
                .write(who.tx_meta("mcp:queue_write"), move |tx| {
                    Ok(match args {
                        QueueWrite::Add {
                            repo: _,
                            branch,
                            head,
                            target,
                            tasks,
                            waits_for,
                        } => merges::add(
                            tx,
                            &caller,
                            NewMerge {
                                repo: repo.unwrap_or_default(),
                                branch,
                                head,
                                target,
                                tasks,
                                waits_for,
                            },
                            &watched,
                        )?,
                        QueueWrite::Order { id, position } => {
                            merges::order(tx, &id, position)?;
                            id
                        }
                        QueueWrite::Gating { id, run } => {
                            merges::gating(tx, &id, &run)?;
                            id
                        }
                        QueueWrite::Ready { id, run } => {
                            merges::ready(tx, &id, &run)?;
                            id
                        }
                        QueueWrite::Refuse { id, reason } => {
                            merges::refuse(tx, &id, &reason)?;
                            id
                        }
                    })
                })
                .await
                .map_err(|e| e.to_string())?;
            coord.hub().notify();
            Ok(json!({ "id": id }).to_string())
        })
    }
}

/// The integration branches (`work.integration-branches`) as the hub read them; a hub that names none (no settings)
/// gives the shipped default, `main` and `master`, as the records' ledger reader does.
fn integration_branches(coord: &Coord) -> Vec<String> {
    let names = ["work.integration-branches".to_owned()];
    let rows = coord.hub().known_settings(Some(names.as_slice()));
    rows.iter()
        .find(|r| r["name"] == "work.integration-branches")
        .and_then(|r| r["value"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| vec!["main".to_owned(), "master".to_owned()])
}

/// This file's tools.
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![guarded(QueueRead), guarded(QueueWriteTool)]
}

#[cfg(test)]
mod tests {
    use super::super::guard::MANAGERS_ONLY;
    use super::*;
    use norn::matrix::Role;
    use norn::scope::testkit::{db, user, write};
    use std::path::PathBuf;

    /// A hub session writes the queue when the hub says its role is manager; a worker's call is the managers-only refusal.
    #[test]
    fn a_manager_session_writes_the_queue_and_a_worker_session_does_not() {
        use crate::SessionRow;
        use std::sync::Arc;

        struct Roles;
        impl crate::Hub for Roles {
            fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
                Box::pin(async { None })
            }
            fn notify(&self) {}
            fn session_role<'a>(&'a self, sid: &'a str) -> BoxFuture<'a, Option<Role>> {
                let role = match sid {
                    "m1" => Some(Role::Manager),
                    "w1" => Some(Role::Worker),
                    _ => None,
                };
                Box::pin(async move { role })
            }
        }
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let coord = Arc::new(Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                Arc::new(Roles),
            ));
            let session = |sid: &str| Identity::Session {
                agent: "ada".into(),
                sid: sid.into(),
                profile: None,
                job: None,
                task: None,
                home: dir.path().to_path_buf(),
            };
            // through the guard, as every call comes
            let write = guarded(QueueWriteTool);
            let call = |sid: &'static str| {
                let ctx = (coord.clone(), session(sid));
                let write = &write;
                async move {
                    match write
                        .call(
                            &ctx,
                            json!({"op": "order", "id": "merge:none", "position": 1}),
                        )
                        .await
                    {
                        mimir::ToolResult::Err(text) => Err(text),
                        _ => Ok(()),
                    }
                }
            };
            let refused =
                |r: &Result<(), String>| r.as_ref().is_err_and(|e| e.contains(MANAGERS_ONLY));
            let worker = call("w1").await;
            assert!(refused(&worker), "{worker:?}");
            let unknown = call("x9").await;
            assert!(refused(&unknown), "{unknown:?}");
            // the manager passes the check: what it asked for (a merge that is not there) is what fails
            let manager = call("m1").await;
            assert!(manager.is_err() && !refused(&manager), "{manager:?}");
        })
    }

    /// A hub whose every session is a manager; the project of FOLDER has the branches BRANCHES, or settings that cannot be
    /// read.
    struct OneProject {
        folder: PathBuf,
        branches: Result<Vec<String>, String>,
    }

    impl crate::Hub for OneProject {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<crate::SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
        fn session_role<'a>(&'a self, _sid: &'a str) -> BoxFuture<'a, Option<Role>> {
            Box::pin(async { Some(Role::Manager) })
        }
        fn integration_branches(
            &self,
            folder: PathBuf,
        ) -> BoxFuture<'_, Result<Vec<String>, String>> {
            Box::pin(async move {
                if folder == self.folder {
                    self.branches.clone()
                } else {
                    Err(format!("asked about {}", folder.display()))
                }
            })
        }
    }

    /// `queue_write` as a manager's session in DIR, of a hub whose project at DIR has BRANCHES: the state of each merge
    /// then, or its error's text.
    async fn as_manager(
        dir: &std::path::Path,
        branches: Result<&[&str], &str>,
        args: serde_json::Value,
    ) -> Result<Vec<&'static str>, String> {
        let hub = OneProject {
            folder: dir.to_path_buf(),
            branches: branches
                .map(|l| l.iter().map(|b| (*b).to_owned()).collect())
                .map_err(str::to_owned),
        };
        let coord = std::sync::Arc::new(Coord::new(
            norn::scope::testkit::coord_at(dir.join("work.db")).await,
            std::sync::Arc::new(hub),
        ));
        let who = Identity::Session {
            agent: "ada".into(),
            sid: "m1".into(),
            profile: None,
            job: None,
            task: None,
            home: dir.to_path_buf(),
        };
        let ctx = (coord.clone(), who);
        if let mimir::ToolResult::Err(text) = guarded(QueueWriteTool).call(&ctx, args).await {
            return Err(text);
        }
        let queue = coord.db().read(|c| Ok(merges::list(c)?)).await.unwrap();
        Ok(queue.iter().map(|m| m.state.word()).collect())
    }

    /// A folder that git takes for a repository with no commit.
    async fn bare_repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for d in [".git/objects", ".git/refs/heads"] {
            eitri::fs::create_dir_all_async(dir.path().join(d))
                .await
                .unwrap();
        }
        eitri::fs::write_async(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n")
            .await
            .unwrap();
        dir
    }

    /// Catches: a merge judged by the branches of no project. The project of the merge's repository names `develop` only,
    /// so a merge into it is queued and one into `main`, a shipped branch, is refused.
    #[test]
    fn an_add_is_judged_by_the_branches_of_its_own_project() {
        saman::block_on_current(async {
            let add = |dir: &std::path::Path, target: &str| json!({"op": "add", "repo": dir, "branch": "task/x", "head": "0123abcd", "target": target});
            let dir = bare_repository().await;
            let taken = as_manager(dir.path(), Ok(&["develop"]), add(dir.path(), "develop")).await;
            assert_eq!(taken, Ok(vec!["queued"]));
            let dir = bare_repository().await;
            let refused = as_manager(dir.path(), Ok(&["develop"]), add(dir.path(), "main")).await;
            assert_eq!(
                refused,
                Ok(vec!["refused"]),
                "main is no branch of this project"
            );
        })
    }

    /// Catches: settings that cannot be read taken for the shipped ones, and an op that names no repository stopped by
    /// them.
    #[test]
    fn unread_settings_stop_an_add_and_no_other_op() {
        saman::block_on_current(async {
            let dir = bare_repository().await;
            let unread = Err("settings.toml: line 1");
            let add = json!({"op": "add", "repo": dir.path(), "branch": "task/x", "head": "0123abcd", "target": "main"});
            let e = as_manager(dir.path(), unread, add).await.unwrap_err();
            assert!(e.contains("settings.toml"), "{e}");
            let dir = bare_repository().await;
            let order = json!({"op": "order", "id": "merge:none", "position": 1});
            let e = as_manager(dir.path(), unread, order).await.unwrap_err();
            assert!(!e.contains("settings.toml"), "{e}");
        })
    }

    /// Only an outside agent the user bound as manager (in its folder or one above) writes the queue.
    #[test]
    fn only_a_bound_manager_writes_the_queue() {
        let (_d, _p, mut conn) = db();
        let root = PathBuf::from("/w/org");
        let is_manager = |conn: &urdr::Connection, home: &str| {
            norn::bindings::role_at(conn, "claude", &PathBuf::from(home)).unwrap()
                == Some(Role::Manager)
        };
        assert!(!is_manager(&conn, "/w/org/drgnx"));
        write(&mut conn, user(), |tx| {
            norn::bindings::bind(tx, "claude", &root, Role::Worker)
        })
        .unwrap();
        assert!(!is_manager(&conn, "/w/org/drgnx"), "a worker binding");
        write(&mut conn, user(), |tx| {
            norn::bindings::bind(tx, "claude", &root, Role::Manager)
        })
        .unwrap();
        assert!(is_manager(&conn, "/w/org/drgnx"));
        assert!(is_manager(&conn, "/w/org"));
        assert!(!is_manager(&conn, "/w/other"));
    }
}
