//! What a search did not read and says so (`QueryAnswer::left_out`): an empty answer is not proof that a word is not
//! there when the rules, git or a dot in a name keep files out of the search.
//!
//! It asks the hub nothing: a question costs no round more over a link.

use std::path::Path;

use hrafn::files::{Looked, PathGlobs};
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};

use super::{Hub, ViewOf};
use crate::search::project::Project;

/// The globs of a question (`include` and `exclude`): at most 20 each, 1 to 200 characters, no NUL.
pub(super) fn path_globs(
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> Result<PathGlobs, Error> {
    for (name, list) in [("include", include), ("exclude", exclude)] {
        let list = list.unwrap_or_default();
        if list.len() > 20
            || list
                .iter()
                .any(|g| g.trim().is_empty() || g.chars().count() > 200 || g.contains('\0'))
        {
            return Err(super::error(
                ErrorCode::InvalidParams,
                "at most 20 globs of 1 to 200 characters",
                Some(name),
            ));
        }
    }
    Ok(PathGlobs::new(
        include.unwrap_or_default(),
        exclude.unwrap_or_default(),
    ))
}

/// The files that `include` writes out, with no wildcard and no trailing `/`, that no hit of OUT is of.
fn named_without_a_hit(q: &w::QueryParams, out: &w::QueryAnswer) -> Vec<String> {
    let hit_below = |name: &str| {
        out.hits
            .iter()
            .map(|h| h.path.as_str())
            .chain(out.exact.iter().map(|e| e.path.as_str()))
            .any(|p| {
                p.strip_prefix(name)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    };
    q.include
        .iter()
        .flatten()
        .flat_map(|s| hrafn::files::globs_of(s))
        .filter(|g| !g.ends_with('/') && !g.contains(['*', '?', '[', '{']))
        .filter(|g| !hit_below(g))
        .collect()
}

/// The alternatives of INCLUDE that match no file of OF's view of P, nor one of MORE (the paths of texts that are not on
/// disk), and whether those are all of them. A name and the folder of that name are one alternative. With FOUND (the
/// answer has something) and one alternative nothing is read: what was found is of it.
pub(super) async fn unmatched<'a>(
    p: &Project,
    of: &ViewOf,
    include: Option<&[String]>,
    more: impl Iterator<Item = &'a str>,
    found: bool,
) -> Result<(Vec<String>, bool), hrafn::StoreError> {
    let mut all: Vec<(String, Vec<String>)> = Vec::new();
    for glob in include
        .into_iter()
        .flatten()
        .flat_map(|s| hrafn::files::globs_of(s))
    {
        let name = glob.trim_end_matches('/').to_owned();
        match all.iter_mut().find(|(n, _)| *n == name) {
            Some((_, forms)) => forms.push(glob),
            None => all.push((name, vec![glob])),
        }
    }
    if all.is_empty() || (found && all.len() == 1) {
        return Ok((Vec::new(), false));
    }
    let each: Vec<PathGlobs> = all
        .iter()
        .map(|(_, forms)| PathGlobs::new(forms, &[]))
        .collect();
    let mut kept = hrafn::held::kept(p.store(), of.view, each.clone()).await?;
    for path in more {
        for (kept, globs) in kept.iter_mut().zip(&each) {
            *kept = *kept || globs.allows(path);
        }
    }
    let asked = all.len();
    let missing: Vec<String> = all
        .into_iter()
        .zip(kept)
        .filter(|(_, kept)| !kept)
        .map(|((name, _), _)| name)
        .collect();
    let none = missing.len() == asked;
    Ok((missing, none))
}

/// What a question about names says of its path (INCLUDE, the argument KEY): the alternatives that match no file, or an
/// error when none matches and nothing was FOUND, for an empty list would read as "not used, not defined".
pub(super) async fn of_names(
    p: &Project,
    of: &ViewOf,
    (include, key): (&[String], &str),
    live: &hrafn::live::Live,
    found: bool,
) -> Result<Vec<String>, Error> {
    let held = live.files.iter().map(|f| f.path.as_str());
    let (missing, none) = unmatched(p, of, Some(include), held, found)
        .await
        .map_err(super::internal)?;
    match none {
        true if !found => Err(super::error(
            ErrorCode::InvalidParams,
            format!(
                "no file of the index matches `{}`: nothing was searched (`why` on a path names the rule that leaves \
                 a file out)",
                include.join(", ")
            ),
            Some(key),
        )),
        true => Ok(Vec::new()),
        false => Ok(missing),
    }
}

impl Hub {
    /// Puts into OUT, the answer to Q over OF's view of P, what was not searched: only when it found nothing, or for a
    /// file that Q's `include` names. TOUCHED: a sandboxed job wrote in Q's root, so no plain git runs there. A look
    /// that fails says nothing: the answer itself is right.
    pub(super) async fn say_left_out(
        &self,
        (p, of, touched): (&Project, &ViewOf, bool),
        q: &w::QueryParams,
        (asides, narrow): (&hrafn::aside::Asides, &std::sync::Arc<PathGlobs>),
        out: &mut w::QueryAnswer,
    ) {
        let nothing = out.hits.is_empty() && out.exact.is_empty();
        // with `include_ignored` files outside the index are searched too: nothing is claimed of them
        if q.include_ignored != Some(true) {
            let texts = asides.iter().map(|a| a.path.as_str());
            match unmatched(p, of, q.include.as_deref(), texts, !nothing).await {
                Ok((_, true)) if nothing => out.left_out = vec![w::LeftOut::NoFile],
                Ok((missing, false)) => out.unmatched = missing,
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("search: whether a file matches the path is not known: {e}")
                }
            }
        }
        let named = named_without_a_hit(q, out);
        if !nothing && named.is_empty() {
            return;
        }
        let config = p.config().clone();
        let (root, allow) = (of.root.clone(), p.allow_under(&of.root));
        let (paths, include_ignored) = (narrow.clone(), q.include_ignored == Some(true));
        let touched = touched && of.worktree.is_some();
        let looked = crate::clock::blocking(move |b| {
            let door = hrafn::door::door(hrafn::DoorKind::for_tree(touched));
            let ignored_dir = |b: &saman::Blocking, name: &str| {
                !touched && hrafn::is_ignored_dir(b, &root, Path::new(name))
            };
            let asked = Looked {
                paths: &paths,
                named: &named,
                nothing,
                include_ignored,
                ignored_dir: &ignored_dir,
            };
            hrafn::files::left_out(b, &root, door.as_git(), &config, &*allow, &asked)
                .map_err(|e| e.to_string())
        })
        .await;
        match looked {
            Ok(Ok(left)) => {
                out.left_out.extend(
                    [
                        (left.rules, w::LeftOut::Rules),
                        (left.ignored, w::LeftOut::Ignored),
                    ]
                    .into_iter()
                    .filter_map(|(is, kind)| is.then_some(kind)),
                );
            }
            Ok(Err(e)) => tracing::warn!("search: what was left out is not known: {e}"),
            Err(e) => tracing::warn!("search: what was left out is not known: {e}"),
        }
    }
}
