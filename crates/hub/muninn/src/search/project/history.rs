//! The project's history index: opened on first use, read from the refs, and its status.

use super::*;

impl Project {
    /// The project's history index (`<state>/history/<id>.db`), opened on first use.
    pub async fn history(&self) -> Result<Arc<History>, ProjectError> {
        self.inner.history().await
    }

    /// Reads the commits the refs gained since the last read (history, Hrafn redesign §11B) under §11's rules as the
    /// checkout has them now, drops the commits gone longer than the grace, and holds the history's keys in each
    /// proved model's cache; tier 2 then embeds what is missing.
    pub async fn history_sync(&self) -> Result<SyncReport, ProjectError> {
        let h = self.inner.history().await?;
        if self.inner.config.off {
            // the open took it all out, and nothing comes in while the search is off
            return Ok(SyncReport::default());
        }
        let inner = self.inner.clone();
        let allow: Arc<hrafn::rules::Allow<'static>> =
            Arc::new(move |b: &saman::Blocking, p: &str| inner.allowed(b, p));
        let (base, user) = (self.inner.base.clone(), self.inner.config.user.clone());
        let filter = clock::blocking(move |b| Filter::read(b, &base, &user, allow))
            .await
            .map_err(io::Error::other)??;
        let report = h.sync(&filter, clock::wall_secs() as i64, None).await?;
        {
            let mut held = saman::lock(&self.inner.history_held);
            held.clear();
        }
        for c in self.inner.models().await? {
            self.inner.history_hold(&h, &c).await?;
        }
        self.inner.wake.notify_one();
        Ok(report)
    }

    /// The history index's state: its commits, the vectors it still lacks in the proved models' caches (all its keys
    /// when no model is proved), and why they wait, in the file index's words.
    pub async fn history_status(&self) -> Result<HistoryStatus, ProjectError> {
        let h = self.inner.history().await?;
        let commits = h.counts().await?.commits;
        let models = self.inner.models().await?;
        let missing = if models.is_empty() {
            h.missing_count(None, HISTORY_COUNT_CAP).await?
        } else {
            let mut n = 0;
            for c in &models {
                n += h.missing_count(Some(c), HISTORY_COUNT_CAP).await?;
            }
            n
        };
        let waiting = (missing > 0)
            .then(|| self.state().why().map(|w| w.text()))
            .flatten();
        Ok(HistoryStatus {
            commits,
            needed: 0,
            missing,
            refused: 0,
            waiting,
        })
    }
}
