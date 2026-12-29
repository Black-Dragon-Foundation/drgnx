//! The one place that judges a call. What counts is what every extension that the call went through, the one that
//! runs, and the origin may all do. What an extension may not see is `not-found`; what it sees and may not do is
//! `refused`. The place's document and view count as seen. The grant is read at each call, so a removal acts at once.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use bod::Origin;
use mal::rights::{Granted, Projects, Right, RightSet};

use crate::Caller;
use crate::editor::{Editor, err};
use crate::generated::drgnx_api_v0_2_0::types::{Error, ErrorKind};
use crate::ports::{AgentAct, DocFacts, Facts};

fn refused(right: Right) -> Error {
    err(
        ErrorKind::Refused,
        &format!("This needs the right `{}`.", right.name()),
    )
}

fn not_found() -> Error {
    err(ErrorKind::NotFound, "There is no such document.")
}

/// Whether the grant G holds in PROJECT; none (no project) only for a grant of all projects.
fn in_projects(g: &Granted, project: Option<&Path>) -> bool {
    match &g.projects {
        Projects::All => true,
        Projects::Only(roots) => project.is_some_and(|p| roots.contains(p)),
    }
}

/// The path that PATH names on disk: the longest part that exists is resolved, links followed, and the rest is applied
/// by parts. None: it cannot be told (the extension host's thread, which no runtime owns, reads the disk).
fn real(path: &Path) -> Option<PathBuf> {
    saman::entry(|b| {
        let mut head = path;
        let mut tail = Vec::new();
        loop {
            match eitri::fs::canonicalize(b, head) {
                Ok(mut out) => {
                    for part in tail.iter().rev() {
                        match part {
                            Component::ParentDir => {
                                out.pop();
                            }
                            Component::CurDir => {}
                            other => out.push(other),
                        }
                    }
                    return Some(out);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tail.push(head.components().next_back()?);
                    head = head.parent()?;
                }
                Err(_) => return None,
            }
        }
    })
    .ok()
    .flatten()
}

/// `*` and `?` within one part of a path.
fn part_matches(pattern: &str, part: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = part.chars().collect();
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) && p[i] != '*' {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((at, from)) = star {
            i = at + 1;
            j = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// A pattern against the parts of a path; `**` takes any number of parts.
fn path_matches(pattern: &[&str], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|n| path_matches(rest, &path[n..])),
        Some((first, rest)) => path
            .split_first()
            .is_some_and(|(s, tail)| part_matches(first, s) && path_matches(rest, tail)),
    }
}

