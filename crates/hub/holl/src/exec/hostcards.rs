//! The hub's half of a session job's host-port cards (`leidangr::exec::hostgrants`, the half that stays with the job's
//! proxy): the session's grants and cards are read from the hub's stores, and an ask goes through the matrix, which
//! posts the card.

use crate::coord::Writer;
use crate::matrix_gate::{ActionCtx, Gate, MatrixGate};
use crate::settings::Settings;
use gleipnir::net::host::Target;
use gleipnir::net::policy::PrivateTarget;
use hattr::host::Boxed;
use leidangr::exec::hostgrants::{CardHub, CardRead, Posted, SessionCards};
use norn::grants;
use norn::matrix::{Action, Who};
use norn::write::cards::matrix_card_get;
use serde_json::json;
use std::sync::Arc;

/// What the cards need of the hub.
#[derive(Clone)]
pub struct Hub {
    pub settings: Arc<Settings>,
    pub writer: Writer,
    pub gate: MatrixGate,
    /// Who session SID is and what it acts in (its plan and project); none once the hub is going (its front gone).
    pub session: SessionOf,
}

/// [`Hub::session`]'s type.
pub type SessionOf = Arc<dyn Fn(&str) -> Option<(Who, ActionCtx)> + Send + Sync>;

impl CardHub for Hub {
    fn open(&self, job: &str, sid: &str) -> Option<Box<dyn SessionCards>> {
        let (who, mut ctx) = (self.session)(sid)?;
        ctx.session = Some(sid.to_string());
        Some(Box::new(Cards {
            answers: self.writer.signals.follow_answers(),
            hub: self.clone(),
            job: job.to_string(),
            who,
            ctx,
        }))
    }
}

/// One job's cards.
struct Cards {
    hub: Hub,
    job: String,
    who: Who,
    ctx: ActionCtx,
    /// Followed from the open on, so a change between a read and the wait for the next one is not lost.
    answers: straumr::Subscription,
}

impl SessionCards for Cards {
    /// The card for TARGET: its facts are the hub's (the job and the port as the grant names it), never the job's.
    fn post<'a>(&'a mut self, target: &'a Target) -> Boxed<'a, Posted> {
        Box::pin(async move {
            let wire = json!(PrivateTarget::HostPort(target.clone()));
            let ctx = ActionCtx {
                facts: crate::browser::web::facts(json!({"target": wire, "job": self.job})),
                ..self.ctx.clone()
            };
            let gate = self
                .hub
                .gate
                .decide(
                    &self.hub.settings,
                    &self.hub.writer,
                    self.who.clone(),
                    Action::BrowserPrivate,
                    ctx,
                )
                .await;
            match gate {
                Gate::Allow => return Posted::Allowed,
                Gate::Ask(id) if id > 0 => return Posted::Card(id),
                Gate::Ask(_) => {
                    tracing::warn!(job = %self.job, "no browser.private card: the store did not take it");
                }
                Gate::Never(why) => {
                    tracing::info!(job = %self.job, %target, "browser.private: {why}")
                }
            }
            Posted::Refused
        })
    }

    fn read(&mut self, open: Vec<i64>) -> Boxed<'_, Option<CardRead>> {
        Box::pin(async move {
            self.hub.gate.refresh_from(&self.hub.settings);
            let (g, who, ctx, now) = (
                self.hub.gate.clone(),
                self.who.clone(),
                self.ctx.clone(),
                crate::clock::wall_secs(),
            );
            let read = self
                .hub
                .writer
                .db
                .read(move |c| {
                    let cell = g.dry(c, &who, Action::BrowserPrivate, &ctx, now).verdict;
                    let gs = grants::matrix_grants_for(
                        c,
                        Action::BrowserPrivate.id(),
                        ctx.session.as_deref(),
                        ctx.plan.as_deref(),
                        now,
                    )?;
                    let mut settled = Vec::new();
                    for id in open {
                        match matrix_card_get(c, id)? {
                            Some(card) if card.state == "open" => {}
                            card => {
                                let allow = card.is_some_and(|k| {
                                    !matches!(k.choice.as_deref(), Some("refuse" | "deny") | None)
                                        && k.data["refused"] != json!(true)
                                });
                                settled.push((id, allow));
                            }
                        }
                    }
                    Ok((crate::browser::web::private_state(cell, &gs), settled))
                })
                .await;
            let (grants, settled) = match read {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(job = %self.job, "the job's host-port grants were not read: {e}");
                    return None;
                }
            };
            Some(CardRead { grants, settled })
        })
    }

    fn changed(&mut self) -> Boxed<'_, ()> {
        Box::pin(async move {
            // a change or a resync alike: what it says is read from the stores
            self.answers.next().await;
        })
    }

    fn seen(&self) -> u64 {
        vitni::coord::answers_seen(self.answers.cursors())
    }
}

#[cfg(test)]
mod tests;
