//! What the texts that are not on disk (`hrafn::aside`) do to a query: a session's overlay and the editor's unsaved text are
//! read as they are held, never as the disk or the index has them (plan Task 13). The structural answers and the exact group
//! parse and search these texts at read time. A ranked answer has their new text only for the overlay chunks that have a
//! vector ([`crate::search::meaning`]), and its lag line names the files that it did not rank by meaning.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use hrafn::aside::{Asides, Body, Source};
use hrafn::cache::VectorCache;
use hrafn::exact::{Case, ExactAnswer, ExactError, ExactQuery};
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};

use super::{Hub, ViewOf, error, internal, project_error};
use crate::host::texts::EditorHeld;
use crate::host::{EditorTexts, Host};
use crate::search::engine_pool::{EnginePool, PoolTokens};
use crate::search::held::Asker;
use crate::search::meaning::By;
use crate::search::mem_rank::Plan;
use crate::search::mem_vectors::Owner;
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

/// The lag line's part for the changed files PATHS that a ranked answer did not rank by meaning: no vector of their new
/// text. At most 10 names.
pub(super) fn lag_line(paths: &[String]) -> String {
    let n = paths.len();
    if n == 0 {
        return String::new();
    }
    let names: Vec<&str> = paths.iter().take(10).map(String::as_str).collect();
    let more = n - names.len();
    format!(
        "; {n} changed file{} not ranked by meaning (search exact or symbols): {}{}",
        if n == 1 { "" } else { "s" },
        names.join(", "),
        if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        }
    )
}

pub(super) use crate::host::EDITOR_WAIT;

