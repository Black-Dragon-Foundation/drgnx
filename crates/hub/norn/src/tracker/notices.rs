//! Notices to the agents a change affects (Task 13; call 11): `message` rows of kind `task-changed`, coalesced per
//! task per recipient while unread, written in the change's tx (`write::notices`). Who is told:
//! - a change to a task tells its assignee and its lease holder, before and after the change (a claim tells the
//!   previous assignee, a reassign the old holder and `to`, a handoff `to`);
//! - `complete` tells the task's maker too;
//! - a blocker that closes, or a `blocks` link removed, tells the dependent's assignee "now ready";
//! - "only I close my tasks" tells the user of a close proposal.
//!
//! Never the caller about its own change, and never the user otherwise (the user follows the cockpit's feed). The
//! hub's `notify()` after `COMMIT` is the caller's (the tools'), so the delivery wakes.

use urdr::Connection;
use urdr::graph::entity::{self, Ent};
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Tx, WriteError};

use super::is_ready;
use crate::scope::Caller;
use crate::write::notices::{InboxRow, notice, unread};

/// AGENT's unread notices (for `notices: n` on every tool answer). AGENT is the actor tasks name it by
/// (`agent:SID`, `ext:KIND:PID-HASH`): an assignee or holder.
pub fn notices_unread(conn: &Connection, agent: &str) -> Result<u32, urdr::SqliteError> {
    unread(conn, agent)
}

/// Tell RECIPIENT about E (as it is now) changed by CALLER: FIELDS, the note's id, what it means (SAYS). Nothing when
/// RECIPIENT is the caller; the user only when SAYS is a close proposal.
pub(crate) fn tell(
    tx: &mut Tx<'_>,
    caller: &Caller,
    e: &Ent,
    recipient: &str,
    fields: &[&str],
    note: Option<&str>,
    says: Option<&str>,
) -> Result<(), WriteError> {
    if recipient.is_empty()
        || recipient == caller.actor
        || (recipient == "user" && says != Some("close proposed"))
    {
        return Ok(());
    }
    let now = entity::by_n(tx.sql(), e.n)?.unwrap_or_else(|| e.clone());
    let at = tx.at();
    notice(
        tx,
        InboxRow {
            recipient: recipient.to_owned(),
            entity: e.n,
            task: now.id.clone(),
            title: now.title.clone(),
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            by: caller.actor.clone(),
            note: note.map(str::to_owned),
            says: says.map(str::to_owned),
        },
        at,
    )?;
    Ok(())
}

/// Tell the agents BEFORE's change affects: its assignee and lease holder before the change and after it.
pub(crate) fn changed(
    tx: &mut Tx<'_>,
    caller: &Caller,
    before: &Ent,
    fields: &[&str],
    note: Option<&str>,
    says: Option<&str>,
) -> Result<(), WriteError> {
    let after = entity::by_n(tx.sql(), before.n)?.unwrap_or_else(|| before.clone());
    let mut who: Vec<String> = Vec::new();
    for w in [
        &before.assignee,
        &before.lease.holder,
        &after.assignee,
        &after.lease.holder,
    ]
    .into_iter()
    .flatten()
    {
        if !who.contains(w) {
            who.push(w.clone());
        }
    }
    for w in who {
        tell(tx, caller, before, &w, fields, note, says)?;
    }
    Ok(())
}

