//! The user's methods on what agents may do without a question: the folders that the user trusts, and the rules of a
//! project (`agents/rules/*`; the logic is `einherjar::rules`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use einherjar::rules::{Bound, Listed, Reading};
use fylgja::rules::{Reach, Rule};
use runstav::methods::agents::{
    ById, RuleAdd, RuleAsk, RuleCard, RuleCommand, RuleFolder, RuleList, RulePart, RuleReading,
    RuleWide, TrustFolder, TrustedFolders,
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

fn said(reading: Reading, too_wide: Option<RuleWide>) -> RuleReading {
    let readable = reading.readable && reading.parts.len() <= MOST;
    let seen = reading.seen();
    RuleReading {
        readable,
        seen,
        too_wide,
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
                why: part.why.map(|w| einherjar::rules::why(w).to_owned()),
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
        let command = p.command.0;
        let reading =
            einherjar::rules::reading(&self.writer.db, &bound, command, as_session, listed.clone())
                .await?;
        let (reading, too_wide) = crate::clock::blocking(move |b| {
            let wide = einherjar::rules::list::too_wide(b, &bound, &reading, as_session, &listed);
            (reading, wide)
        })
        .await
        .map_err(settings_internal)?;
        Ok(said(reading, too_wide))
    }

    /// The rules of BOUND's checkout as the list shows them; ADDED are the ids of the call's new rules.
    async fn rules_shown(&self, bound: Bound, added: Vec<String>) -> Result<RuleList, Error> {
        let (git_ok, listed) = self.rules_facts(&bound).await?;
        let kept = einherjar::rules::kept(&self.writer.db, &bound).await?;
        let days = self.settings.current().loaded.values.retention.answer_days;
        let past = einherjar::rules::past::of_store(&self.writer.db, &bound, days).await?;
        let mut list = crate::clock::blocking(move |b| {
            let as_session = (git_ok, Reach::Reads);
            let again = einherjar::rules::past::again(b, &bound, &kept, &past, as_session, &listed);
            let mut list = einherjar::rules::list::listed(b, &bound, kept, as_session, &listed);
            list.again = again;
            list.answers = u32::try_from(past.kept()).unwrap_or(u32::MAX);
            list.days = u32::try_from(past.days()).unwrap_or(u32::MAX);
            list
        })
        .await
        .map_err(settings_internal)?;
        list.added = added;
        Ok(list)
    }

    /// The questions that wait go through the whole order again.
    async fn rules_changed(&self) {
        for session in einherjar::host::Host::agent_hub(self).live_sessions() {
            session.answer_held_by_rules().await;
        }
    }

    /// `agents/rules/card`.
    pub(crate) async fn rules_card(&self, c: &Caller, p: RuleAsk) -> Result<RuleCard, Error> {
        einherjar::host::Host::agent_hub(self)
            .rule_card(c, p.id.as_str(), &p.request)
            .await
    }

    /// `agents/rules/add`.
    pub(crate) async fn rules_add(&self, c: &Caller, p: RuleAdd) -> Result<RuleList, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        let (git_ok, listed) = self.rules_facts(&bound).await?;
        // the card says that an agent which writes its own copy is in the rule, and sends WRITES
        let reach = if p.writes {
            Reach::Writes
        } else {
            Reach::Reads
        };
        let replace = p.replace.map(|id| id.as_str().to_owned());
        let added = match (p.command, p.files, replace) {
            (Some(command), None, None) => {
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
                .await?
            }
            (None, Some(path), replace) => {
                einherjar::rules::add_files(&self.writer, c, &bound, path.0, reach, listed, replace)
                    .await?
            }
            (None, None, Some(old)) => {
                einherjar::rules::change(&self.writer, c, &bound, old, p.only_this, git_ok, listed)
                    .await?
            }
            _ => return Err(invalid("command", "give a command or a path, one of them")),
        };
        self.rules_changed().await;
        self.rules_shown(bound, added).await
    }

    /// `agents/rules/restore`.
    pub(crate) async fn rules_restore(&self, c: &Caller, p: ById) -> Result<bool, Error> {
        let restored = einherjar::rules::restore(&self.writer, c, p.id.as_str().to_owned()).await?;
        if restored {
            self.rules_changed().await;
        }
        Ok(restored)
    }

    /// `agents/rules/list`.
    pub(crate) async fn rules_list(&self, p: RuleFolder) -> Result<RuleList, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        self.rules_shown(bound, Vec::new()).await
    }

    /// `agents/rules/forget`: the answers of the project of FOLDER keep no command from now on; the rules stay.
    pub(crate) async fn rules_forget(&self, c: &Caller, p: RuleFolder) -> Result<RuleList, Error> {
        let bound = self.rules_bound(p.folder.as_str()).await?;
        let project = bound.project;
        self.writer
            .write(c, "agents/rules/forget", move |tx| {
                norn::write::cards::card_forget_answers(tx, project)
            })
            .await
            .map_err(|e| internal(format!("the answers were not removed: {e:?}")))?;
        self.rules_shown(bound, Vec::new()).await
    }

    /// `agents/rules/remove`.
    pub(crate) async fn rules_remove(&self, c: &Caller, p: ById) -> Result<bool, Error> {
        einherjar::rules::remove(&self.writer, c, p.id.as_str().to_owned()).await
    }
}
