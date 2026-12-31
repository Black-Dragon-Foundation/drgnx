//! `settings/list` and `settings/unset`: every setting with what each level says of it, and taking one out of a file.

use std::path::{Path, PathBuf};

use runstav::methods::settings::{Cannot, Choice, FileProblem, Listed, ListedLayer};
use skipan::{Level, Reach, Source};

use super::{Settings, scope};
use crate::{disk, load, trust};

/// The level's word on the wire.
fn word(level: Level) -> &'static str {
    match level {
        Level::BuiltIn => "default",
        other => other.name(),
    }
}

/// Why a repository's file may not set KEY, when it may not.
fn repository_refuses(key: &str) -> Option<String> {
    if let Some((_, trust::Trust::Deny, why)) = trust::CLASSES.iter().find(|(k, ..)| *k == key) {
        return Some(format!(
            "A repository's file may not set it ({why}); set it for this project in your own file."
        ));
    }
    match disk::role_of(key) {
        Some(disk::Role::Parent) => Some(
            "A repository's file may only lower what a job keeps; this limit is yours to set."
                .to_owned(),
        ),
        Some(disk::Role::Share) => Some("A share comes only from your own files.".to_owned()),
        Some(disk::Role::Lowering) | None => None,
    }
}

/// The levels that cannot take KEY of the reach REACH, each with why.
fn cannot(key: &str, reach: Reach) -> Vec<Cannot> {
    let why = |level: &str, why: String| Cannot {
        level: level.to_owned(),
        why,
    };
    if reach == Reach::App {
        let one = "It has one value for all projects.".to_owned();
        return vec![why("project", one.clone()), why("project-local", one)];
    }
    repository_refuses(key)
        .map(|r| why("project", r))
        .into_iter()
        .collect()
}

impl Settings {
    /// Every setting that has facts, by key, with what each level says for FOLDER's project (none: the user's levels
    /// only), and the settings files of those levels that cannot be read. Blocking.
    pub fn list(
        &self,
        b: &saman::Blocking,
        folder: Option<&Path>,
    ) -> villa::Result<(Vec<Listed>, Vec<FileProblem>)> {
        let id = folder.map(|f| self.folder_id(b, f)).transpose()?;
        let scope = scope(id.as_deref());
        let snap = self.stack.snapshot();
        let mut out = Vec::new();
        for key in snap.keys() {
            let Some(facts) = self.stack.facts(key) else {
                continue;
            };
            let layers = snap
                .levels_in(key, &scope)?
                .into_iter()
                .map(|(value, from)| {
                    let (file, line) = match from.source {
                        Source::File { path, line } => {
                            (Some(path.display().to_string()), Some(line))
                        }
                        _ => (None, None),
                    };
                    ListedLayer {
                        level: word(from.level).to_owned(),
                        value,
                        file,
                        line,
                    }
                })
                .collect();
            let kind = format!("{:?}", facts.kind).to_lowercase();
            out.push(Listed {
                key: key.to_owned(),
                title: facts.title.clone(),
                group: facts.group.clone(),
                words: facts.words.clone(),
                unit: facts.unit.clone(),
                choices: facts
                    .choices
                    .iter()
                    .map(|(value, words)| Choice {
                        value: value.clone(),
                        words: words.clone(),
                    })
                    .collect(),
                reach: facts.reach.name().to_owned(),
                kind,
                doc: facts.doc.clone(),
                min: facts.min,
                max: facts.max,
                value: snap.value_in(key, &scope)?,
                layers,
                cannot: cannot(key, facts.reach),
            });
        }
        let problems = snap
            .unread_files(&scope)
            .into_iter()
            .map(|(level, file, why)| FileProblem {
                level: word(level).to_owned(),
                file,
                why,
            })
            .collect();
        Ok((out, problems))
    }

    /// Take KEY out of the file of LEVEL (`user`, `machine`, `project` or `project-local`; the last two for FOLDER's
    /// project), and give the file. A key that is not there writes nothing and gives the same answer. Blocking.
    pub fn unset_level(
        &self,
        b: &saman::Blocking,
        key: &str,
        level: &str,
        folder: Option<&Path>,
    ) -> villa::Result<PathBuf> {
        if !self.stack.is_defined(key) {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        }
        let need_folder = || {
            folder
                .ok_or_else(|| villa::Error::invalid(format!("The {level} level needs --project.")))
        };
        let dir = || {
            self.store
                .get()
                .map(|(d, _)| d.clone())
                .ok_or_else(|| villa::Error::refused("The hub has no config folder."))
        };
        match level {
            "user" => {
                self.stack.unset(b, key, Level::User)?;
                Ok(dir()?.join(load::FILE))
            }
            "machine" => {
                self.stack.unset(b, key, Level::Machine)?;
                Ok(dir()?.join(load::MACHINE_FILE))
            }
            "project-local" => {
                let id = self.serve_folder(b, need_folder()?)?.id;
                self.stack.unset_scoped(b, key, Level::ProjectLocal, &id)?;
                self.local_file(&id)
                    .ok_or_else(|| villa::Error::refused("The hub has no config folder."))
            }
            "project" => {
                let folder = need_folder()?;
                if let Some(why) = repository_refuses(key) {
                    return Err(villa::Error::refused(format!("{key}: {why}")));
                }
                let id = self.serve_folder(b, folder)?.id;
                let worktree = saman::lock(&self.served)
                    .get(&id)
                    .map(|s| s.worktree.clone())
                    .ok_or_else(|| villa::Error::refused("The project is not served."))?;
                self.stack.unset_scoped(b, key, Level::Project, &id)?;
                Ok(worktree.join(load::PROJECT_FILE))
            }
            other => Err(villa::Error::invalid(format!(
                "The level is user, machine, project or project-local, not `{other}`."
            ))),
        }
    }
}