/// BLOCKER closed: each task it blocked that is ready now tells its assignee "now ready".
pub(crate) fn now_ready(tx: &mut Tx<'_>, caller: &Caller, blocker: i64) -> Result<(), WriteError> {
    let deps: Vec<i64> = {
        let mut stmt = tx.sql().prepare(
            "select dst from link where src = ?1 and kind = 'blocks' and tx_to = ?2 order by dst",
        )?;
        stmt.query_map((blocker, SENTINEL), |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for d in deps {
        if !is_ready(tx.sql(), d, tx.at())? {
            continue;
        }
        if let Some(e) = entity::by_n(tx.sql(), d)?
            && let Some(a) = e.assignee.clone()
        {
            tell(tx, caller, &e, &a, &["ready"], None, Some("now ready"))?;
        }
    }
    Ok(())
}

/// The one entry point for a task's status change, whatever made it (a tracker op, a view edit the hub applied, a
/// record write): when TASK went from OLD to a status that closes it (`CLOSED`), each task it blocked that is ready
/// now tells its assignee "now ready".  BY is who changed it (never told about its own change).
pub fn on_status_changed(
    tx: &mut Tx<'_>,
    by: &Caller,
    task: i64,
    old: &str,
    new: &str,
) -> Result<(), WriteError> {
    if super::CLOSED.contains(&new) && !super::CLOSED.contains(&old) {
        now_ready(tx, by, task)?;
    }
    if old != new {
        // the wait points that waited for this status
        let deps: Vec<i64> = {
            let mut st = tx.sql().prepare(
                "select dst from link where src = ?1 and kind = 'blocks' and tx_to = ?2 \
                 and json_extract(data, '$.wait') = 'status' and json_extract(data, '$.status') = ?3 order by dst",
            )?;
            st.query_map((task, SENTINEL, new), |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        let cleared = Cleared::Status {
            status: new.to_owned(),
        };
        for d in deps {
            if is_ready(tx.sql(), d, tx.at())? {
                wait_cleared(tx, by, task, d, &cleared)?;
            }
        }
        // the tasks whose state waits on this one (`waiting` on its status)
        crate::lifecycle::task::status_reached(tx, by, task, new)?;
    }
    Ok(())
}

/// The outside agents the user bound as managers that are attached now: for each manager binding the user's txs
/// wrote, the most recently seen `ext:` agent of its kind whose folder is the binding's root or under it.
fn managers(conn: &Connection) -> Result<Vec<String>, urdr::SqliteError> {
    let mut out: Vec<String> = Vec::new();
    for b in crate::bindings::list(conn)? {
        if b.role != crate::matrix::Role::Manager
            || crate::bindings::role_for(conn, &b.kind, &b.root)?
                != Some(crate::matrix::Role::Manager)
        {
            continue;
        }
        let root = b.root.to_string_lossy().trim_end_matches('/').to_owned();
        let id: Option<String> = super::opt(conn.query_row(
            "select id from agent where id like 'ext:%' and kind = ?1 \
             and (cwd = ?2 or substr(cwd, 1, length(?2) + 1) = ?2 || '/') order by seen desc limit 1",
            (&b.kind, &root),
            |r| r.get(0),
        ))?;
        if let Some(id) = id
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// What cleared a wait point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleared {
    /// The blocker reached STATUS.
    Status { status: String },
    /// A merge carrying the blocker landed in TARGET at SHA.
    Landed { target: String, sha: String },
}

/// The kind of the note a cleared wait leaves on the waiting task (the hub-run manager's digest reads it).
pub const WAIT_CLEARED: &str = "wait-cleared";

/// The wait of WAITING on BLOCKER cleared (CLEARED) and WAITING is ready: one notice, `<blocker> <landed in <target>
/// at <sha> | is now <status>>; <waiting> is ready`, to each outside agent the user bound as manager and to
/// WAITING's assignee, plus a [`WAIT_CLEARED`] note on WAITING (what wakes a hub-run manager).  It starts no agent.
/// The recipients told.
pub fn wait_cleared(
    tx: &mut Tx<'_>,
    by: &Caller,
    blocker: i64,
    waiting: i64,
    cleared: &Cleared,
) -> Result<Vec<String>, WriteError> {
    let (Some(b), Some(w)) = (
        entity::by_n(tx.sql(), blocker)?,
        entity::by_n(tx.sql(), waiting)?,
    ) else {
        return Ok(Vec::new());
    };
    let what = match cleared {
        Cleared::Status { status } => format!("is now {status}"),
        Cleared::Landed { target, sha } => format!("landed in {target} at {sha}"),
    };
    let says = format!("{} {what}; {} is ready", b.id, w.id);
    let mut who = managers(tx.sql())?;
    if let Some(a) = &w.assignee
        && !who.contains(a)
    {
        who.push(a.clone());
    }
    who.retain(|r| !r.is_empty() && *r != by.actor && r != "user");
    for r in &who {
        tell(tx, by, &w, r, &["ready"], None, Some(&says))?;
    }
    // what wakes a hub-run manager: its digest lists this note
    super::ops::add_note(tx, &w, WAIT_CLEARED, &says)?;
    Ok(who)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fx, ok};
    use super::super::{TaskAnswer, TaskOp};
    use serde_json::Value;
    use urdr::graph::entity::Home;

    /// A task ID assigned to ASSIGNEE (none: nobody), as an adopted plan's piece.
    fn task(fx: &mut Fx, id: &str, assignee: Option<&str>) -> i64 {
        use urdr::graph::entity::{EntityNew, Origin, create};
        let (id, assignee) = (id.to_owned(), assignee.map(str::to_owned));
        fx.write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "records"),
            move |tx| {
                Ok(create(
                    tx,
                    EntityNew {
                        id: id.clone(),
                        kind: "task".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some(id),
                        status: Some("open".into()),
                        body: None,
                        priority: None,
                        assignee,
                        data: serde_json::json!({"records": {"mirror": true, "seq": 1}}),
                        origin: Origin::Imported,
                        source: Some("records:f".into()),
                    },
                )?
                .n)
            },
        )
    }

    /// The user binds claude agents in /w/org as managers, and one such agent is attached: its id.
    fn bound_manager(fx: &mut Fx) -> String {
        use crate::matrix::Role;
        use crate::write::agents::{AgentRegister, agent_register};
        let root = std::path::PathBuf::from("/w/org");
        fx.write(
            urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test"),
            |tx| crate::bindings::bind(tx, "claude", &root, Role::Manager),
        );
        let id = "ext:claude:41-abcdef".to_owned();
        let reg = AgentRegister {
            id: id.clone(),
            kind: Some("claude".into()),
            cwd: Some("/w/org".into()),
            ..AgentRegister::default()
        };
        fx.write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test"),
            |tx| {
                agent_register(tx, reg, 5.0)
                    .map(|_| ())
                    .map_err(|e| urdr::graph::WriteError::Refused(e.to_string()))
            },
        );
        id
    }

    /// How many notices to WHO say TEXT.
    fn told(fx: &Fx, who: &str, text: &str) -> i64 {
        fx.c.query_row(
            "select count(*) from message where recipient = ?1 and instr(text, ?2) > 0",
            [who, text],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn landed() -> super::Cleared {
        super::Cleared::Landed {
            target: "rel/0.1.0".into(),
            sha: "c0ffee".into(),
        }
    }

    const SAYS: &str = "task:b-2 landed in rel/0.1.0 at c0ffee; task:a-3 is ready";

    fn clear(fx: &mut Fx, blocker: i64, waiting: i64) -> Vec<String> {
        fx.write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "refs"),
            move |tx| {
                let hub = crate::scope::Caller {
                    class: urdr::graph::Class::System,
                    actor: "hub".into(),
                    ..crate::scope::Caller::user()
                };
                super::wait_cleared(tx, &hub, blocker, waiting, &landed())
            },
        )
    }

    #[test]
    fn a_landed_merge_tells_the_manager_and_the_assignee() {
        let mut fx = Fx::new();
        let mgr = bound_manager(&mut fx);
        let b = task(&mut fx, "task:b-2", None);
        let a = task(&mut fx, "task:a-3", Some("agent:c"));
        let who = clear(&mut fx, b, a);
        assert_eq!(who, [mgr.clone(), "agent:c".to_owned()]);
        assert_eq!(told(&fx, &mgr, SAYS), 1);
        assert_eq!(told(&fx, "agent:c", SAYS), 1);
        // the note a hub-run manager's digest reads
        let note: String = fx
            .c
            .query_row(
                "select body from entity where kind = 'note' and json_extract(data, '$.kind') = 'wait-cleared'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(note, SAYS);
    }

    #[test]
    fn no_manager_bound_still_tells_the_assignee() {
        let mut fx = Fx::new();
        let b = task(&mut fx, "task:b-2", None);
        let a = task(&mut fx, "task:a-3", Some("agent:c"));
        assert_eq!(clear(&mut fx, b, a), ["agent:c".to_owned()]);
        assert_eq!(told(&fx, "agent:c", SAYS), 1);
    }

    #[test]
    fn the_notice_starts_no_agent() {
        let mut fx = Fx::new();
        bound_manager(&mut fx);
        let b = task(&mut fx, "task:b-2", None);
        let a = task(&mut fx, "task:a-3", None);
        let count = |fx: &Fx, sql: &str| -> i64 { fx.c.query_row(sql, [], |r| r.get(0)).unwrap() };
        let agents = count(&fx, "select count(*) from agent");
        let execs = count(
            &fx,
            "select count(*) from entity where kind in ('exec', 'session')",
        );
        let who = clear(&mut fx, b, a);
        assert_eq!(who.len(), 1, "the manager alone: {who:?}");
        assert_eq!(count(&fx, "select count(*) from agent"), agents);
        assert_eq!(
            count(
                &fx,
                "select count(*) from entity where kind in ('exec', 'session')"
            ),
            execs
        );
        assert_eq!(count(&fx, "select count(*) from message"), 1);
    }

    /// The unread notices of AGENT, oldest first, as JSON.
    fn notices_of(fx: &Fx, agent: &str) -> Vec<Value> {
        let mut stmt =
            fx.c.prepare(
                "select text from message where recipient = ?1 and entity is not null \
                 and state in ('queued', 'delivered') order by id",
            )
            .unwrap();
        stmt.query_map([agent], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn the_assignee_is_told() {
        let mut fx = Fx::new();
        let (a, b) = (fx.agent("a"), fx.agent("b"));
        let t = fx.task(&a, "fix the parser");
        let lease = fx.claim(&a, &t);
        assert_eq!(lease, 1);
        let ver = fx.ver(&t);
        ok(fx.run(
            &b,
            TaskOp::Update {
                id: t.clone(),
                ver,
                title: Some("fix the lexer".into()),
                body: None,
                priority: None,
                acceptance: None,
                status: None,
            },
        ));
        let got = notices_of(&fx, "agent:a");
        assert_eq!(got.len(), 1);
        let n = &got[0];
        assert_eq!(n["kind"], "task-changed");
        assert_eq!(n["task"], t.as_str());
        assert_eq!(n["title"], "fix the lexer");
        assert_eq!(n["fields"], serde_json::json!(["title"]));
        assert_eq!(n["by"], "agent:b");
        assert_eq!(
            super::notices_unread(&fx.c, "agent:a").unwrap(),
            1,
            "counted for the tools"
        );
        // The row is a message from the tracker about the task, in the change's tx.
        let (sender, entity, tx): (String, i64, i64) =
            fx.c.query_row(
                "select sender, entity, tx from message where recipient = 'agent:a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(sender, "tracker");
        assert_eq!(entity, fx.n(&t));
        assert_eq!(Value::from(tx), n["tx"]);
    }

    #[test]
    fn coalesced_while_unread() {
        let mut fx = Fx::new();
        let (a, b) = (fx.agent("a"), fx.agent("b"));
        let t = fx.task(&a, "one");
        fx.claim(&a, &t);
        for (i, label) in ["x", "y"].iter().enumerate() {
            ok(fx.run(
                &b,
                TaskOp::Label {
                    id: t.clone(),
                    add: vec![(*label).into()],
                    remove: vec![],
                },
            ));
            assert_eq!(notices_of(&fx, "agent:a").len(), 1, "change {i}");
        }
        let ver = fx.ver(&t);
        ok(fx.run(
            &b,
            TaskOp::Update {
                id: t.clone(),
                ver,
                title: None,
                body: None,
                priority: Some(2),
                acceptance: None,
                status: None,
            },
        ));
        let got = notices_of(&fx, "agent:a");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["changes"], 3);
        assert_eq!(got[0]["fields"], serde_json::json!(["labels", "priority"]));
        // Once read, the next change is a new notice.
        fx.c.execute(
            "update message set state = 'read' where recipient = 'agent:a'",
            [],
        )
        .unwrap();
        assert_eq!(super::notices_unread(&fx.c, "agent:a").unwrap(), 0);
        ok(fx.run(
            &b,
            TaskOp::Label {
                id: t.clone(),
                add: vec!["z".into()],
                remove: vec![],
            },
        ));
        let got = notices_of(&fx, "agent:a");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["changes"], 1);
        assert_eq!(super::notices_unread(&fx.c, "agent:a").unwrap(), 1);
        let rows: i64 =
            fx.c.query_row(
                "select count(*) from message where recipient = 'agent:a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2, "the read one is kept as it was");
    }

    #[test]
    fn unblock_says_now_ready() {
        let mut fx = Fx::new();
        let (a, b) = (fx.agent("a"), fx.agent("b"));
        let first = fx.task(&a, "first");
        let second = fx.task(&a, "second");
        let third = fx.task(&a, "third");
        fx.link(&a, &first, "blocks", &second);
        fx.link(&a, &third, "blocks", &second);
        // c is to do the second task once it is ready.
        let ver = fx.ver(&second);
        ok(fx.run(
            &a,
            TaskOp::Reassign {
                id: second.clone(),
                ver,
                to: Some("agent:c".into()),
                note: "c takes this one".into(),
            },
        ));
        fx.c.execute("update message set state = 'read'", [])
            .unwrap();
        // The first blocker done: the second still waits on the third, so nobody hears "now ready".
        fx.claim(&b, &first);
        let ver = fx.ver(&first);
        ok(fx.run(
            &b,
            TaskOp::Update {
                id: first.clone(),
                ver,
                title: None,
                body: None,
                priority: None,
                acceptance: None,
                status: Some("done".into()),
            },
        ));
        assert!(notices_of(&fx, "agent:c").is_empty());
        // The third unlinked: ready now.
        ok(fx.run(
            &b,
            TaskOp::Unlink {
                src: third.clone(),
                kind: "blocks".into(),
                dst: second.clone(),
            },
        ));
        let got = notices_of(&fx, "agent:c");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["says"], serde_json::json!(["now ready"]));
        assert_eq!(got[0]["task"], second.as_str());
        // A blocker set done says it too.
        let fourth = fx.task(&a, "fourth");
        fx.link(&a, &fourth, "blocks", &second);
        fx.c.execute("update message set state = 'read'", [])
            .unwrap();
        let ver = fx.ver(&fourth);
        ok(fx.run(
            &b,
            TaskOp::Update {
                id: fourth.clone(),
                ver,
                title: None,
                body: None,
                priority: None,
                acceptance: None,
                status: Some("done".into()),
            },
        ));
        let got = notices_of(&fx, "agent:c");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["says"], serde_json::json!(["now ready"]));
    }

    #[test]
    fn the_caller_is_never_told_about_itself() {
        let mut fx = Fx::new();
        let a = fx.agent("a");
        let t = fx.task(&a, "mine");
        let lease = fx.claim(&a, &t);
        ok(fx.run(
            &a,
            TaskOp::Label {
                id: t.clone(),
                add: vec!["x".into()],
                remove: vec![],
            },
        ));
        let ver = fx.ver(&t);
        ok(fx.run(
            &a,
            TaskOp::Update {
                id: t.clone(),
                ver,
                title: Some("still mine".into()),
                body: None,
                priority: None,
                acceptance: None,
                status: None,
            },
        ));
        let done = fx.run(
            &a,
            TaskOp::Complete {
                id: t.clone(),
                lease,
                note: Some("finished".into()),
            },
        );
        assert!(matches!(done, Ok(TaskAnswer::Done { .. })), "{done:?}");
        assert!(notices_of(&fx, "agent:a").is_empty());
        assert_eq!(super::notices_unread(&fx.c, "agent:a").unwrap(), 0);
    }
}
