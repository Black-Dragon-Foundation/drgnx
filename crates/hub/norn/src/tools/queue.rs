//! The merge queue's tools for a bound outside agent (work tracking §7): `queue_read` (the queue, in order, with each
//! merge's tasks and waits) and `queue_write` (add, order, gating, ready, refuse), in `runstav::methods::queue`'s shapes.
//! A write is the manager's: the user's binding of the caller's kind and folder must say `manager`, read again at
//! every call (`crate::bindings::role_for`, the folder and each one above it).

use mimir::BoxFuture;
use mimir::Tool;
use runstav::methods::Empty;
use runstav::methods::queue::QueueWrite;
use serde_json::json;

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity};
use crate::matrix::Role;
use crate::write::merges::{self, NewMerge};

/// The refusal of a queue write by anyone but a manager.
pub const MANAGERS_ONLY: &str = "the merge queue is the manager's: the user binds an agent as manager (`ratatoskr outside bind --role manager`)";

fn rows(conn: &urdr::Connection) -> Result<serde_json::Value, crate::store::CoordError> {
    let all: Vec<serde_json::Value> = merges::list(conn)?
        .into_iter()
        .map(|m| {
            let reason = match &m.state {
                crate::lifecycle::merge::State::Refused { why } => Some(why.text()),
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

/// Whether the outside agent WHO is the user's manager in its folder (or one above it).
fn is_manager(conn: &urdr::Connection, who: &Identity) -> bool {
    let Identity::Outside {
        kind,
        home: Some(home),
        ..
    } = who
    else {
        return false;
    };
    home.ancestors()
        .any(|dir| crate::bindings::role_for(conn, kind, dir).ok().flatten() == Some(Role::Manager))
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
                    let found =
                        saman::spawn_blocking("queue-repo", move || crate::project::repo_of(&dir))
                            .await
                            .map_err(|e| format!("git: {e}"))?
                            .map_err(|e| format!("git: {e}"))?;
                    Some(found.ok_or_else(|| format!("{repo} is not in a git repository"))?)
                }
                _ => None,
            };
            let watched = integration_branches(coord);
            let ok = match who {
                // a hub session: its role is the hub's to say
                Identity::Session { sid, .. } => {
                    coord.hub().session_role(sid) == Some(Role::Manager)
                }
                // an outside agent: the user's binding, read now
                _ => {
                    let w = who.clone();
                    coord
                        .db()
                        .read(move |c| Ok(is_manager(c, &w)))
                        .await
                        .map_err(|e| e.to_string())?
                }
            };
            if !ok {
                return Err(MANAGERS_ONLY.into());
            }
            let caller =
                crate::scope::Caller::from_identity(who, &crate::project::ProjectCache::default());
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

/// This file's tools, in the order of [`super::OUTSIDE_WORK_TOOLS`].
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![guarded(QueueRead), guarded(QueueWriteTool)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::testkit::{db, user, write};
    use std::path::PathBuf;

    /// A hub session writes the queue when the hub says its role is manager; a worker's call is the managers-only refusal.
    #[test]
    fn a_manager_session_writes_the_queue_and_a_worker_session_does_not() {
        use crate::store::CoordDb;
        use crate::tools::SessionRow;
        use std::sync::Arc;

        struct Roles;
        impl crate::tools::Hub for Roles {
            fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
                Box::pin(async { None })
            }
            fn notify(&self) {}
            fn session_role(&self, sid: &str) -> Option<Role> {
                match sid {
                    "m1" => Some(Role::Manager),
                    "w1" => Some(Role::Worker),
                    _ => None,
                }
            }
        }
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let coord = Arc::new(Coord::new(
                CoordDb::spawn(dir.path().join("work.db")),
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
            let write = QueueWriteTool;
            let args = || QueueWriteArgs {
                op: "order".into(),
                id: Some("merge:none".into()),
                repo: None,
                branch: None,
                head: None,
                target: None,
                tasks: None,
                waits_for: None,
                position: Some(1),
                run: None,
                reason: None,
            };
            let worker = write.run(&coord, &session("w1"), args()).await;
            assert_eq!(worker, Err(MANAGERS_ONLY.to_owned()));
            let unknown = write.run(&coord, &session("x9"), args()).await;
            assert_eq!(unknown, Err(MANAGERS_ONLY.to_owned()));
            // the manager passes the check: what it asked for (a merge that is not there) is what fails
            let manager = write.run(&coord, &session("m1"), args()).await;
            assert!(
                manager.as_ref().is_err_and(|e| e != MANAGERS_ONLY),
                "{manager:?}"
            );
        })
    }

    /// Only an outside agent the user bound as manager (in its folder or one above) writes the queue.
    #[test]
    fn only_a_bound_manager_writes_the_queue() {
        let (_d, _p, mut conn) = db();
        let root = PathBuf::from("/w/org");
        let who = |home: &str| Identity::Outside {
            id: "ext:claude:1-ab".into(),
            kind: "claude".into(),
            home: Some(PathBuf::from(home)),
            role: None,
        };
        assert!(!is_manager(&conn, &who("/w/org/drgnx")));
        write(&mut conn, user(), |tx| {
            crate::bindings::bind(tx, "claude", &root, Role::Worker)
        })
        .unwrap();
        assert!(!is_manager(&conn, &who("/w/org/drgnx")), "a worker binding");
        write(&mut conn, user(), |tx| {
            crate::bindings::bind(tx, "claude", &root, Role::Manager)
        })
        .unwrap();
        assert!(is_manager(&conn, &who("/w/org/drgnx")));
        assert!(is_manager(&conn, &who("/w/org")));
        assert!(!is_manager(&conn, &who("/w/other")));
        assert!(!is_manager(&conn, &Identity::None));
    }
}
