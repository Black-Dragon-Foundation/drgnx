//! Notes: an agent's note as it is added ([`add`], the one writer of the `note_add` tool), and what the hub changes
//! after the fact: a finding whose step was reverted is withdrawn, so the map stops showing it as live.  A note with
//! no status is live.

use super::event::{Event, EventKind, event};
use super::meta;
use crate::scope::Caller;
use crate::store::{CoordError, WTx};
use crate::tracker;
use serde_json::json;
use urdr::graph::entity::{self, Changes, EntityNew, Origin};
use urdr::graph::{Tx, WriteError, link};

/// Withdraw note ID (a finding): its status becomes `withdrawn`, the decision log's version moves (so every reader is
/// held at its next write) and one event says so.  False when there is no such note or it is withdrawn already.
pub fn withdraw(
    tx: &mut WTx<'_>,
    id: &str,
    reason: &str,
    by: &str,
    now: f64,
) -> Result<bool, CoordError> {
    let Some(e) =
        entity::by_id(tx.sql(), id)?.filter(|e| e.kind == "note" && e.retired_tx.is_none())
    else {
        return Ok(false);
    };
    if e.status.as_deref() == Some("withdrawn") {
        return Ok(false);
    }
    let v = meta::bump_version(tx)?;
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: Some(Some("withdrawn".into())),
            data_patch: Some(json!({
                "withdrawn_by": by,
                "withdrawn_reason": reason,
                "withdrawn_at": now,
            })),
            ..Changes::default()
        },
    )?;
    event(
        tx,
        Event {
            at: now,
            agent: Some(by.to_owned()),
            job: None,
            task: None,
            kind: EventKind::Decision,
            summary: format!("{id} withdrawn: {reason}"),
            data: Some(json!({"id": id, "status": "withdrawn", "version": v})),
            turn: false,
        },
    )?;
    Ok(true)
}

/// A note to add (the `note_add` tool): its text, its kind (progress, finding, question or handoff), the entity it is
/// about, a finding's sources, and the commit a `file:` or `sym:` target was at.
pub struct NewNote<'a> {
    pub about: &'a str,
    pub kind: &'a str,
    pub text: &'a str,
    pub sources: Option<&'a [super::work::Source]>,
    pub at: Option<String>,
}

/// What a refused `about` says: what it takes. A branch name and a plan's file path are no entity; a file is named
/// `file:PATH`.
fn about_refusal(about: &str) -> String {
    format!(
        "no such entity: {about}. about takes an entity id you can see (a task, decision, plan or note: see work op=task_get), \
         file:PATH (a file, a plan's document too) or sym:NAME. A branch name is no entity: write it in the note's text"
    )
}

/// The one writer of an agent's note: NOTE as a `note` entity of CALLER's project with an `about` link to its target,
/// in TX. The target is the entity CALLER may see; a `file:` or `sym:` target nobody recorded yet is made as a bare
/// entity of the project (inferred), so the note has an end. The note's id and its target's id.
pub fn add(
    tx: &mut Tx<'_>,
    caller: &Caller,
    note: NewNote<'_>,
) -> Result<(String, String), WriteError> {
    let NewNote {
        about,
        kind,
        text,
        sources,
        at,
    } = note;
    let code = about.starts_with("file:") || about.starts_with("sym:");
    let body = tracker::clean_text("text", text)?;
    if body.trim().is_empty() {
        return Err(tracker::refused("a note needs text"));
    }
    let target = match tracker::visible(tx, caller, about, "entity") {
        Ok((e, _)) => e,
        Err(WriteError::Missing(_)) if code => {
            // each kind named as a literal (skuld's `task_births` reads a row's kind)
            let symbol = EntityNew {
                id: about.to_owned(),
                kind: "symbol".into(),
                home: caller.home(),
                title: Some(about.to_owned()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Inferred,
                source: None,
            };
            entity::create(
                tx,
                if about.starts_with("file:") {
                    EntityNew {
                        kind: "file".into(),
                        ..symbol
                    }
                } else {
                    symbol
                },
            )?
        }
        Err(WriteError::Missing(_)) => return Err(WriteError::Missing(about_refusal(about))),
        Err(e) => return Err(e),
    };
    let id = tracker::new_id(tx, "note", caller.project)?;
    let note = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "note".into(),
            home: caller.home(),
            title: Some(runstav::text::one_line(&body, 80, false)),
            status: None,
            body: Some(body),
            priority: None,
            assignee: None,
            data: match sources {
                Some(s) => json!({ "kind": kind, "sources": s }),
                None => json!({ "kind": kind }),
            },
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    let data = at.map(|sha| json!({"at": sha}));
    link::add(tx, note.n, "about", target.n, data, Origin::Recorded, None)?;
    Ok((id, target.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};
    use crate::write::decisions::held_check;
    use urdr::graph::entity::{EntityNew, Home, Origin};

    fn finding(tx: &mut crate::store::WTx<'_>, id: &str) {
        let project = tx.meta().project;
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "note".into(),
                home: Home::found(project, "a fixture"),
                title: Some("t".into()),
                status: None,
                body: Some("b".into()),
                priority: None,
                assignee: None,
                data: json!({"kind": "finding"}),
                origin: Origin::Recorded,
                source: None,
            },
        )
        .unwrap();
    }

    // pattern: D
    #[test]
    fn withdraw_reaches_findings() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        finding(&mut tx, "note:1");
        assert!(withdraw(&mut tx, "note:1", "its step was reverted", "user", 2.0).unwrap());
        let e = entity::by_id(tx.sql(), "note:1").unwrap().unwrap();
        assert_eq!(e.status.as_deref(), Some("withdrawn"));
        // the version moved: a reader at version 0 is held
        assert_eq!(meta::version(tx.sql()).unwrap(), 1);
        assert!(held_check(tx.sql(), Some(0)).unwrap().is_some());
        // twice is false; a note nothing has is false
        assert!(!withdraw(&mut tx, "note:1", "r", "user", 3.0).unwrap());
        assert!(!withdraw(&mut tx, "note:9", "r", "user", 3.0).unwrap());
    }
}
