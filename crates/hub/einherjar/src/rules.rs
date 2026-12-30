//! The rules of a project at the hub (docs/develop/coordination.md, "Rules of a project"): which checkout a folder
//! counts as, the rules that the store holds for it, what a command is to them, and the user's own writes. What a rule
//! covers is `fylgja::rules`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fylgja::rules::{Checkout, NoRule, Place, Rule, Stored, checkout, judge, read, top_of};
use norn::store::CoordDb;
use runstav::wire::Error;
use stofn::errors::{internal, invalid_at as invalid};
use vitni::coord::Writer;

use crate::dispatch::Caller;

#[cfg(test)]
mod tests;

/// Why the user's deny list keeps a path out (none: it does not).
pub type Listed = Arc<dyn Fn(&saman::Blocking, &Path) -> Option<String> + Send + Sync>;

/// A folder and the checkout of a project that it is in.
#[derive(Clone, Debug)]
pub struct Bound {
    /// The project's `n`.
    pub project: i64,
    pub checkout: Checkout,
    /// The top of the work tree that the folder is in.
    pub top: PathBuf,
    pub folder: PathBuf,
}

/// A rule of the store.
#[derive(Clone, Debug)]
pub struct Kept {
    pub id: String,
    pub stored: Stored,
}

/// One part of a command.
#[derive(Clone, Debug)]
pub struct Part {
    pub words: Vec<String>,
    /// It reads only the text of the part before it: it needs no rule.
    pub free: bool,
    /// The id of the rule that covers it.
    pub covered_by: Option<String>,
    /// The rule that the user can give for it.
    pub proposal: Option<Rule>,
    pub why: Option<NoRule>,
}

