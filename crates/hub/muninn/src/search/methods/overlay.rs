//! What the texts that are not on disk (`hrafn::aside`) do to a query: a session's overlay and the editor's unsaved text are
//! read as they are held, never as the disk or the index has them (plan Task 13). The structural answers and the exact group
//! parse and search these texts at read time; a ranked answer cannot (vectors lag by nature), so its lag line names the files
//! it did not rank.

use std::sync::Arc;

use hrafn::aside::{Asides, Source};
use hrafn::exact::{Case, ExactAnswer, ExactError, ExactQuery};
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};

use super::{Hub, ViewOf, error, internal, project_error};
use crate::host::Host;
use crate::search::project::Project;

/// Q's exact question in MODE, over the files that CUT allows. The wire's caller is an agent's admission: a secret-looking
/// name is never answered, `include_ignored` or not (`hrafn::files::visible_name`).
pub(super) fn exact_query(
    q: &w::QueryParams,
    mode: w::QueryMode,
    cut: &Arc<hrafn::files::PathGlobs>,
) -> ExactQuery {
    let text = q.text.as_str().to_string();
    ExactQuery {
        regex: mode == w::QueryMode::Regex,
        case: match q.case {
            None | Some(w::QueryCase::Smart) => Case::Smart,
            Some(w::QueryCase::Sensitive) => Case::Sensitive,
            Some(w::QueryCase::Insensitive) => Case::Insensitive,
        },
        word: q.word == Some(true) || mode == w::QueryMode::Name,
        multiline: mode == w::QueryMode::Regex && text.contains("\\n"),
        include_ignored: q.include_ignored == Some(true),
        caller: hrafn::files::Caller::Agent,
        paths: (!cut.is_empty()).then(|| Arc::clone(cut)),
        pattern: text,
        ..ExactQuery::default()
    }
}

/// The lag line's part for the files that a ranked answer did not rank: it ranked the disk's text of them. At most 10 names.
pub(super) fn lag_line(asides: &Asides) -> String {
    let n = asides.iter().count();
    if n == 0 {
        return String::new();
    }
    let names: Vec<&str> = asides.iter().take(10).map(|a| a.path.as_str()).collect();
    let more = n - names.len();
    format!(
        "; {n} changed file{} not ranked (the index has their old text; search exact or symbols): {}{}",
        if n == 1 { "" } else { "s" },
        names.join(", "),
        if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        }
    )
}

/// The wire's name of SOURCE.
pub(super) fn wire_source(source: Source) -> w::TextSource {
    match source {
        Source::Overlay => w::TextSource::Overlay,
        Source::Unsaved => w::TextSource::Unsaved,
    }
}

/// Where the text of PATH that LIVE parsed is from, when it is not the disk's.
pub(super) fn source_of(live: &hrafn::live::Live, path: &str) -> Option<w::TextSource> {
    live.file(path).and_then(|f| f.source).map(wire_source)
}

/// HIT with the source of its file.
pub(super) fn sourced(hit: w::SymbolHit, live: &hrafn::live::Live) -> w::SymbolHit {
    w::SymbolHit {
        source: source_of(live, &hit.path),
        ..hit
    }
}

impl Hub {
    /// The texts that are not on disk for a query of SESSION (none: the user) in OF's view, made anew for each query.
    pub(super) async fn asides_for(
        &self,
        host: &dyn Host,
        p: &Arc<Project>,
        of: &ViewOf,
        session: Option<&str>,
    ) -> Result<Asides, Error> {
        let overlay = match session {
            Some(key) => host.overlay_texts(key, &of.root).await.map_err(internal)?,
            None => Vec::new(),
        };
        let unsaved = host.unsaved_texts(&of.root).await.map_err(internal)?.texts;
        if overlay.is_empty() && unsaved.is_empty() {
            return Ok(Asides::default());
        }
        let caller = match session {
            Some(_) => hrafn::files::Caller::Agent,
            None => hrafn::files::Caller::User,
        };
        let (root, allow) = (of.root.clone(), p.allow_under(&of.root));
        crate::clock::blocking(move |b| Asides::of(b, &root, caller, overlay, unsaved, &*allow))
            .await
            .map_err(internal)
    }

    /// What the view OF owes, closed at read time, with the texts of the asking caller in place of the index.
    pub(super) async fn live_for(
        &self,
        host: &dyn Host,
        p: &Arc<Project>,
        of: &ViewOf,
        session: Option<&str>,
    ) -> Result<hrafn::live::Live, Error> {
        let asides = self.asides_for(host, p, of, session).await?;
        p.live_of_asides(of, Some(&asides))
            .await
            .map_err(project_error)
    }

    /// ANSWER, the exact group read from the index and the disk, with ASIDES put in: the hits, the moved and the newer files
    /// of an aside's path are the aside's (a structural pattern is parsed in its text now).
    pub(super) fn overlay_exact(
        &self,
        asides: &Asides,
        q: &w::QueryParams,
        mode: w::QueryMode,
        cut: &Arc<hrafn::files::PathGlobs>,
        answer: &mut ExactAnswer,
    ) -> Result<(), Error> {
        if asides.is_empty() {
            return Ok(());
        }
        let eq = exact_query(q, mode, cut);
        let bad = |e: String| error(ErrorCode::InvalidParams, e, Some("text"));
        let mut mine = if mode == w::QueryMode::Pattern {
            let lang = hrafn::Lang::parse(q.lang.as_deref().unwrap_or(""));
            let pattern = hrafn::structural::Pattern::new(
                &self.parsers().current(),
                lang,
                q.text.as_str(),
                None,
            )
            .map_err(|e| bad(e.to_string()))?;
            hrafn::exact::scan_pattern_texts(&pattern, &eq, asides)
        } else {
            hrafn::exact::scan_texts(&eq, asides).map_err(|e| match e {
                ExactError::Pattern(e) => bad(e.to_string()),
                e => internal(e),
            })?
        };
        let held = |p: &str| asides.get(p).is_some();
        answer.hits.retain(|h| !held(&h.path));
        answer.moved.retain(|p| !held(p));
        answer.newer.retain(|p| !held(p));
        answer.hits.append(&mut mine);
        answer
            .hits
            .sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        answer.hits.truncate(eq.limit);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
