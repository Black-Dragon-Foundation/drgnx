//! The rules of a project at the hub (docs/develop/coordination.md, "Rules of a project"): which checkout a folder
//! counts as, the rules that the store holds for it, what a command is to them, and the user's own writes. What a rule
//! covers is `fylgja::rules`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fylgja::rules::{
    Behind, Checkout, NoRule, Place, Reach, Rule, Stored, checkout, judge, read, top_of,
};
use norn::store::CoordDb;
use runstav::wire::Error;
use stofn::errors::{internal, invalid_at as invalid};
use vitni::coord::Writer;

use crate::dispatch::Caller;

pub mod behind;
pub mod card;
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

/// Why a part of a command can have no rule, in the words of a sentence about it.
pub fn why(why: NoRule) -> &'static str {
    match why {
        NoRule::AlwaysAsks => "it is on the list that always asks",
        NoRule::Flag => "a flag or a word of it is not plain",
        NoRule::Path => "a path leaves the checkout or names a private file",
        NoRule::Untrusted => "git in a folder that you did not trust",
        NoRule::Behind => "a file that says what it does cannot be followed",
    }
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
    /// The files behind it now.
    pub behind: Vec<Behind>,
    /// The files that are not as at the yes of a rule that would cover it.
    pub changed: Vec<String>,
    /// Whether drgnx knows that it runs code of the project: its program does, or a file of the project says what it
    /// does.
    pub runs: bool,
}

/// What a command is to the rules.
#[derive(Clone, Debug)]
pub struct Reading {
    /// Whether drgnx reads the text; false: it always asks.
    pub readable: bool,
    pub parts: Vec<Part>,
}

impl Reading {
    /// The mark of the files behind the command, as the card showed them.
    pub fn seen(&self) -> String {
        let parts: Vec<&[Behind]> = self.parts.iter().map(|p| p.behind.as_slice()).collect();
        behind::seen(&parts)
    }

    /// The rules that answer the whole command: each part is covered or reads only what the part before it wrote. None
    /// when one part asks.
    pub fn answered_by(&self) -> Option<Vec<String>> {
        if !self.readable || self.parts.is_empty() {
            return None;
        }
        let mut ids: Vec<String> = Vec::new();
        for part in &self.parts {
            match &part.covered_by {
                Some(id) if !ids.contains(id) => ids.push(id.clone()),
                Some(_) => {}
                None if part.free => {}
                None => return None,
            }
        }
        (!ids.is_empty()).then_some(ids)
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> Result<T, Error> {
    crate::clock::blocking(f)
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
    let mut rules = kept_anywhere(db, bound).await?;
    rules.retain(|kept| kept.stored.checkout == bound.checkout);
    Ok(rules)
}

/// [`kept`] with the rules that the user gave in other checkouts of the project too: none of those answers here.
pub async fn kept_anywhere(db: &CoordDb, bound: &Bound) -> Result<Vec<Kept>, Error> {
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
            Some(Kept {
                id: grant.id,
                stored,
            })
        })
        .collect())
}

