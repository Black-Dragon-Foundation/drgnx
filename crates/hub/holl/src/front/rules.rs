//! The user's methods on what agents may do without a question: the folders that the user trusts, and the rules of a
//! project (`agents/rules/*`; the logic is `einherjar::rules`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use einherjar::rules::{Bound, Kept, Listed, Reading};
use fylgja::rules::{NoRule, Reach, Rule};
use runstav::methods::agents::{
    ById, ProjectRule, RuleAdd, RuleCommand, RuleFolder, RuleList, RulePart, RuleReading,
    TrustFolder, TrustedFolders,
};
use runstav::wire::Error;
use stofn::errors::{internal, invalid_at as invalid};

use super::{Front, settings_internal, settings_refused};
use crate::dispatch::Caller;

/// The most parts and rules of one answer.
const MOST: usize = 256;

/// `trusted-folders.toml` and the user's home.
fn trust_files() -> Result<(PathBuf, String), Error> {
    let env = runstav::paths::Env::process();
    let Some(home) = env.vars.get(stig::HOME_VAR).cloned() else {
        return Err(internal(format!("the hub has no {}", stig::HOME_VAR)));
    };
    Ok((
        runstav::paths::state_dir(&env).join("trusted-folders.toml"),
        home,
    ))
}

fn why(why: NoRule) -> &'static str {
    match why {
        NoRule::AlwaysAsks => "it is on the list that always asks",
        NoRule::Flag => "a flag or a word of it is not plain",
        NoRule::Path => "a path leaves the checkout or names a private file",
        NoRule::Untrusted => "git in a folder that you did not trust",
        NoRule::Behind => "a file that says what it does cannot be followed",
    }
}

fn said(reading: Reading) -> RuleReading {
    let readable = reading.readable && reading.parts.len() <= MOST;
    let seen = reading.seen();
    RuleReading {
        readable,
        seen,
        parts: reading
            .parts
            .into_iter()
            .take(MOST)
            .map(|part| RulePart {
                words: part.words,
                free: part.free,
                covered_by: part.covered_by,
                exact: matches!(part.proposal, Some(Rule::Exact { .. })),
                proposal: part.proposal.map(|rule| rule.title()),
                why: part.why.map(|w| why(w).to_owned()),
            })
            .collect(),
    }
}

fn listed_rules(mut rules: Vec<Kept>) -> RuleList {
    rules.sort_by(|a, b| a.stored.at.total_cmp(&b.stored.at).then(a.id.cmp(&b.id)));
    RuleList {
        rules: rules
            .into_iter()
            .take(MOST)
            .map(|kept| ProjectRule {
                id: kept.id,
                title: kept.stored.rule.title(),
                exact: matches!(kept.stored.rule, Rule::Exact { .. }),
                path: kept.stored.checkout.path.display().to_string(),
                at: kept.stored.at,
            })
            .collect(),
    }
}

impl Front {
    /// `agents/trust-folder`: the user's change to `<state>/trusted-folders.toml` through its one writer
    /// (`fylgja::trust::Trust::set`, the hub's one `Trust`), or with no path the file's names.
    pub(crate) async fn trust_folder(&self, p: TrustFolder) -> Result<TrustedFolders, Error> {
        let (file, home) = trust_files()?;
        let cell = self.tool_hub.cell.clone();
        let shown = file.clone();
        let listed = crate::clock::blocking(move |b| match p.path {
            Some(dir) => cell.trust.set(
                b,
                &file,
                Path::new(&home),
                Path::new(dir.as_str()),
                p.trusted,
            ),
            None => cell.trust.list(b, &file),
        })
        .await
        .map_err(settings_internal)?
        .map_err(|e| match e.kind() {
            villa::Kind::Invalid => settings_refused(e),
            _ => internal(e.message().to_owned()),
        })?;
        skyggna::wire::stop_untrusted(self).await;
        Ok(TrustedFolders {
            file: shown.display().to_string(),
            folders: listed.folders,
            untrusted: listed.untrusted,
        })
    }

    async fn rules_bound(&self, folder: &str) -> Result<Bound, Error> {
        einherjar::rules::bound(&self.writer.db, Path::new(folder))
            .await?
            .ok_or_else(|| invalid("folder", "no checkout of a project"))
    }

    /// Whether the user trusted the folder of BOUND, and what the deny list keeps out now.
    async fn rules_facts(&self, bound: &Bound) -> Result<(bool, Listed), Error> {
        let (file, home) = trust_files()?;
        let cell = self.tool_hub.cell.clone();
        let folder = bound.folder.clone();
        let trusted = crate::clock::blocking(move |b| {
            cell.trust
                .trusts(b, &file, Path::new(&home), &folder)
                .trusted
        })
        .await
        .map_err(settings_internal)?;
        let list = self.search.deny_list().await?;
        let listed: Listed =
            Arc::new(move |b: &saman::Blocking, path: &Path| list.refusal(b, path));
        Ok((trusted, listed))
    }

    /// `agents/rules/propose` and `agents/rules/try`.
    pub(crate) async fn rules_read(&self, p: RuleCommand) -> Result<RuleReading, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        let (git_ok, listed) = self.rules_facts(&bound).await?;
        let as_session = (git_ok, Reach::Reads);
        einherjar::rules::reading(&self.writer.db, &bound, p.command.0, as_session, listed)
            .await
            .map(said)
    }

    /// `agents/rules/add`.
    pub(crate) async fn rules_add(&self, c: &Caller, p: RuleAdd) -> Result<RuleList, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        let (git_ok, listed) = self.rules_facts(&bound).await?;
        // the card of a chat: it reads the project. A wider reach is the card's to show (step 4).
        let reach = if p.writes {
            Reach::Writes
        } else {
            Reach::Reads
        };
        match (p.command, p.files) {
            (Some(command), None) => {
                let yes = (p.only_this, p.seen.map(|seen| seen.0));
                einherjar::rules::add(
                    &self.writer,
                    c,
                    &bound,
                    command.0,
                    yes,
                    (git_ok, reach),
                    listed,
                )
                .await?;
            }
            (None, Some(path)) => {
                einherjar::rules::add_files(&self.writer, c, &bound, path.0, reach, listed).await?;
            }
            _ => return Err(invalid("command", "give a command or a path, one of them")),
        }
        // the questions that wait go through the whole order again
        for session in einherjar::host::Host::agent_hub(self).live_sessions() {
            session.answer_held_by_rules().await;
        }
        Ok(listed_rules(
            einherjar::rules::kept(&self.writer.db, &bound).await?,
        ))
    }

    /// `agents/rules/list`.
    pub(crate) async fn rules_list(&self, p: RuleFolder) -> Result<RuleList, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        Ok(listed_rules(
            einherjar::rules::kept(&self.writer.db, &bound).await?,
        ))
    }

    /// `agents/rules/remove`.
    pub(crate) async fn rules_remove(&self, c: &Caller, p: ById) -> Result<bool, Error> {
        einherjar::rules::remove(&self.writer, c, p.id.as_str().to_owned()).await
    }
}
