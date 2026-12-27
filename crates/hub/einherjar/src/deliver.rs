//! Delivery, as the old Lisp hub did it (free agents only, quoted peer headers, the decision-log notice once
//! per version, the freshness gate on `edit|delete|move|execute`), and take-back: `messages/retract` succeeds only
//! while the message is queued (Task 24).
//!
//! A queued message stays in the store until its recipient session is free (idle, not held by a Stop, nothing
//! queued): then it is prompted as a new turn, never an interruption, and marked delivered and read.  The store is
//! the queue, so a message queued across a hub restart is delivered after the sessions resume.

use super::queue::Origin;
use super::session::Session;
use crate::dispatch::Caller;
use crate::host::Host;
use norn::read::{decisions, messages as read};
use norn::write::messages::{self, NoticeChange};
use runstav::methods::coord::{RetractParams, Retracted};
use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use stjorn::cleared::{Facts, Out, judged};

/// `messages/retract`: the user's message taken back while it is still `queued`; once anyone was given it, the answer
/// says `retracted: false` and the state it has.
pub async fn retract(f: &dyn Host, c: &Caller, p: RetractParams) -> Result<Retracted, Error> {
    let id = p.id as i64;
    let r = f
        .writer()
        .write(c, "messages/retract", move |tx| messages::retract(tx, id))
        .await
        .map_err(crate::coord::fail)?;
    match r {
        Some((retracted, status)) => Ok(Retracted { retracted, status }),
        None => {
            Err(Error::new(ErrorCode::InvalidParams, format!("no message {id}")).with_path("id"))
        }
    }
}

fn notice_changes(ch: Vec<decisions::Decision>) -> Vec<NoticeChange> {
    ch.into_iter()
        .map(|d| NoticeChange {
            n: d.n,
            kind: d.kind.unwrap_or_default(),
            subject: d.subject.unwrap_or_default(),
            status: d.status.unwrap_or_default(),
        })
        .collect()
}

/// How a session writes the read of the decision log.
fn read_call() -> String {
    verk::surface::call_of("read_decisions")
}

/// What session S of JOB is behind on: the log's version, what it last read, the notice's changes (none: it is not
/// behind) and the records whose lines they are.
async fn behind(s: &Session, job: &str) -> Option<(u64, u64, Vec<NoticeChange>, Vec<String>)> {
    let (sid, job) = (s.id.clone(), job.to_string());
    let got = s
        .coord()
        .db
        .read(move |tx| {
            let (seen, v) = (decisions::seen(tx, &sid)?, decisions::version(tx)?);
            if seen >= v {
                return Ok(None);
            }
            let ch = decisions::decisions_since(tx, seen, Some(&job))?;
            Ok(Some((v, seen, ch)))
        })
        .await
        .ok()??;
    if got.2.is_empty() {
        return None;
    }
    // the agent is behind whatever it may read: the notice stays, without the lines that the list keeps out
    let ids: Vec<String> = got.2.iter().map(|d| format!("decision:{}", d.n)).collect();
    let held = match s.front() {
        Some(f) => match f.tools().graph() {
            Some(g) => norn::kept::held_of(&s.coord().db, &g.deny, ids).await,
            None => ids.into_iter().collect(),
        },
        None => ids.into_iter().collect(),
    };
    let shown: Vec<_> = got
        .2
        .into_iter()
        .filter(|d| !held.contains(&format!("decision:{}", d.n)))
        .collect();
    let records = shown.iter().map(|d| format!("decision:{}", d.n)).collect();
    Some((got.0, got.1, notice_changes(shown), records))
}

