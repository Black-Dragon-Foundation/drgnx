//! What the settings say of one project to the search: `search.base`, `search.rules` and `search.off`
//! (docs/develop/standards/settings.md, "A repository's file").
//!
//! The values in effect count, whoever set them: a client, or the files of the user and of the repository. A file of the
//! project that does not say one of them so that it can be read is an error for that project, never a fallback: the fallback
//! could show what the user keeps out.

use super::{Error, ErrorCode, Host, error, internal};
use crate::search::project::project_id;
use crate::search::reads;
use hattr::reads::Reads;
use hrafn::Config;
use hrafn::rules::{Allow, Layer, RuleSet, Rules, Verdict};
use std::path::{Path, PathBuf};

/// The settings of one project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OfProject {
    /// The checkout that `search.base` names, when it does.
    pub base: Option<PathBuf>,
    /// The user layer of the rules, and whether the search is off. The layer of `.drgnx/search.toml` in the base checkout is
    /// not here: tier 1 reads it at every listing.
    pub config: Config,
}

impl OfProject {
    /// The main checkout of the project that ROOT is in, and what the settings say of it now.
    pub async fn at(host: &dyn Host, root: &Path) -> Result<(PathBuf, OfProject), Error> {
        let (found, names) = tokio::join!(project_id(host, root), host.settings_of(root));
        let (main, _) = found.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("not a project folder: {e}"),
                Some("root"),
            )
        })?;
        let names = names.map_err(unread)?;
        let said = OfProject::read(&*host.reads(), &names, &main).await?;
        Ok((main, said))
    }

    /// What FROM has now for the project with NAMES ([`crate::host::Host::settings_of`]), whose main checkout is MAIN.
    pub async fn read(from: &dyn Reads, names: &[String], main: &Path) -> Result<OfProject, Error> {
        let (base, of_repository) = reads::BASE.strict_from(from, names).map_err(unread)?;
        let config = config_of(from, names)?;
        let base = match base.map(PathBuf::from) {
            Some(base) if of_repository => Some(inside(main, base).await?),
            base => base,
        };
        Ok(OfProject { base, config })
    }
}

/// `search.rules` and `search.off` of the project with NAMES.
pub(super) fn config_of(from: &dyn Reads, names: &[String]) -> Result<Config, Error> {
    Ok(Config {
        user: reads::RULES.strict_for(from, names).map_err(unread)?,
        off: reads::OFF.strict_for(from, names).map_err(unread)?,
    })
}

fn unread(e: villa::Error) -> Error {
    internal(format!("search: {e}"))
}

/// The real path of BASE, which the repository's file names from the project's root MAIN. The file was refused when its path
/// left the project then; a link can have moved since.
async fn inside(main: &Path, base: PathBuf) -> Result<PathBuf, Error> {
    let main = main.to_path_buf();
    crate::clock::blocking(move |b| hattr::inside(b, &main, &base))
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            internal(
                "search: `search.base` in the repository's settings file names a path outside the project: a link in it \
                 leads out",
            )
        })
}

/// The names under the folder of a checkout that its rules keep out of a list of files, whether it is indexed or not: what
/// the repository's `.drgnx/search.toml` and the settings say, without the built-in list.
pub(super) struct NamesOut {
    rules: Rules,
    /// The folder in the checkout, with a `/` at its end; empty for the checkout itself.
    under: String,
}

impl NamesOut {
    pub fn new(repository: &RuleSet, user: &RuleSet, under: &Path) -> NamesOut {
        let mut under = under.to_string_lossy().into_owned();
        if !under.is_empty() {
            under.push('/');
        }
        NamesOut {
            rules: Rules::new(&RuleSet::default(), repository, user, &[]),
            under,
        }
    }

    /// Whether NAME is out.
    pub fn has(&self, b: &saman::Blocking, name: &str) -> bool {
        // the caller holds the names to the deny-list
        let any: &Allow<'_> = &|_, _| true;
        let path = format!("{}{name}", self.under);
        let d = self.rules.decide(b, &path, any);
        // the built-in layer is empty here: what it says is of the names themselves, which the lister has judged
        d.verdict == Verdict::Ignored && d.layer != Layer::Builtin
    }
}