/// COMMAND as the rules see it from BOUND's folder, for a session of reach REACH. GIT_OK: the user trusted the folder.
pub fn judge_command(
    b: &saman::Blocking,
    bound: &Bound,
    command: &str,
    (git_ok, reach): (bool, Reach),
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
                behind: Vec::new(),
                changed: Vec::new(),
                runs: false,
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
                    said.free = judged.free;
                    let Some(files) = (match judged.free {
                        true => Some(Vec::new()),
                        false => behind::behind(b, &bound.top, folder, &said.words),
                    }) else {
                        said.why = Some(NoRule::Behind);
                        return said;
                    };
                    said.why = None;
                    said.runs = judged.runs_code() || files.iter().any(|file| file.hash.is_some());
                    said.behind = files;
                    // a rule answers a session with the reach of its yes or less, and only while the files behind
                    // the command are those that the user saw
                    said.covered_by = rules
                        .iter()
                        .find(|kept| {
                            kept.stored.reach >= reach
                                && kept.stored.behind == said.behind
                                && kept.stored.rule.covers(b, &place, &judged)
                        })
                        .map(|kept| kept.id.clone());
                    if !said.free && said.covered_by.is_none() {
                        let stale = rules.iter().find(|kept| {
                            kept.stored.reach >= reach
                                && kept.stored.rule.covers(b, &place, &judged)
                        });
                        if let Some(kept) = stale {
                            said.changed = behind::changed(&kept.stored.behind, &said.behind);
                        }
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
    as_session: (bool, Reach),
    listed: Listed,
) -> Result<Reading, Error> {
    let rules = kept(db, bound).await?;
    let bound = bound.clone();
    blocking(move |b| judge_command(b, &bound, &command, as_session, &listed, &rules)).await
}

/// The rules that answer a change of PATHS (full names) in BOUND, a move with MOVES. None: the change asks.
pub async fn answers_change(
    db: &CoordDb,
    bound: &Bound,
    (paths, moves): (Vec<String>, bool),
    reach: Reach,
    listed: Listed,
) -> Result<Option<Vec<String>>, Error> {
    let rules = kept(db, bound).await?;
    let bound = bound.clone();
    blocking(move |b| {
        let refusal = |path: &Path| listed(b, path);
        let place = Place {
            root: &bound.top,
            folder: &bound.top,
            listed: &refusal,
        };
        rules
            .iter()
            .find(|kept| {
                kept.stored.reach >= reach
                    && kept.stored.rule.covers_change(b, &place, &paths, moves)
            })
            .map(|kept| vec![kept.id.clone()])
    })
    .await
}

/// The user's yes to COMMAND in BOUND: the hub derives each rule itself from the parts that ask, never from a text
/// that a caller sends. ONLY_THIS keeps the exact words. SEEN is the mark of the files that the card showed: a yes to
/// files that changed since is refused.
pub async fn add(
    writer: &Writer,
    caller: &Caller,
    bound: &Bound,
    command: String,
    (only_this, seen): (bool, Option<String>),
    as_session: (bool, Reach),
    listed: Listed,
) -> Result<(), Error> {
    let reading = reading(&writer.db, bound, command, as_session, listed).await?;
    if seen.is_some_and(|seen| seen != reading.seen()) {
        return Err(invalid(
            "seen",
            "a file that the command runs changed: look at it again",
        ));
    }
    let mut rules: Vec<(Rule, Vec<Behind>)> = Vec::new();
    for part in reading.parts {
        let Some(proposed) = part.proposal else {
            continue;
        };
        let rule = if only_this {
            Rule::Exact { words: part.words }
        } else {
            proposed
        };
        let rule = (rule, part.behind);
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
    keep(writer, caller, bound, as_session.1, rules).await
}

/// The user's yes to changes of PATH in BOUND: a file, a folder with all in it, or with an empty PATH the whole
/// project. A file that starts programs gets no rule.
pub async fn add_files(
    writer: &Writer,
    caller: &Caller,
    bound: &Bound,
    path: String,
    reach: Reach,
    listed: Listed,
) -> Result<(), Error> {
    let (top, wanted) = (bound.top.clone(), path);
    let rule = blocking(move |b| {
        if wanted.is_empty() {
            return Some(Rule::Files {
                at: String::new(),
                folder: true,
            });
        }
        let refusal = |path: &Path| listed(b, path);
        let place = Place {
            root: &top,
            folder: &top,
            listed: &refusal,
        };
        let at = place.changed(b, &wanted)?;
        let folder = eitri::fs::is_dir(b, top.join(&at));
        Some(Rule::Files {
            at: at.to_str()?.to_owned(),
            folder,
        })
    })
    .await?;
    let Some(rule) = rule else {
        return Err(invalid(
            "files",
            "no rule for this path: it leaves the project, is private, or starts programs",
        ));
    };
    keep(writer, caller, bound, reach, vec![(rule, Vec::new())]).await
}

/// RULES written as grants of BOUND's project, through the user's one writer.
async fn keep(
    writer: &Writer,
    caller: &Caller,
    bound: &Bound,
    reach: Reach,
    rules: Vec<(Rule, Vec<Behind>)>,
) -> Result<(), Error> {
    let (project, at) = (bound.project, crate::wake::now());
    let mut stored = Vec::new();
    for (rule, behind) in rules {
        let title = rule.title();
        let data = serde_json::to_value(Stored {
            rule,
            reach,
            behind,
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