/// The freshness gate: a job's agent asks to edit, delete, move or run something while it is behind the decision log.
/// True: the call is refused, and (once per version) the changes are put at the front of its queue.  Reading is
/// never held, and an agent of no job never is.
pub async fn gate(s: &Arc<Session>, tool: Option<&Value>) -> bool {
    let kind = tool
        .and_then(|t| t.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(kind, "edit" | "delete" | "move" | "execute") {
        return false;
    }
    let Some(job) = s.job_id().map(str::to_string) else {
        return false;
    };
    let Some((v, seen, changes, records)) = behind(s, &job).await else {
        return false;
    };
    if s.gate_told(v)
        && let Some(front) = s.front()
    {
        let text = format!(
            "{}\nYour last tool call was refused because you had not read these.",
            messages::notice(v, &job, &changes, seen, &read_call())
        );
        if let Some(out) = judged(front.as_ref(), of_records(records), text).await {
            s.steer_in(out);
        }
    }
    true
}

/// What the session's prompt for message ID is keyed by.
fn message_key(id: i64) -> String {
    format!("message:{id}")
}

/// The hub's own writes to the store (actor `hub`, class system).
fn hub_caller() -> Caller {
    Caller {
        class: Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

/// The record that message ID is a notice about, none for a message of the user or of an agent.
async fn notice_record(front: &dyn Host, id: i64) -> villa::Result<Option<String>> {
    front
        .writer()
        .db
        .read(move |c| Ok(norn::write::notices::about(c, id)?))
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))
}

fn of_records(records: Vec<String>) -> Facts {
    Facts {
        records,
        ..Default::default()
    }
}

/// One pass: each queued message to its recipient session when that is free, then the decision-log notice to each
/// free job agent that is behind it (once per version, in TOLD).
pub async fn pass(front: &dyn Host, told: &mut HashMap<String, u64>) {
    let sessions = front.agent_hub().live_sessions();
    if sessions.is_empty() {
        return;
    }
    // paragraph comments no agent was writing the record for: a session that came since may be its writer
    crate::work::comments::deliver_waiting(front).await;
    let queued = front
        .writer()
        .db
        .read(|tx| {
            let mut out = Vec::new();
            for m in read::queued(tx)? {
                let q = read::message_answers(tx, m.id)?;
                out.push((m, q));
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();
    for (m, q) in queued {
        let Some(s) = m
            .recipient
            .as_deref()
            .and_then(|r| sessions.iter().find(|s| s.is_for(r)))
        else {
            continue;
        };
        if !s.is_free() {
            continue;
        }
        // a notice about a record that the list keeps out, or that cannot be read, waits
        let Ok(about) = notice_record(front, m.id).await else {
            continue;
        };
        let origin = match m.sender.as_deref() {
            None | Some("user") => Origin::User,
            Some(from) => Origin::Peer(from.to_string()),
        };
        let text = messages::message_prompt(&m, q.as_ref());
        let out = match (about, &origin) {
            (Some(record), _) => judged(front, of_records(vec![record]), text).await,
            (None, Origin::User) => Some(Out::user(text)),
            (None, _) => Some(Out::relayed(text)),
        };
        let Some(out) = out else {
            // the message stays queued: the user is told why, once
            if told.insert(format!("held:{}", m.id), 0).is_none() {
                stjorn::cleared::held_card(front, &s.id).await;
            }
            continue;
        };
        // `sending` first, then the prompt (queued and kept on disk), then read: a hub that dies in between finds the
        // message `sending` at the next start and [`recover`] asks the session whether it got the prompt
        let id = m.id;
        let moved = front
            .writer()
            .write(&hub_caller(), "coord/deliver", move |tx| {
                messages::sending(tx, id)
            })
            .await;
        if !matches!(moved, Ok(true)) {
            continue;
        }
        if s.prompt_keyed(out, origin, Some(message_key(id))).is_err() {
            annall::done(
                front
                    .writer()
                    .write(&hub_caller(), "coord/deliver", move |tx| {
                        messages::unsend(tx, id)
                    })
                    .await,
                "deliver",
            );
            continue;
        }
        super::die_at("after-queue-before-mark");
        let now = crate::clock::wall_secs();
        // only while it is still `sending`: the user's kill may have discarded the prompt and put it back meanwhile
        let marked = front
            .writer()
            .write(&hub_caller(), "coord/deliver", move |tx| {
                messages::delivered(tx, id, now)
            })
            .await;
        if let Err(e) = marked {
            tracing::warn!(message = id, "delivered but not marked: {e}");
        }
    }
    let version = front
        .writer()
        .db
        .read(decisions::version)
        .await
        .unwrap_or(0);
    if version == 0 {
        return;
    }
    for s in &sessions {
        let Some(job) = s.job_id() else { continue };
        if told.get(&s.id).copied().unwrap_or(0) >= version || !s.is_free() {
            continue;
        }
        if let Some((v, seen, changes, records)) = behind(s, job).await {
            told.insert(s.id.clone(), v);
            let text = messages::notice(v, job, &changes, seen, &read_call());
            if let Some(out) = judged(front, of_records(records), text).await {
                annall::done(s.prompt(out, Origin::Hub), "deliver");
            }
        }
    }
}

/// Until the hub ends: a pass at the start, then whenever a write may have added a message or a session changed (one
/// turning free is such a change). No pass on a clock.
pub async fn run(front: Arc<dyn Host>) {
    let mut told = HashMap::new();
    let mut moved = front.hub_cell().watch_sessions();
    // another deny list in force: what the last one held may go now
    let mut list = front.tools().graph().map(|g| g.deny.changes());
    loop {
        pass(&front, &mut told).await;
        // `changed` marks the list seen only when it answers, so a change waits while another arm runs; a list
        // that is gone says no more
        let another_list = async {
            if let Some(l) = list.as_mut()
                && l.changed().await.is_ok()
            {
                return;
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            () = front.writer().signals.deliver.notified() => {}
            () = another_list => {}
            changed = moved.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

/// The prompts a user's kill discarded (they never reached the agent): each message among them (its key,
/// `message:ID`) goes back to `queued`, so the next pass gives it to the recipient's next session.  A message is never
/// lost to a kill that came between its delivery and its turn.
pub async fn put_back(w: &crate::coord::Writer, dropped: &[super::queue::Queued]) {
    let ids: Vec<i64> = dropped
        .iter()
        .filter_map(|q| q.key.as_deref()?.strip_prefix("message:")?.parse().ok())
        .collect();
    if ids.is_empty() {
        return;
    }
    let r = w
        .write(&hub_caller(), "coord/deliver", move |tx| {
            for id in &ids {
                messages::undeliver(tx, *id)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!("discarded messages not queued again: {e}");
    }
}

/// After the sessions are back: a message left `sending` (the hub died while giving it) is `read` when its session
/// already holds the prompt (queued or in its transcript), else `queued` again.
pub async fn recover(front: &dyn Host) {
    let Ok(sending) = front.writer().db.read(read::sending).await else {
        return;
    };
    for m in sending {
        let held = m
            .recipient
            .as_deref()
            .and_then(|r| {
                front
                    .agent_hub()
                    .live_sessions()
                    .into_iter()
                    .find(|s| s.is_for(r))
            })
            .is_some_and(|s| s.holds_key(&message_key(m.id)));
        let (id, now) = (m.id, crate::clock::wall_secs());
        let r = front
            .writer()
            .write(&hub_caller(), "coord/deliver", move |tx| {
                if held {
                    messages::mark(tx, id, "delivered", now)?;
                    messages::mark(tx, id, "read", now).map(|_| ())
                } else {
                    messages::unsend(tx, id)
                }
            })
            .await;
        if let Err(e) = r {
            tracing::warn!(message = id, "sending message not settled: {e}");
        }
    }
}
