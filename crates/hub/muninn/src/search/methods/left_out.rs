//! What a search did not read and says so (`QueryAnswer::left_out`): an empty answer is not proof that a word is not
//! there when the rules, git or a dot in a name keep files out of the search.
//!
//! It asks the hub nothing: a question costs no round more over a link.

use std::path::Path;

use hrafn::files::{Looked, PathGlobs};
use runstav::methods::search as w;

use super::{Hub, ViewOf};
use crate::search::project::Project;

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
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|g| !g.is_empty() && !g.ends_with('/') && !g.contains(['*', '?', '[', '{']))
        .filter(|g| !hit_below(g))
        .map(str::to_owned)
        .collect()
}

impl Hub {
    /// Puts into OUT, the answer to Q over OF's view of P, what was not searched: only when it found nothing, or for a
    /// file that Q's `include` names. TOUCHED: a sandboxed job wrote in Q's root, so no plain git runs there. A look
    /// that fails says nothing: the answer itself is right.
    pub(super) async fn say_left_out(
        &self,
        (p, of, touched): (&Project, &ViewOf, bool),
        q: &w::QueryParams,
        narrow: &std::sync::Arc<PathGlobs>,
        out: &mut w::QueryAnswer,
    ) {
        let nothing = out.hits.is_empty() && out.exact.is_empty();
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
                out.left_out = [
                    (left.rules, w::LeftOut::Rules),
                    (left.ignored, w::LeftOut::Ignored),
                ]
                .into_iter()
                .filter_map(|(is, kind)| is.then_some(kind))
                .collect();
            }
            Ok(Err(e)) => tracing::warn!("search: what was left out is not known: {e}"),
            Err(e) => tracing::warn!("search: what was left out is not known: {e}"),
        }
    }
}
