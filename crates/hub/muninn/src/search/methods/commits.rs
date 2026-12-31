//! The commit history's two methods (`search/commits`, `search/commit`) and what they read. A child of [`super`] so it
//! reads the hub's state as the other methods do.

use super::{Hub, check_rel, error, internal, project_error};
use crate::host::Host;
use crate::search::DocEmbedder;
use crate::search::project::Project;
use crate::search::reads::logged;
use hrafn::VectorCache;
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};
use std::path::Path;
use std::sync::Arc;

pub(super) fn wire_hunk(h: crate::search::history::HunkHit) -> w::CommitHunk {
    w::CommitHunk {
        path: h.path,
        line_start: h.line_start,
        line_end: h.line_end,
        text: short_lines(&h.text),
    }
}

/// TEXT with each line cut as a search hit's line is: a changed line of some MB is not sent whole.
fn short_lines(text: &str) -> String {
    let lines = text.split_inclusive('\n').map(|line| {
        let (body, end) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let (shown, _, cut) = hrafn::exact::window(body.as_bytes(), 0);
        let mark = if cut { "\u{2026}" } else { "" };
        format!("{shown}{mark}{end}")
    });
    lines.collect()
}

impl Hub {
    /// ROOT's project with its history read up to the refs as they are now (§11B): what `search/commits` and
    /// `search/commit` answer from.
    async fn history_of(
        &self,
        host: &dyn Host,
        root: &Path,
    ) -> Result<(Arc<Project>, Arc<crate::search::history::History>), Error> {
        let p = self.project(host, root).await?;
        p.history_sync().await.map_err(project_error)?;
        let h = p.history().await.map_err(project_error)?;
        Ok((p, h))
    }

    /// A query vector for history's vector route, from the first model that answers (the local engine, a server, the
    /// built-in model when it is on), with its cache; none: the keyword and path routes answer alone.
    async fn history_qvec(
        &self,
        host: &dyn Host,
        p: &Project,
        text: &str,
    ) -> Option<(Arc<VectorCache>, Vec<f32>)> {
        if let Some((_, e)) = self.engine(host).await
            && let Ok(v) = e.embed_query(text, None).await
        {
            return Some((p.cache(&e.identity()).await.ok()?, v));
        }
        for s in self.servers(host).await {
            if let Some(id) = self.probed(&s).await
                && let Ok(v) = s.embed_query(text, None).await
            {
                return Some((p.cache(&id).await.ok()?, v));
            }
        }
        if logged(Self::builtin_on(host).map_err(|e| e.message))?
            && let Some(b) = self.builtin().await
            && let Some(id) = DocEmbedder::identity(b.as_ref())
            && let Ok(v) = b.embed_query(text, None).await
        {
            return Some((p.cache(&id).await.ok()?, v));
        }
        None
    }