/// Whether the file of the document FACTS is one that the grant G names. A grant with no pattern is for each document.
fn in_files(g: &Granted, facts: &DocFacts) -> bool {
    if g.files.is_empty() {
        return true;
    }
    let (Some(project), Some(path)) = (&facts.project, &facts.path) else {
        return false;
    };
    let (Some(root), Some(path)) = (real(project), real(path)) else {
        return false;
    };
    let Ok(inside) = path.strip_prefix(&root) else {
        return false;
    };
    // macOS takes no account of case
    let fold = |s: &str| {
        if cfg!(target_os = "macos") {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    let parts: Vec<String> = inside
        .components()
        .map(|c| fold(&c.as_os_str().to_string_lossy()))
        .collect();
    g.files.iter().any(|pattern| {
        let pattern = fold(pattern);
        let pattern: Vec<&str> = pattern.split('/').collect();
        path_matches(&pattern, &parts)
    })
}

/// The root of the project that CALLER's place is in.
fn place_project(caller: &Caller) -> Option<&Path> {
    caller
        .place
        .as_ref()
        .and_then(|p| p.project.as_ref())
        .map(|p| p.root.as_path())
}

/// How a call looks at a document: by its number, or through a view.
#[derive(Clone, Copy)]
pub(crate) enum Through {
    Number,
    View(u64),
}

impl Editor {
    /// The rights of every extension that the call goes through and of the one that runs.
    fn chain(&self, caller: &Caller) -> Vec<Arc<RightSet>> {
        caller
            .via
            .iter()
            .chain(std::iter::once(&caller.extension))
            .map(|name| self.rights.get(name).map(|r| r.now()).unwrap_or_default())
            .collect()
    }

    /// Whether the agent that started the call, if one did, may do ACT.
    pub(crate) fn agent_allows(&self, caller: &Caller, act: AgentAct<'_>) -> bool {
        match &caller.origin {
            Origin::Agent(agent) => self.facts.as_ref().is_some_and(|f| f.agent_may(agent, act)),
            Origin::User | Origin::Extension(_) => true,
        }
    }

    fn facts(&self) -> Result<&Arc<dyn Facts>, Error> {
        self.facts.as_ref().ok_or_else(|| {
            err(
                ErrorKind::Unavailable,
                "The editor has no documents open yet.",
            )
        })
    }

    /// Whether every one in the chain may read the document DOC (FACTS), looked at THROUGH.
    fn granted_read(&self, caller: &Caller, doc: u64, facts: &DocFacts, through: Through) -> bool {
        let project = facts.project.as_deref();
        let place = caller.place.as_ref();
        // `read-started` is for the call's own document, and a view only when it is the call's own view
        let started = place.is_some_and(|p| {
            p.document == doc
                && match through {
                    Through::Number => true,
                    Through::View(v) => p.view == v,
                }
        });
        let of_project = project.is_some() && place_project(caller) == project;
        self.agent_allows(caller, AgentAct::Read(doc))
            && self.chain(caller).iter().all(|set| {
                set.granted.iter().any(|g| {
                    ((g.right == Right::ReadStarted && started)
                        || (g.right == Right::ReadProject && of_project))
                        && in_projects(g, project)
                        && in_files(g, facts)
                })
            })
    }

    /// The facts of the document DOC when the call may read it.
    pub(crate) fn may_read(
        &self,
        caller: &Caller,
        doc: u64,
        through: Through,
    ) -> Result<DocFacts, Error> {
        let facts = self
            .facts()?
            .document(doc)
            .filter(|d| !d.hidden)
            .ok_or_else(not_found)?;
        if self.granted_read(caller, doc, &facts, through) {
            return Ok(facts);
        }
        let seen = caller.place.as_ref().is_some_and(|p| {
            p.document == doc
                && match through {
                    Through::Number => true,
                    Through::View(v) => p.view == v,
                }
        });
        if seen && self.agent_allows(caller, AgentAct::Read(doc)) {
            Err(refused(Right::ReadStarted))
        } else {
            Err(not_found())
        }
    }

    /// The facts of the document DOC when the call may change it.
    pub(crate) fn may_change(&self, caller: &Caller, doc: u64) -> Result<DocFacts, Error> {
        let facts = self.may_read(caller, doc, Through::Number)?;
        let allowed = self.agent_allows(caller, AgentAct::Change(doc))
            && self.chain(caller).iter().all(|set| {
                set.granted.iter().any(|g| {
                    g.right == Right::Change
                        && in_projects(g, facts.project.as_deref())
                        && in_files(g, &facts)
                })
            });
        if allowed {
            Ok(facts)
        } else {
            Err(refused(Right::Change))
        }
    }

    /// The open documents of the call's project that it may read.
    pub(crate) fn readable(&self, caller: &Caller) -> Result<Vec<u64>, Error> {
        let project = place_project(caller);
        let held = self.chain(caller).iter().all(|set| {
            set.granted
                .iter()
                .any(|g| g.right == Right::ReadProject && in_projects(g, project))
        });
        let Some(project) = project.filter(|_| held) else {
            return Err(refused(Right::ReadProject));
        };
        let documents = self.facts()?.open_documents(project);
        Ok(documents
            .into_iter()
            .filter(|d| self.may_read(caller, *d, Through::Number).is_ok())
            .collect())
    }

    /// RIGHT, held by every one in the chain in the project of the call's place.
    pub(crate) fn holds(
        &self,
        caller: &Caller,
        right: Right,
        name: Option<&str>,
    ) -> Result<(), Error> {
        let project = place_project(caller);
        let held = self.chain(caller).iter().all(|set| {
            set.granted.iter().any(|g| {
                g.right == right
                    && in_projects(g, project)
                    && name.is_none_or(|n| g.names.iter().any(|x| x == n))
            })
        });
        if held { Ok(()) } else { Err(refused(right)) }
    }

    /// Reading (WRITE: false) or setting the setting KEY.
    pub(crate) fn may_setting(&self, caller: &Caller, key: &str, write: bool) -> Result<(), Error> {
        let (right, act) = if write {
            let first = key.split('.').next().unwrap_or(key);
            if mal::rights::CLOSED_SETTINGS.contains(&first) {
                return Err(err(
                    ErrorKind::Refused,
                    "No extension sets this setting, whatever it was granted.",
                ));
            }
            (Right::SettingsSet, AgentAct::SetSetting(key))
        } else {
            (Right::SettingsRead, AgentAct::ReadSetting(key))
        };
        self.holds(caller, right, Some(key))?;
        if self.agent_allows(caller, act) {
            Ok(())
        } else {
            Err(err(ErrorKind::Refused, "The agent may not do this."))
        }
    }

    /// Asking the user: the call needs a place to ask at.
    pub(crate) fn may_ask(&self, caller: &Caller) -> Result<(), Error> {
        if caller.place.is_none() {
            return Err(err(
                ErrorKind::Refused,
                "A call that nobody made from a place asks nothing.",
            ));
        }
        self.holds(caller, Right::Ask, None)?;
        if self.agent_allows(caller, AgentAct::Ask) {
            Ok(())
        } else {
            Err(err(ErrorKind::Refused, "The agent may not ask."))
        }
    }
}
