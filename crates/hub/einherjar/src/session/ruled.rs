//! The rules of the project at a permission request (docs/develop/coordination.md, "Rules of a project"): the last
//! answer before the matrix's card. A rule only turns an Ask into an Allow: a Never, the list that always asks, a row
//! that must always ask and a request with no lasting yes stay in front of it.

use std::path::PathBuf;
use std::sync::Arc;

use fylgja::rules::{Reach, read};
use norn::matrix::Action;
use runstav::methods::matrix::{Facts, Verdict};
use runstav::types::RequestId;
use serde_json::{Map, Value, json};
use verk::pair::PairWrite;

use super::permission::{BY_HUB, pick_allow};
use super::{EntryType, RpcId, Session, lock};
use crate::rules::{self, Listed};

#[cfg(test)]
mod tests;

/// What the rules need to know of a request, kept with one that is held: a new rule asks them again.
#[derive(Clone)]
pub(super) struct Question {
    pub call_id: String,
    /// The call with its raw input.
    pub step: crate::grants::Step,
    pub action: Action,
    pub facts: Facts,
    pub listed_file: bool,
    /// The agent offers a lasting yes: one that does not wants to ask each time.
    pub lasting_yes: bool,
    /// The write of the hub's own tool that it asks for.
    pub pass: Option<PairWrite>,
}

impl Question {
    /// Whether a rule may answer at all, before the rules are read: the session has a sandbox (REACH), nothing that
    /// stands in front of a rule asks, and the matrix would ask (VERDICT) and never refuses the other commands of a
    /// commit (RUN).
    fn may_be_answered(
        &self,
        reach: Option<Reach>,
        (verdict, run): (Verdict, Verdict),
    ) -> Option<Reach> {
        let may = self.lasting_yes
            && !self.listed_file
            && !self.step.always_asks()
            && !matches!(self.action, Action::PushMain | Action::PushCi)
            && !norn::matrix::always_ask(self.action)
            && verdict == Verdict::Ask
            && !(self.action == Action::Commit && run == Verdict::Never);
        reach.filter(|_| may)
    }
}

/// What a session can change with no question; none without a sandbox (ENFORCED).
fn reach_of(enforced: bool, role: norn::matrix::Role) -> Option<Reach> {
    enforced.then(|| {
        if role == norn::matrix::Role::Chat {
            Reach::Reads
        } else {
            Reach::Writes
        }
    })
}

/// The requests of HELD (each its card and the rules that answer it) that go on: a card that another request waits on,
/// which no rule covers, stays.
fn released(held: &[(Option<i64>, bool)]) -> Vec<bool> {
    held.iter()
        .map(|(card, answered)| {
            *answered
                && (card.is_none()
                    || held
                        .iter()
                        .all(|(other, answered)| other != card || *answered))
        })
        .collect()
}

/// The keys of a command's raw input that drgnx knows.
const KNOWN: [&str; 6] = [
    "command",
    "description",
    "timeout",
    "cwd",
    "workdir",
    "run_in_background",
];

/// Keys that ask for more rights when they are set.
const RIGHTS: [&str; 3] = [
    "dangerouslyDisableSandbox",
    "sandbox_permissions",
    "with_escalated_permissions",
];

/// A command as its raw input says it: its text, and the folder that the agent reports for the call.
#[derive(Debug, PartialEq)]
struct Call {
    command: String,
    folder: Option<PathBuf>,
}

/// INPUT read; none for a command that is not a text, for a key that drgnx does not know and for one that asks for
/// more rights.
fn call_of(input: &Value) -> Option<Call> {
    let object = input.as_object()?;
    let known = object.iter().all(|(key, value)| {
        KNOWN.contains(&key.as_str())
            || (RIGHTS.contains(&key.as_str()) && matches!(value, Value::Null | Value::Bool(false)))
    });
    let folder = match object.get("cwd").or_else(|| object.get("workdir")) {
        None | Some(Value::Null) => None,
        Some(folder) => Some(PathBuf::from(folder.as_str()?)),
    };
    known.then_some(())?;
    Some(Call {
        command: object.get("command")?.as_str()?.to_owned(),
        folder,
    })
}

/// Whether the command of INPUT can leave the shell in another folder: it enters one, or drgnx cannot read it.
fn moves_shell(input: Option<&Value>) -> bool {
    let command = input.and_then(|i| i.get("command")).and_then(Value::as_str);
    command.and_then(read).is_none_or(|reading| {
        reading.cd.is_some()
            || reading
                .parts
                .iter()
                .any(|part| matches!(part.program(), "cd" | "pushd" | "popd"))
    })
}

/// A request that waits: its number, its card, what the rules are asked, and the id that an answer names.
type Held = (u64, Option<i64>, Option<Question>, Option<RequestId>);

/// Said one time in a chat whose rules cannot be read.
const UNREADABLE: &str = "drgnx cannot read what you allowed, so it asks.";

impl Session {
    /// Whether a command of the session other than CALL can have left its shell in another folder.
    fn shell_moved(&self, call: &str) -> bool {
        let st = lock(&self.state);
        st.tools
            .iter()
            .filter(|(id, _)| id.as_str() != call)
            .filter_map(|(_, at)| st.entries.get(*at))
            .any(|entry| {
                entry.rest.get("kind").and_then(Value::as_str) == Some("execute")
                    && moves_shell(entry.rest.get("rawInput"))
            })
    }