    /// `search/commits`.
    pub(super) async fn commits(
        &self,
        host: &dyn Host,
        a: w::CommitsParams,
    ) -> Result<w::CommitsAnswer, Error> {
        if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
            return Err(error(ErrorCode::InvalidParams, "1 to 100", Some("k")));
        }
        if let Some(path) = &a.path {
            check_rel(path, "path")?;
        }
        let exact = a.exact == Some(true);
        if exact && a.symbol.is_none() {
            return Err(error(
                ErrorCode::InvalidParams,
                "exact needs a symbol",
                Some("exact"),
            ));
        }
        let root = Path::new(a.root.as_str());
        let (p, h) = self.history_of(host, root).await?;
        let unread = |e: villa::Error| internal(format!("search: {e}"));
        let mut only: Option<std::collections::HashSet<String>> = match &a.git_ref {
            Some(r) => Some(h.reachable_from(r).await.map_err(unread)?),
            None => None,
        };
        let (mut path, mut symbol) = (a.path.clone(), a.symbol.clone());
        if exact {
            // git's line history of the definition, in the file named or the one it last was in
            let name = symbol.take().unwrap_or_default();
            let file = match path.take() {
                Some(f) => Some(f),
                None => h.symbol_file(&name).await.map_err(unread)?,
            };
            let shas: std::collections::HashSet<String> = match file {
                Some(f) => h
                    .exact_symbol(&name, &f)
                    .await
                    .map_err(unread)?
                    .into_iter()
                    .collect(),
                None => Default::default(),
            };
            only = Some(match only {
                Some(o) => o.intersection(&shas).cloned().collect(),
                None => shas,
            });
        }
        let q = crate::search::history::CommitsQuery {
            query: a.query.clone().filter(|q| !q.trim().is_empty()),
            path,
            symbol,
            author: a.author.clone(),
            since: a.since,
            until: a.until,
            only,
            k: a.k.unwrap_or(10) as usize,
        };
        let qvec = match &q.query {
            Some(text) => self.history_qvec(host, &p, text).await,
            None => None,
        };
        let hits = h
            .commits(&q, qvec.as_ref().map(|(c, v)| (c.as_ref(), v.as_slice())))
            .await
            .map_err(|e| internal(format!("search: {e}")))?;
        let mut links = host
            .commit_links(hits.iter().map(|c| c.sha.clone()).collect())
            .await;
        let st = p.history_status().await.map_err(project_error)?;
        // `path` is one file here: one that no commit touched (a folder, a glob, a wrong name) is said, never "no commits"
        if let Some(path) = a
            .path
            .as_ref()
            .filter(|_| hits.is_empty() && st.commits > 0)
        {
            let alone = crate::search::history::CommitsQuery {
                query: None,
                path: Some(path.clone()),
                symbol: None,
                author: None,
                since: None,
                until: None,
                only: None,
                k: 1,
            };
            let touched = h
                .commits(&alone, None)
                .await
                .map_err(|e| internal(format!("search: {e}")))?;
            if touched.is_empty() {
                return Err(error(
                    ErrorCode::InvalidParams,
                    format!(
                        "no commit of the history touched `{path}`: `path` is one file here, not a folder or a glob"
                    ),
                    Some("path"),
                ));
            }
        }
        Ok(w::CommitsAnswer {
            commits: hits
                .into_iter()
                .map(|c| {
                    let l = links.remove(&c.sha).unwrap_or_default();
                    w::CommitHitWire {
                        sha: c.sha,
                        subject: c.subject,
                        time: c.time,
                        author: c.author,
                        score: c.score,
                        routes: c.routes.into_iter().map(str::to_owned).collect(),
                        hunk: c.hunk.map(wire_hunk),
                        change: c.change,
                        path: c.path,
                        task: l.task,
                        plan: l.plan,
                        session: l.session,
                    }
                })
                .collect(),
            history: w::HistoryState {
                commits: st.commits,
                missing: st.missing,
                waiting: st.waiting,
            },
            notice: None,
        })
    }

    /// `search/commit`.
    pub(super) async fn commit(
        &self,
        host: &dyn Host,
        a: w::CommitParams,
    ) -> Result<w::CommitAnswer, Error> {
        let (_, h) = self.history_of(host, Path::new(a.root.as_str())).await?;
        let Some(c) = h
            .commit(&a.sha, a.query.as_deref())
            .await
            .map_err(|e| internal(format!("search: {e}")))?
        else {
            return Err(error(
                ErrorCode::InvalidParams,
                format!(
                    "the history has no commit {}: give a sha (or a prefix of four or more characters that names one commit) of a branch or tag",
                    a.sha
                ),
                Some("sha"),
            ));
        };
        Ok(w::CommitAnswer {
            sha: c.sha,
            subject: c.subject,
            body: c.body,
            author: c.author,
            time: c.time,
            merge: c.merge,
            cut: c.cut,
            files: c
                .files
                .into_iter()
                .map(|f| w::CommitFile {
                    path: f.path,
                    old_path: f.old_path,
                    status: f.status,
                    treat: f.treat.as_str().to_owned(),
                })
                .collect(),
            hunks: c.hunks.into_iter().map(wire_hunk).collect(),
            notice: None,
        })
    }
}

#[cfg(test)]
mod cut_tests {
    //! test-pattern: table

    use super::short_lines;

    #[test]
    fn a_changed_line_of_some_mb_is_sent_cut() {
        let text = format!("+{}\n-short\n", "x".repeat(1 << 20));
        let shown = short_lines(&text);
        assert!(shown.len() < 500, "{}", shown.len());
        assert!(shown.ends_with("\u{2026}\n-short\n"), "{shown}");
    }
}