/// What ASKED says that the editor holds; none when it fails or does not end within [`EDITOR_WAIT`]. Why goes to the log
/// only: an error names its file, which the deny-list can keep out of an answer.
async fn editor_texts(
    asked: impl Future<Output = villa::Result<EditorTexts>>,
) -> Option<EditorTexts> {
    // timer: deadline — the query's own limit: a store that is held or a disk that is stuck sends no event about it
    match crate::clock::timeout(EDITOR_WAIT, asked).await {
        Ok(Ok(texts)) => Some(texts),
        Ok(Err(e)) => {
            tracing::warn!("search: the editor's unsaved text is not read: {e}");
            None
        }
        Err(stund::Elapsed) => {
            tracing::warn!("search: the editor's unsaved text did not come within {EDITOR_WAIT:?}");
            None
        }
    }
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

/// The text of each line that USAGES name: of ASIDES' text where the file has one that is not on disk, else of the file
/// in OF's view. A file that the deny list keeps out, or that cannot be read, gets none.
pub(super) async fn line_texts(
    p: &Project,
    of: &ViewOf,
    asides: Asides,
    usages: &mut [(&str, &mut w::Usage)],
) -> Result<(), Error> {
    let wanted: Vec<(String, Vec<u32>, String)> = usages
        .iter()
        .map(|(name, u)| (u.path.clone(), u.lines.clone(), (*name).to_owned()))
        .collect();
    let (root, allow) = (of.root.clone(), p.allow_under(&of.root));
    let texts = crate::clock::blocking(move |b| {
        let dir = eitri::open_path(b, &root, eitri::Kind::Dir).ok();
        // a line is kept as a window around the name, and all of them as bytes of one answer: a file of one line of
        // some MB costs no more than any other
        let mut held = 0;
        wanted
            .into_iter()
            .map(|(path, lines, name)| {
                let bytes = match asides.get(&path).map(|a| &a.body) {
                    Some(Body::Text(t)) => Some(t.to_vec()),
                    Some(_) => None,
                    None => dir
                        .as_ref()
                        .filter(|_| allow(b, &path))
                        .and_then(|d| {
                            eitri::read_regular_meta(
                                b,
                                std::os::fd::AsFd::as_fd(&d.fd),
                                Path::new(&path),
                                hrafn::files::MAX_FILE_BYTES,
                            )
                            .ok()
                        })
                        .map(|read| read.0),
                };
                bytes.map_or_else(Vec::new, |bytes| {
                    let text = String::from_utf8_lossy(&bytes);
                    let all: Vec<&str> = text.lines().collect();
                    lines
                        .iter()
                        .filter_map(|&n| all.get((n as usize).checked_sub(1)?))
                        .map(|l| {
                            if held > hrafn::exact::TEXTS_MOST {
                                return String::new();
                            }
                            let at = l.find(name.as_str()).unwrap_or(0);
                            let (text, ..) = hrafn::exact::window(l.as_bytes(), at);
                            held += text.len();
                            text
                        })
                        .collect()
                })
            })
            .collect::<Vec<Vec<String>>>()
    })
    .await
    .map_err(internal)?;
    for ((_, u), text) in usages.iter_mut().zip(texts) {
        u.text = text;
    }
    Ok(())
}

impl Hub {
    /// What the ranked part of a query of SESSION takes from ASIDES. Their texts rank only by the model of this
    /// machine's engine, and only when it is the model that ranks the query (CACHE's): the chunks that have no vector
    /// yet go to the project's step, which the query does not wait for.
    pub(super) async fn overlay_ranking(
        &self,
        host: &dyn Host,
        p: &Arc<Project>,
        of: &ViewOf,
        (asides, session): (&Asides, Option<&str>),
        engine: Option<&Arc<EnginePool>>,
        cache: Option<&VectorCache>,
    ) -> Result<Plan, Error> {
        if session.is_none() && asides.is_empty() {
            return Ok(Plan::default());
        }
        let owner = Owner {
            session: session.unwrap_or_default().to_owned(),
            worktree: of.checkout.clone(),
        };
        let engine = engine.filter(|e| cache.is_some_and(|c| c.fp_hex() == e.identity().fp.hex()));
        let set = self.parsers().current();
        let counter = engine.map(|e| PoolTokens {
            pool: e.clone(),
            gate: p.gate(),
        });
        let by = engine.zip(cache).map(|(e, cache)| By {
            fp: e.identity().fp,
            set: &set,
            counter: counter.as_ref().map(|c| c as &dyn hrafn::TokenCount),
            cache,
        });
        let fp = by.as_ref().map(|b| b.fp);
        let mut plan = self
            .meaning
            .rank(&owner, asides, by)
            .await
            .map_err(internal)?;
        let missing = std::mem::take(&mut plan.missing);
        // on battery the engine takes only questions: no step then
        if let Some(fp) = fp
            && !missing.is_empty()
            && let Some((_, bulk)) = self.engine_bulk(host).await
            && bulk.identity().fp == fp
            && let Some(step) = self.meaning.queue(p.root(), fp, missing, bulk, p.gate())
        {
            self.follow_overlays();
            let caller = format!("overlay-vectors {}", p.root().display());
            p.own_task(crate::clock::spawn(
                "search:overlay-vectors",
                crate::search::engine::as_caller(caller, step),
            ));
        }
        Ok(plan)
    }

    /// Drops the vectors of what an overlay no longer holds, at each change of the stream store: an overlay ends, or
    /// loses a path, only by one. Started with the first step.
    fn follow_overlays(&self) {
        let Some(weak) = self.host.get().cloned() else {
            return;
        };
        let Some(host) = weak.upgrade() else {
            return;
        };
        if self.following_overlays.set(()).is_err() {
            return;
        }
        let store = straumr::StoreId::from(straumr::STREAMS);
        let mut changes = host.bus().subscribe([straumr::Cursor::start(store)]);
        let me = self.this.clone();
        self.shots.spawn("search:overlay-follow", async move {
            loop {
                changes.next().await;
                let (Some(host), Some(hub)) = (weak.upgrade(), me.upgrade()) else {
                    break;
                };
                hub.drop_ended(&*host).await;
            }
        });
    }

    /// Keeps the vectors of the paths that the overlays hold now.
    async fn drop_ended(&self, host: &dyn Host) {
        for owner in self.meaning.owners() {
            match host.overlay_paths(&owner.session, &owner.worktree).await {
                Ok(paths) => {
                    let held: HashSet<String> = paths.into_iter().collect();
                    self.meaning
                        .retain(|o, path| *o != owner || held.contains(path));
                }
                Err(e) => tracing::warn!("search: the overlay of a session is not read: {e}"),
            }
        }
    }

    /// What the user's editor holds under ROOT, a checkout of P, and has not saved.
    async fn unsaved_texts(
        &self,
        host: &dyn Host,
        p: &Project,
        root: &Path,
    ) -> villa::Result<EditorTexts> {
        let ask = self.held.ask(Asker::editor(p.id(), root));
        let EditorHeld {
            texts,
            unplaced,
            unknown,
        } = host.unsaved_texts(root, ask.known()).await?;
        let texts = ask.texts(texts, || !p.is_ending())?.into_iter();
        Ok(EditorTexts {
            // the editor holds texts only: a path without one is not of it
            texts: texts
                .filter_map(|(path, body)| match body {
                    Body::Text(text) => Some((path, text)),
                    Body::Gone => None,
                })
                .collect(),
            unplaced,
            unknown,
        })
    }

    /// The texts that are not on disk for a query of SESSION (none: the user) in OF's view, made anew for each query. What
    /// cannot be known of the editor's texts goes into OF, which the answer tells: with IGNORED, also of the files that git
    /// ignores, which the query then includes.
    pub(super) async fn asides_for(
        &self,
        host: &dyn Host,
        p: &Arc<Project>,
        of: &mut ViewOf,
        session: Option<&str>,
        ignored: bool,
    ) -> Result<Asides, Error> {
        // not the view's root: that is the main checkout while the tree is seeding
        let root = &of.checkout;
        let overlay = async {
            let Some(key) = session else {
                return Ok(Vec::new());
            };
            let ask = self.held.ask(Asker::overlay(p.id(), key, root));
            let told = host.overlay_texts(key, root, ask.known()).await;
            told.and_then(|told| ask.texts(told, || !p.is_ending()))
        };
        // both at the same time: over a link that is one way there and back
        let (overlay, editor) =
            tokio::join!(overlay, editor_texts(self.unsaved_texts(host, p, root)));
        let overlay = overlay.map_err(internal)?;
        if editor.is_none() {
            of.fresh
                .lags
                .push(hrafn::Lagging::of(hrafn::LagWhy::EditorUnread));
        }
        let EditorTexts {
            texts: unsaved,
            unplaced,
            unknown,
        } = editor.unwrap_or_default();
        if !unknown.is_empty() {
            // a file that the search keeps out, by a list or by its name, is out with no word: its name is part of what
            // is kept out
            let allow = p.allow_under(root);
            let agent = hrafn::files::Caller::Agent;
            let files: Vec<String> = crate::clock::blocking(move |b| {
                unknown
                    .into_iter()
                    .filter(|(_, why)| ignored || !why.ignored)
                    .map(|(path, _)| path)
                    .filter(|path| hrafn::files::visible_name(path, true, agent) && allow(b, path))
                    .collect()
            })
            .await
            .map_err(internal)?;
            if !files.is_empty() {
                of.fresh.lags.push(hrafn::Lagging::with_files(
                    hrafn::LagWhy::TextNotKnown,
                    files,
                ));
            }
        }
        of.fresh.unplaced = u32::try_from(unplaced.len()).unwrap_or(u32::MAX);
        if overlay.is_empty() && unsaved.is_empty() {
            return Ok(Asides::default());
        }
        let caller = match session {
            Some(_) => hrafn::files::Caller::Agent,
            None => hrafn::files::Caller::User,
        };
        let (root, allow) = (root.clone(), p.allow_under(root));
        crate::clock::blocking(move |b| Asides::of(b, &root, caller, overlay, unsaved, &*allow))
            .await
            .map_err(internal)
    }

    /// What the view OF owes, closed at read time, with the texts of the asking caller in place of the index
    /// ([`Hub::asides_for`]).
    pub(super) async fn live_for(
        &self,
        host: &dyn Host,
        p: &Arc<Project>,
        of: &mut ViewOf,
        session: Option<&str>,
    ) -> Result<hrafn::live::Live, Error> {
        // an answer of definitions has no file that git ignores
        let asides = self.asides_for(host, p, of, session, false).await?;
        p.live_of_asides(of, Some(&asides))
            .await
            .map_err(project_error)
    }

    /// ANSWER, the exact group read from the index and the disk, with ASIDES put in: the hits, the moved and the newer files
    /// of an aside's path are the aside's (a structural pattern is parsed in its text now).
    pub(super) async fn overlay_exact(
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
            // the pattern and the texts are read by the grammar's worker, which this waits for
            let (set, texts) = (self.parsers().current(), asides.clone());
            let (text, eq) = (q.text.as_str().to_owned(), eq.clone());
            crate::clock::blocking(move |b| {
                hrafn::structural::Pattern::new_isolated(b, &set, lang, &text, None)
                    .map(|pattern| hrafn::exact::scan_pattern_texts(b, &pattern, &eq, &texts))
            })
            .await
            .map_err(internal)?
            .map_err(|e| bad(e.to_string()))?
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
        if hrafn::exact::cut_to(&mut answer.hits, eq.limit) {
            answer.complete = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod tests;
