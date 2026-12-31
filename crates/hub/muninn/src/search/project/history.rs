//! The project's history index: opened on first use, read from the refs, and its status.

use super::*;
use hrafn::work::Needs;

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
        let allow: Arc<hrafn::rules::Allow<'static>> = {
            let sieve = norn::deny::Sieve::default();
            Arc::new(move |b: &saman::Blocking, p: &str| inner.allowed(b, p, &sieve))
        };
        let (base, user) = (self.inner.base.clone(), self.inner.config.user.clone());
        let filter = clock::blocking(move |b| Filter::read(b, &base, &user, allow))
            .await
            .map_err(io::Error::other)??;
        let report = h.sync(&filter, clock::wall_secs() as i64, None).await?;
        if report.read > 0 {
            self.inner
                .history_new
                .store(true, std::sync::atomic::Ordering::Release);
        }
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

    /// What [`Project::set_history_vectors`] was told last.
    pub fn history_vectors(&self) -> bool {
        self.inner
            .history_vectors
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the messages get vectors (`search.history-vectors`); on until it is told otherwise. Off: the vectors that
    /// exist stay and still rank.
    pub fn set_history_vectors(&self, on: bool) {
        let was = self
            .inner
            .history_vectors
            .swap(on, std::sync::atomic::Ordering::Relaxed);
        if was != on {
            self.inner.wake.notify_one();
        }
    }

    /// [`Project::history_status`] of a project that has a history; none for one that nobody asked about commits.
    pub async fn history_status_if_any(&self) -> Result<Option<HistoryStatus>, ProjectError> {
        let path = super::super::history::history_path(&self.inner.state_dir, &self.inner.id);
        if self.inner.history_opened().is_none() && !eitri::fs::present_async(&path).await {
            return Ok(None);
        }
        self.history_status().await.map(Some)
    }

    /// The history index's state: its commits, the messages that want a vector and lack one in the proved models' caches
    /// (all of them when no model is proved), those a source refused, and why they wait, in the file index's words.
    pub async fn history_status(&self) -> Result<HistoryStatus, ProjectError> {
        let h = self.inner.history().await?;
        let commits = h.commit_count().await?;
        let models = self.inner.models().await?;
        let (mut needed, mut missing, mut refused) = (0, 0, 0);
        if models.is_empty() {
            needed = h.messages().await?;
            missing = needed;
        }
        for c in &models {
            let count = h.count(c).await?;
            needed += count.needed;
            missing += count.missing;
            refused += count.refused;
        }
        let on = self.inner.history_vectors();
        let waiting = (on && missing > 0)
            .then(|| self.state().why().map(|w| w.text()))
            .flatten();
        Ok(HistoryStatus {
            on,
            commits,
            needed,
            missing,
            refused,
            waiting,
        })
    }
}