    /// The rules of the project that answer Q; none when the card must ask.
    pub(super) async fn ruled(&self, q: &Question) -> Option<Vec<String>> {
        let verdict = self.dry_verdict(q.action, &q.facts).await;
        let run = self.dry_verdict(Action::CommandRun, &q.facts).await;
        let reach = reach_of(self.enforced, self.role());
        let reach = q.may_be_answered(reach, (verdict, run))?;
        let listed = self.hub.get()?.private_list().await.ok()?;
        let found = match q.action {
            Action::CodeEdit | Action::ChatProjectEdit => self.ruled_change(q, reach, listed).await,
            Action::CommandRun | Action::Commit | Action::CodeRead if q.step.kind == "execute" => {
                self.ruled_command(q, reach, listed).await
            }
            _ => return None,
        };
        found.unwrap_or_else(|e| {
            tracing::warn!(session = %self.id, "the rules of the project: {e:?}");
            self.say_unreadable();
            None
        })
    }

    fn say_unreadable(&self) {
        {
            let mut st = lock(&self.state);
            let said = |e: &Value| e.as_str() == Some(UNREADABLE);
            if st
                .entries
                .iter()
                .any(|e| e.rest.get("text").is_some_and(said))
            {
                return;
            }
            let mut rest = Map::new();
            rest.insert("text".into(), json!(UNREADABLE));
            rest.insert("by".into(), json!(BY_HUB));
            st.push(EntryType::Error, rest);
        }
        self.cell.changed();
    }

    async fn ruled_command(
        &self,
        q: &Question,
        reach: Reach,
        listed: Listed,
    ) -> Result<Option<Vec<String>>, runstav::wire::Error> {
        let Some(call) = call_of(&q.step.input) else {
            return Ok(None);
        };
        // the folder is the reported one; else the session's, unless its shell can be elsewhere: then only a command
        // that enters a folder by its full path says where it runs
        if call.folder.is_none()
            && self.shell_moved(&q.call_id)
            && !read(&call.command)
                .and_then(|r| r.cd)
                .is_some_and(|cd| cd.starts_with('/'))
        {
            return Ok(None);
        }
        let folder = call
            .folder
            .map_or_else(|| self.cwd.clone(), |f| self.cwd.join(f));
        let Some(bound) = rules::bound(&self.writer.db, &folder).await? else {
            return Ok(None);
        };
        let as_session = (self.cwd_trusted().await, reach);
        let reading =
            rules::reading(&self.writer.db, &bound, call.command, as_session, listed).await?;
        Ok(reading.answered_by())
    }

    async fn ruled_change(
        &self,
        q: &Question,
        reach: Reach,
        listed: Listed,
    ) -> Result<Option<Vec<String>>, runstav::wire::Error> {
        let paths: Vec<String> = match &q.pass {
            Some(PairWrite::Edit { path, .. } | PairWrite::Whole { path, .. }) => {
                vec![path.clone()]
            }
            None if matches!(q.step.kind.as_str(), "edit" | "delete" | "move") => q
                .step
                .paths
                .iter()
                .map(|p| self.cwd.join(p).display().to_string())
                .collect(),
            None => return Ok(None),
        };
        let Some(bound) = rules::bound(&self.writer.db, &self.cwd).await? else {
            return Ok(None);
        };
        let change = (paths, q.step.kind == "move");
        rules::answers_change(&self.writer.db, &bound, change, reach, listed).await
    }

    /// The held requests that the rules answer now go on: a new rule goes through the same order again, with a new look
    /// at the files behind each command. A card that another request waits on, which no rule covers, stays.
    pub async fn answer_held_by_rules(self: &Arc<Self>) {
        let held: Vec<Held> = {
            let st = self.locked();
            st.permissions
                .iter()
                .map(|p| {
                    let question = p.question.as_deref().cloned();
                    let id = p.public.id.as_ref().and_then(|id| match id {
                        RpcId::Int(n) => u64::try_from(*n).ok().map(RequestId::Num),
                        RpcId::Str(s) => Some(RequestId::Str(s.clone())),
                    });
                    (p.request, p.card, question, id)
                })
                .collect()
        };
        let mut answers = Vec::new();
        for (request, card, question, id) in &held {
            let rules = match question {
                Some(q) => self.ruled(q).await,
                None => None,
            };
            answers.push((*request, *card, rules, id.clone()));
        }
        let held: Vec<(Option<i64>, bool)> = answers
            .iter()
            .map(|(_, card, rules, _)| (*card, rules.is_some()))
            .collect();
        for ((request, _, rules, id), goes) in answers.iter().zip(released(&held)) {
            let (Some(rules), Some(id), true) = (rules, id, goes) else {
                continue;
            };
            let option = {
                let mut st = self.locked();
                st.permissions
                    .iter_mut()
                    .find(|p| p.request == *request)
                    .and_then(|p| {
                        p.rules = rules.clone();
                        pick_allow(&p.options)
                    })
            };
            // one that the card of an earlier answer released is gone already
            if option.is_some()
                && let Err(e) = self.answer_as(id, option.as_deref(), true).await
            {
                tracing::debug!(session = %self.id, "a held request was not answered: {e:?}");
            }
        }
    }
}
