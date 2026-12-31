//! The rules of a project as grants: who is the project, what is the rule. Only the user writes one and reads them;
//! the hub moves a rule's status and nothing else.

use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity;
use urdr::graph::{Class, Tx, TxMeta, WriteError};

use super::{
    Access, Extras, GRANTS_ARE_THE_USERS, Grant, What, Who, create_with, live, refused, revoke,
    user_only,
};

/// The guard's rule for kind `grant`: the user's, and the hub's own moves of a stored grant's lifecycle (its timer
/// expires and retires them: a write by the `hub` actor to a grant that exists, never a create); never an agent's,
/// an outside agent's, an import's or a scan's. Of a rule of a project the hub writes the status only: never who,
/// what or where.
pub(super) fn grant_rule(
    conn: &Connection,
    meta: &TxMeta,
    _: f64,
    target: urdr::graph::guard::Target<'_>,
) -> Result<(), WriteError> {
    match meta.class {
        Class::User => Ok(()),
        Class::System if meta.actor == "hub" && target.origin.is_none() => {
            let is_rule: bool = conn.query_row(
                "select exists (select 1 from entity where id = ?1 and json_extract(data, '$.access') = 'rule')",
                [target.id],
                |r| r.get(0),
            )?;
            if target.content && is_rule {
                Err(refused(GRANTS_ARE_THE_USERS))
            } else {
                Ok(())
            }
        }
        _ => Err(refused(GRANTS_ARE_THE_USERS)),
    }
}

/// A new rule of the project PROJECT, RULE as `fylgja::rules` writes it and SAID in one line. The guard refuses it
/// from any class but `User`: no agent and not the hub makes one.
pub fn create_rule(
    tx: &mut Tx<'_>,
    project: i64,
    rule: Value,
    said: String,
) -> Result<Grant, WriteError> {
    let extras = Extras {
        title: Some(said),
        ..Extras::default()
    };
    create_with(
        tx,
        Who::Project(project),
        What::Rule(rule),
        Access::Rule,
        extras,
        None,
    )
}

/// The active rules of the project PROJECT at NOW.
pub fn rules_of(
    conn: &Connection,
    project: i64,
    now: f64,
) -> Result<Vec<Grant>, urdr::SqliteError> {
    Ok(live(conn)?
        .into_iter()
        .filter(|g| g.access == Access::Rule && g.who == Who::Project(project) && g.active(now))
        .collect())
}

/// [`revoke`] of a rule of a project; false when ID is no active one.
pub fn revoke_rule(tx: &mut Tx<'_>, id: &str) -> Result<bool, WriteError> {
    user_only(tx)?;
    let rule =
        entity::by_id(tx.sql(), id)?.is_some_and(|e| e.data["access"] == Access::Rule.as_str());
    if !rule {
        return Ok(false);
    }
    revoke(tx, id)
}

/// The data of the rule ID, taken back or not.
pub fn rule_of(conn: &Connection, id: &str) -> Result<Option<Value>, urdr::SqliteError> {
    Ok(entity::by_id(conn, id)?
        .filter(|e| e.kind == "grant" && e.data["access"] == Access::Rule.as_str())
        .and_then(|e| e.data.get("what").cloned())
        .and_then(|what| What::from_json(&what))
        .and_then(|what| match what {
            What::Rule(data) => Some(data),
            _ => None,
        }))
}

/// The project and the data of the rule ID that was taken back; none when ID is no rule or is active.
pub fn revoked_rule(
    conn: &Connection,
    id: &str,
) -> Result<Option<(i64, Value)>, urdr::SqliteError> {
    let Some(found) = entity::by_id(conn, id)? else {
        return Ok(None);
    };
    if found.kind != "grant"
        || found.retired_tx.is_some()
        || found.status.as_deref() != Some("revoked")
        || found.data["access"] != Access::Rule.as_str()
    {
        return Ok(None);
    }
    let grant = super::parse(found.n, found.id, found.status, &found.data.to_string());
    Ok(grant.and_then(|g| match (g.who, g.what) {
        (Who::Project(project), What::Rule(data)) => Some((project, data)),
        _ => None,
    }))
}

