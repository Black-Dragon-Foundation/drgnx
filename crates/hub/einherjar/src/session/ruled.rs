//! The rules of the project at a permission request (docs/develop/coordination.md, "Rules of a project"): the last
//! answer before the matrix's card. A rule only turns an Ask into an Allow: a Never, the list that always asks, a row
//! that must always ask and a request with no lasting yes stay in front of it.

use std::path::PathBuf;
use std::sync::Arc;

use fylgja::rules::{Reach, read};
use norn::matrix::Action;
use runstav::methods::agents::RuleCard;
use runstav::methods::matrix::{Facts, Verdict};
use runstav::types::RequestId;
use serde_json::{Map, Value, json};
use verk::pair::PairWrite;

use super::permission::{BY_HUB, pick_allow};
use super::{EntryType, RpcId, Session, lock};
use crate::rules::{self, Listed, card};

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

/// What the sandbox of a session of reach REACH holds, in one sentence; WEB: it has the browser's web proxy.
fn sandbox_says(reach: Option<Reach>, web: bool) -> String {
    let Some(reach) = reach else {
        return "This agent runs with no sandbox.".to_owned();
    };
    let net = match web {
        true => "it can use the internet",
        false => "no open internet",
    };
    let files = match reach {
        Reach::Reads => "your files are read only",
        Reach::Writes => "it writes only its own copy of the project",
    };
    format!("The sandbox holds it: {net}, and {files}.")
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

/// Why a question of another kind than a command or a change of files has no rule.
const NO_RULE_HERE: &str = "drgnx has no rule for this kind of question.";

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

    /// What the row of the card for Q may keep: whether the command of CALL has private text, and where it was asked
    /// (none for a step that is no command in a project).
    pub(super) async fn kept_of(
        &self,
        q: &Question,
        call: Option<&Value>,
    ) -> (bool, Option<Value>) {
        // the whole command as sent: the facts' copy is bounded
        let command = call
            .and_then(|t| t.pointer("/rawInput/command").or_else(|| t.get("title")))
            .and_then(Value::as_str);
        let paths = q.facts.paths.iter().map(|p| p.as_str().to_owned());
        let texts: Vec<String> = command
            .map(str::to_owned)
            .into_iter()
            .chain(paths)
            .collect();
        if texts.is_empty() {
            return (false, None);
        }
        let secret = command.is_some_and(|c| runstav::secrets::looks_like_secret(c).is_some());
        let hidden = secret
            || crate::private_entry::names_private(
                self.front().as_deref(),
                self.cwd.clone(),
                texts,
            )
            .await;
        if q.step.kind != "execute" {
            return (hidden, None);
        }
        let folder = self.command_in(q).ok().map(|(_, folder)| folder);
        let at = folder.clone().unwrap_or_else(|| self.cwd.clone());
        let place = match rules::bound(&self.writer.db, &at).await {
            Ok(bound) => bound.map(
                |b| json!({"project": b.project, "checkout": b.checkout.path, "folder": folder}),
            ),
            Err(e) => {
                tracing::debug!(session = %self.id, "a card names no place: {e:?}");
                None
            }
        };
        (hidden, place)
    }

    /// The rules IDS of the project in words, as the line under the step says them.
    pub(super) async fn rule_names(&self, ids: &[String]) -> Vec<String> {
        let ids = ids.to_vec();
        let found = self
            .writer
            .db
            .read(move |c| {
                let mut data = Vec::new();
                for id in &ids {
                    data.extend(norn::grants::rule_of(c, id)?);
                }
                Ok(data)
            })
            .await
            .unwrap_or_default();
        found
            .iter()
            .filter_map(fylgja::rules::Stored::parse)
            .map(|stored| stored.rule.named())
            .collect()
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

    /// The command that Q asks for and the folder that it runs in; or why drgnx does not know them.
    fn command_in(&self, q: &Question) -> Result<(String, PathBuf), &'static str> {
        let Some(call) = call_of(&q.step.input) else {
            return Err("It asks for more than drgnx knows.");
        };
        // the folder is the reported one; else the session's, unless its shell can be elsewhere: then only a command
        // that enters a folder by its full path says where it runs
        if call.folder.is_none()
            && self.shell_moved(&q.call_id)
            && !read(&call.command)
                .and_then(|r| r.cd)
                .is_some_and(|cd| cd.starts_with('/'))
        {
            return Err("drgnx does not know in which folder it runs.");
        }
        let folder = call
            .folder
            .map_or_else(|| self.cwd.clone(), |f| self.cwd.join(f));
        Ok((call.command, folder))
    }

    /// The files that Q changes, by their full names, and whether it moves one; none when Q is no change.
    fn change_of(&self, q: &Question) -> Option<(Vec<String>, bool)> {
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
            _ => return None,
        };
        Some((paths, q.step.kind == "move"))
    }

    async fn ruled_command(
        &self,
        q: &Question,
        reach: Reach,
        listed: Listed,
    ) -> Result<Option<Vec<String>>, runstav::wire::Error> {
        let Ok((command, folder)) = self.command_in(q) else {
            return Ok(None);
        };
        let Some(bound) = rules::bound(&self.writer.db, &folder).await? else {
            return Ok(None);
        };
        let as_session = (self.cwd_trusted().await, reach);
        let reading = rules::reading(&self.writer.db, &bound, command, as_session, listed).await?;
        Ok(reading.answered_by())
    }

    async fn ruled_change(
        &self,
        q: &Question,
        reach: Reach,
        listed: Listed,
    ) -> Result<Option<Vec<String>>, runstav::wire::Error> {
        let Some(change) = self.change_of(q) else {
            return Ok(None);
        };
        let Some(bound) = rules::bound(&self.writer.db, &self.cwd).await? else {
            return Ok(None);
        };
        rules::answers_change(&self.writer.db, &bound, change, reach, listed).await
    }

    /// What the card of the question REQUEST can give for more than once (`agents/rules/card`).
    pub(crate) async fn rule_card(
        &self,
        request: &RequestId,
    ) -> Result<RuleCard, runstav::wire::Error> {
        let question = {
            let st = self.locked();
            let Some(p) = st.permissions.iter().find(|p| p.is(request)) else {
                return Err(st.no_such_request(request));
            };
            p.question.as_deref().cloned()
        };
        let reach = reach_of(self.enforced, self.role());
        // what the sandbox holds is about what a command does, not about a change of files
        let change = question
            .as_ref()
            .is_some_and(|q| self.change_of(q).is_some());
        let mut card = match (question, reach) {
            (_, None) => card::off("This agent runs with no sandbox, so no rule answers it."),
            (None, _) => card::off(NO_RULE_HERE),
            (Some(q), Some(reach)) => self.card_of(&q, reach).await?,
        };
        let web = lock(&self.net)
            .as_ref()
            .is_some_and(crate::net::SessionNet::has_web);
        if !change {
            card.sandbox = sandbox_says(reach, web);
        }
        Ok(card)
    }

    /// Why no rule answers Q, whatever its words are.
    async fn never_ruled(&self, q: &Question) -> Option<&'static str> {
        let verdict = self.dry_verdict(q.action, &q.facts).await;
        let run = self.dry_verdict(Action::CommandRun, &q.facts).await;
        let why = if q.listed_file {
            "It changes a file that starts programs, so it always asks."
        } else if matches!(q.action, Action::PushMain | Action::PushCi) {
            "A push always asks."
        } else if q.step.always_asks() || norn::matrix::always_ask(q.action) {
            "A command of this kind always asks."
        } else if !q.lasting_yes {
            "The agent asks each time for this."
        } else if verdict != Verdict::Ask || (q.action == Action::Commit && run == Verdict::Never) {
            "Your settings do not leave this to a rule."
        } else {
            return None;
        };
        Some(why)
    }

    /// [`Session::rule_card`] of a question that rules are asked about, for a session of reach REACH.
    async fn card_of(&self, q: &Question, reach: Reach) -> Result<RuleCard, runstav::wire::Error> {
        if let Some(why) = self.never_ruled(q).await {
            return Ok(card::off(why));
        }
        let listed = match self.hub.get() {
            Some(hub) => hub.private_list().await.ok(),
            None => None,
        };
        let Some(listed) = listed else {
            return Ok(card::off(UNREADABLE));
        };
        let change = match q.action {
            Action::CodeEdit | Action::ChatProjectEdit => self.change_of(q),
            _ => None,
        };
        let command = match q.action {
            Action::CommandRun | Action::Commit | Action::CodeRead if q.step.kind == "execute" => {
                Some(self.command_in(q))
            }
            _ => None,
        };
        let (command, folder) = match (command, &change) {
            (Some(Ok((command, folder))), _) => (Some(command), folder),
            (Some(Err(why)), _) => return Ok(card::off(why)),
            (None, Some(_)) => (None, self.cwd.clone()),
            (None, None) => return Ok(card::off(NO_RULE_HERE)),
        };
        let Some(bound) = rules::bound(&self.writer.db, &folder).await? else {
            return Ok(card::off("This folder is not a checkout of a project."));
        };
        let kept = rules::kept_anywhere(&self.writer.db, &bound).await?;
        let days = self.settings.current().loaded.values.retention.answer_days;
        let past = rules::past::of_store(&self.writer.db, &bound, days).await?;
        let trusted = self.cwd_trusted().await;
        crate::clock::blocking(move |b| {
            let mut kept = card::Rules::part(kept, &bound);
            kept.past = past;
            match (command, change) {
                (Some(command), _) => {
                    card::of_command(b, &bound, &command, (trusted, reach), &listed, &kept)
                }
                (None, Some((paths, moves))) => {
                    card::of_change(b, &bound, (&paths, moves), reach, &listed, &kept)
                }
                (None, None) => card::off(NO_RULE_HERE),
            }
        })
        .await
        .map_err(|e| stofn::errors::internal(format!("the card of the question: {e}")))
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