/// What a command is to the rules.
#[derive(Clone, Debug)]
pub struct Reading {
    /// Whether drgnx reads the text; false: it always asks.
    pub readable: bool,
    pub parts: Vec<Part>,
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> Result<T, Error> {
    saman::spawn_blocking("einherjar-rules", f)
        .await
        .map_err(|e| internal(format!("the rules of the project: {e}")))
}

/// The checkout that FOLDER counts as; none outside a repository of a project. A tree that the hub made counts by the
/// hub's record of where it came from, never by what git in the tree says.
pub async fn bound(db: &CoordDb, folder: &Path) -> Result<Option<Bound>, Error> {
    let at = folder.to_path_buf();
    let here = blocking(move |b| {
        let folder = eitri::fs::canonicalize(b, &at).ok()?;
        let top = top_of(b, &folder)?;
        Some((folder, top))
    })
    .await?;
    let Some((folder, top)) = here else {
        return Ok(None);
    };
    let tree = top.to_string_lossy().into_owned();
    let source = db
        .read(move |c| Ok(norn::read::work::base(c, &tree)?.map(|base| base.repo)))
        .await
        .map_err(|e| internal(format!("the record of the tree: {e}")))?;
    let source = source.map_or_else(|| top.clone(), PathBuf::from);
    let Some(checkout) = blocking(move |b| checkout(b, &top_of(b, &source)?)).await? else {
        return Ok(None);
    };
    let found = norn::project::folder::repo_of(db, &checkout.path)
        .await
        .map_err(|e| internal(e.to_string()))?;
    Ok(found.map(|found| Bound {
        project: found.n,
        checkout,
        top,
        folder,
    }))
}

/// The active rules of BOUND's project that the user gave in this checkout. A rule of a form that this version does
/// not know is no rule. An error: the store cannot be read, and then there is no rule.
pub async fn kept(db: &CoordDb, bound: &Bound) -> Result<Vec<Kept>, Error> {
    let (project, at) = (bound.project, crate::wake::now());
    let grants = db
        .read(move |c| Ok(norn::grants::rules_of(c, project, at)?))
        .await
        .map_err(|e| internal(format!("the rules of the project: {e}")))?;
    Ok(grants
        .into_iter()
        .filter_map(|grant| {
            let norn::grants::What::Rule(data) = &grant.what else {
                return None;
            };
            let stored = Stored::parse(data)?;
            (stored.checkout == bound.checkout).then_some(Kept {
                id: grant.id,
                stored,
            })
        })
        .collect())
}

/// COMMAND as the rules see it from BOUND's folder. GIT_OK: the user trusted the folder.
pub fn judge_command(
    b: &saman::Blocking,
    bound: &Bound,
    command: &str,
    git_ok: bool,
    listed: &Listed,
    rules: &[Kept],
) -> Reading {
    let Some(reading) = read(command) else {
        return Reading {
            readable: false,
            parts: Vec::new(),
        };
    };
    let folder = match &reading.cd {
        Some(cd) => eitri::fs::canonicalize(b, bound.folder.join(cd)).ok(),
        None => Some(bound.folder.clone()),
    };
    // a command that leaves the work tree, or enters another repository, is not of this checkout
    let folder = folder.filter(|folder| top_of(b, folder).as_ref() == Some(&bound.top));
    let parts = reading
        .parts
        .iter()
        .map(|part| {
            let mut said = Part {
                words: part.texts(),
                free: false,
                covered_by: None,
                proposal: None,
                why: Some(NoRule::Path),
            };
            let Some(folder) = &folder else {
                return said;
            };
            let refusal = |path: &Path| listed(b, path);
            let place = Place {
                root: &bound.top,
                folder,
                listed: &refusal,
            };
            match judge(b, &place, part, git_ok) {
                Ok(judged) => {
                    said.why = None;
                    said.free = judged.free;
                    said.covered_by = rules
                        .iter()
                        .find(|kept| kept.stored.rule.covers(b, &place, &judged))
                        .map(|kept| kept.id.clone());
                    if !said.free && said.covered_by.is_none() {
                        // no history yet: nothing was allowed or denied before
                        said.proposal = Some(Rule::propose(b, &place, &judged, &[], &[]));
                    }
                }
                Err(why) => said.why = Some(why),
            }
            said
        })
        .collect();
    Reading {
        readable: true,
        parts,
    }
}

/// [`judge_command`] with the rules of the store.
pub async fn reading(
    db: &CoordDb,
    bound: &Bound,
    command: String,
    git_ok: bool,
    listed: Listed,
) -> Result<Reading, Error> {
    let rules = kept(db, bound).await?;
    let bound = bound.clone();
    blocking(move |b| judge_command(b, &bound, &command, git_ok, &listed, &rules)).await
}

/// The user's yes to COMMAND in BOUND: the hub derives each rule itself from the parts that ask, never from a text
/// that a caller sends. ONLY_THIS keeps the exact words.
pub async fn add(
    writer: &Writer,
    caller: &Caller,
    bound: &Bound,
    command: String,
    only_this: bool,
    git_ok: bool,
    listed: Listed,
) -> Result<(), Error> {
    let reading = reading(&writer.db, bound, command, git_ok, listed).await?;
    let mut rules: Vec<Rule> = Vec::new();
    for part in reading.parts {
        let Some(proposed) = part.proposal else {
            continue;
        };
        let rule = if only_this {
            Rule::Exact { words: part.words }
        } else {
            proposed
        };
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    if rules.is_empty() {
        return Err(invalid(
            "command",
            "there is nothing to allow: each part runs already or always asks",
        ));
    }
    let (project, at) = (bound.project, crate::wake::now());
    let mut stored = Vec::new();
    for rule in rules {
        let title = rule.title();
        let data = serde_json::to_value(Stored {
            rule,
            checkout: bound.checkout.clone(),
            at,
        })
        .map_err(|e| internal(format!("the rule: {e}")))?;
        stored.push((data, title));
    }
    writer
        .write(caller, "agents/rules/add", move |tx| {
            for (data, title) in stored {
                norn::grants::create_rule(tx, project, data, title)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| internal(format!("Not stored: drgnx could not write the rule: {e}")))
}

/// Take the rule ID back; false when there is no active rule of this id.
pub async fn remove(writer: &Writer, caller: &Caller, id: String) -> Result<bool, Error> {
    writer
        .write(caller, "agents/rules/remove", move |tx| {
            Ok(norn::grants::revoke_rule(tx, &id)?)
        })
        .await
        .map_err(|e| {
            internal(format!(
                "Not removed: drgnx could not write the change: {e}"
            ))
        })
}