/// The removed rule ID once more, unchanged, as a new grant at NOW. False when ID is no removed rule, or the same rule
/// is active again.
pub fn restore_rule(tx: &mut Tx<'_>, id: &str, now: f64) -> Result<bool, WriteError> {
    user_only(tx)?;
    let Some((project, data)) = revoked_rule(tx.sql(), id)? else {
        return Ok(false);
    };
    let there = rules_of(tx.sql(), project, now)?
        .iter()
        .any(|g| matches!(&g.what, What::Rule(other) if *other == data));
    if there {
        return Ok(false);
    }
    let title = entity::by_id(tx.sql(), id)?
        .and_then(|e| e.title)
        .and_then(|t| t.split_once(" may run ").map(|(_, said)| said.to_owned()))
        .unwrap_or_default();
    create_rule(tx, project, data, title)?;
    Ok(true)
}

/// The id and the holder of the live grant N, as a move's answer names it.
pub(crate) fn who_of(
    conn: &Connection,
    n: i64,
) -> Result<Option<(String, String)>, urdr::SqliteError> {
    Ok(super::live(conn)?
        .into_iter()
        .find(|g| g.n == n)
        .map(|g| (g.id, g.who.to_string())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use urdr::graph::entity::Changes;

    use super::*;
    use crate::grants::{Filter, list};
    use crate::scope::Caller;
    use crate::scope::testkit::{db, project, user, write};

    fn made(conn: &mut Connection, project: i64) -> Grant {
        write(conn, user(), |tx| {
            create_rule(tx, project, json!({"a": 1}), "cargo test".into())
        })
        .unwrap()
    }

    #[test]
    fn an_agent_cannot_write_a_rule() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let rule = made(&mut conn, a);
        for class in [Class::Agent, Class::Ext, Class::System] {
            for actor in ["agent:s1", "hub"] {
                let meta = || TxMeta::new(actor, class, "test");
                let new = write(&mut conn, meta(), |tx| {
                    create_rule(tx, a, json!({"a": 2}), "cargo run".into())
                });
                assert!(new.is_err(), "{actor} {class:?} made a rule");
                let gone = write(&mut conn, meta(), |tx| revoke_rule(tx, &rule.id));
                assert!(gone.is_err(), "{actor} {class:?} took a rule back");
                let back = write(&mut conn, meta(), |tx| restore_rule(tx, &rule.id, 0.0));
                assert!(back.is_err(), "{actor} {class:?} gave a rule again");
            }
        }
        assert_eq!(rules_of(&conn, a, 0.0).unwrap().len(), 1);
    }

    #[test]
    fn the_hub_changes_only_the_status_of_a_rule() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let rule = made(&mut conn, a);
        let hub = || TxMeta::new("hub", Class::System, "test");
        let change = |conn: &mut Connection, changes: Changes| {
            write(conn, hub(), |tx| entity::update(tx, rule.n, None, changes))
        };
        for changes in [
            Changes {
                data_patch: Some(json!({"what": {"rule": {"a": 2}}})),
                ..Changes::default()
            },
            Changes {
                title: Some(Some("other".into())),
                ..Changes::default()
            },
            Changes {
                project: Some(None),
                ..Changes::default()
            },
        ] {
            assert!(change(&mut conn, changes).is_err());
        }
        assert_eq!(
            rules_of(&conn, a, 0.0).unwrap(),
            std::slice::from_ref(&rule)
        );
        let status = Changes {
            status: Some(Some("revoked".into())),
            ..Changes::default()
        };
        change(&mut conn, status).unwrap();
        assert!(rules_of(&conn, a, 0.0).unwrap().is_empty());
    }

    #[test]
    fn an_agent_cannot_list_the_rules() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        made(&mut conn, a);
        let agent = Caller {
            class: Class::Agent,
            actor: "agent:s1".into(),
            session: Some("s1".into()),
            profile: None,
            job: None,
            project: Some(a),
        };
        let all = Filter::default();
        assert!(list(&conn, &agent, &all, 0.0).unwrap().is_empty());
        assert_eq!(list(&conn, &Caller::user(), &all, 0.0).unwrap().len(), 1);
    }
}
