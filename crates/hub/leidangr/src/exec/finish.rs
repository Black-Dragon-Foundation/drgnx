use super::queued::{exit_of, status_of};
use super::*;
use crate::runners::job::Phase;

/// A plain job a hub before this one ran here: the job store's restore says whether its process was adopted.
struct Candidate {
    id: String,
    pid: Option<i32>,
    start_time: Option<u64>,
    /// It takes room here (a server takes none).
    timeboxed: bool,
    own: forseti::Priority,
}

/// The answer to the user's stop of job ID, one the queue made itself (an artifact's build), from what the job store
/// said of the stop (STOPPED). It has no folder, so the row is the made one.
pub(super) fn queue_stop_answer(id: &str, stopped: villa::Result<Phase>) -> Result<ExecRow, Error> {
    match stopped {
        Ok(_) => Ok(stopped_row(id)),
        Err(e) => Err(error(ErrorCode::InvalidParams, e.message().to_string())),
    }
}

/// Job ID is in [`Inner::watching`] while a watch of it lives (from its start to the end of its record), dropped with it
/// whatever way the watch returns.
struct Watching {
    inner: Arc<Inner>,
    id: String,
}

impl Watching {
    fn new(inner: &Arc<Inner>, id: &str) -> Watching {
        saman::lock(&inner.watching).insert(id.to_string());
        Watching {
            inner: inner.clone(),
            id: id.to_string(),
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        saman::lock(&self.inner.watching).remove(&self.id);
        self.inner.watch_ended.notify_waiters();
    }
}

impl Inner {
    /// Returns once no watch of job ID lives (at once when none does). The watch's own end tells it: no clock.
    #[cfg(test)]
    pub(super) async fn watch_returned(&self, id: &str) {
        loop {
            let ended = self.watch_ended.notified();
            tokio::pin!(ended);
            // told of an end from here on, then the look: an end between the look and the wait is not lost
            ended.as_mut().enable();
            if !saman::lock(&self.watching).contains(id) {
                return;
            }
            ended.await;
        }
    }

    /// The graph entity of a job that starts (best effort: a store that is not ready loses the record, not the job).
    pub(super) async fn record_start(&self, m: &Meta) -> Option<String> {
        let w = self.hooks.work.as_ref()?;
        let new = norn::write::exec::ExecNew {
            project: None,
            starter: m.session.clone(),
            argv: m.argv.clone(),
            cwd: m.cwd.clone(),
            kind: m.kind.clone(),
            // 0: no time box
            timebox_s: m.timebox_s.unwrap_or(0) as i64,
            started: m.started,
        };
        match w.started(new).await {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!("job {}: not recorded: {e}", m.id);
                None
            }
        }
    }

    /// What STOP, the progress guard's, leaves in job ID's folder before its process group goes: the report and the log's
    /// last line, then the reason.
    async fn write_stuck(&self, id: &str, stop: pguard::Stop) {
        let slice = self.guard_slice_dir(id).await;
        let dir = self.dir(id);
        annall::done(
            crate::clock::blocking(move |b| {
                let log = dir.join("log");
                if let Err(e) = pguard::stuck_report(b, &dir, &stop, slice.as_deref(), &log) {
                    tracing::warn!("the stuck report: {e}");
                }
                use std::io::Write;
                if let Ok(mut f) = eitri::fs::append(b, &log, false) {
                    annall::done(writeln!(f, "{}", pguard::log_line(&stop)), "writeln");
                }
                let why = format!("infra: {}", pguard::verdict_text(&stop));
                annall::done(
                    eitri::fs::write(b, dir.join("why"), why),
                    "the why of an infra stop",
                );
            })
            .await,
            "crate::clock::blocking",
        );
    }

    /// Wait for the job to end (or its time box, or its relay), then record the end.  CHILD is the process this hub
    /// started; none: a job re-attached after a restart, watched by its process id.  RELAY is a networked job's: when its
    /// channel ends first (or a graceful hub stop asks), the job ends `infra: proxy`.  GUARD: the progress guard's
    /// limits, when the job has it ([`guard_of`]); a stop ends the job `infra: stuck (<rule>)`.
    pub(super) async fn watch(
        self: Arc<Self>,
        id: &str,
        child: Option<draugr::Child>,
        relay: Option<Net>,
        keyed: Option<Keyed>,
        guard: Option<GuardLimits>,
    ) {
        let _watching = Watching::new(&self, id);
        let mut relay = relay;
        let mut acks = Vec::new();
        let meta = match self.meta(id).await {
            Ok(Some(meta)) => meta,
            Ok(None) => return,
            Err(e) => {
                tracing::error!("job {id}: not watched, the next start of the hub watches it: {e}");
                return;
            }
        };
        let dir = self.dir(id);
        // a job without a time box has no timer arm: it ends only by itself or by a stop
        let time_up = async {
            match meta.time_left() {
                Some(left) => crate::clock::sleep(left).await,
                None => std::future::pending().await,
            }
        };
        let stuck = async {
            match guard {
                Some(l) => self.guard(id, l).await,
                None => std::future::pending().await,
            }
        };
        match child {
            Some(mut c) => {
                let relay_end = async {
                    match relay.as_mut() {
                        Some(r) => r.ended().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    _ = c.wait() => {}
                    stop = stuck => {
                        self.write_stuck(id, stop).await;
                        crate::clock::real(async {
                            draugr::kill_group(c.id(), Duration::from_secs(2), &draugr::RealSignaller).await;
                            annall::done(c.wait().await, "mod");
                        })
                        .await;
                    }
                    end = relay_end => {
                        let r = relay.take().expect("the relay arm fired");
                        // the sidecar's stderr is read before it is stopped; the job container goes before the sidecar
                        let stderr = r.net.stderr();
                        let code = r.net.end().await;
                        let reason = match end {
                            RelayEnd::Channel(e) => net::end_reason(&e, code, &stderr),
                            RelayEnd::Stop(why, ack) => {
                                acks.push(ack);
                                why.to_string()
                            }
                        };
                        write_infra(&dir, &reason).await;
                        crate::clock::real(async {
                            draugr::kill_group(c.id(), Duration::from_secs(2), &draugr::RealSignaller).await;
                            annall::done(c.wait().await, "mod");
                        })
                        .await;
                    }
                    () = time_up => {
                        write_why(&dir, "timed-out", "the why of a time box").await;
                        // the kill ends by itself, within its grace: an advance past the time box waits for it
                        crate::clock::real(async {
                            draugr::kill_group(c.id(), Duration::from_secs(2), &draugr::RealSignaller).await;
                            annall::done(c.wait().await, "mod");
                        })
                        .await;
                    }
                }
            }
            None => {
                let gone = async {
                    if let (Some(p), Some(t)) = (meta.pid, meta.start_time) {
                        wait_gone(p, t).await;
                    }
                };
                let over = tokio::select! {
                    () = gone => false,
                    stop = stuck => {
                        self.write_stuck(id, stop).await;
                        true
                    }
                    () = time_up => {
                        write_why(&dir, "timed-out", "the why of a time box").await;
                        true
                    }
                };
                if over && let Some(p) = meta.pid {
                    crate::clock::real(draugr::kill_group(
                        p,
                        Duration::from_secs(2),
                        &draugr::RealSignaller,
                    ))
                    .await;
                }
            }
        }
        if let Some(r) = relay {
            r.net.end().await;
        }
        // the log is whole before the result reads it; the key socket goes with the job
        if let Some(k) = keyed {
            let mut pump = k.pump;
            match crate::clock::real_timeout(DRAIN, &mut pump).await {
                Ok(_) => {}
                // we stopped waiting for the pump to drain: it is aborted
                Err(stund::Elapsed) => pump.abort(),
            }
            if let Some(socket) = k.socket {
                socket.end_async().await;
            }
        }
        saman::lock(&self.nets).remove(id);
        self.finish(id).await;
        for ack in acks {
            annall::done(ack.send(()), "ack send");
        }
    }

    /// Write the job's result once: status from `why` and the exit file, the summary from the log; record it in the
    /// store; tell the subscribers.
    pub(super) async fn finish(&self, id: &str) {
        self.finish_at(id, None).await;
    }

    /// [`Inner::finish`] of a job that ended at AT, before this hub started (none: it ended now), so the time that it ran
    /// is its own and not the hub's absence too.
    async fn finish_at(&self, id: &str, at: Option<f64>) {
        self.finish_or_keep(id, at).await;
        self.finish_kept().await;
    }

    /// Records the end of each job that met a failed read of the store, in a task of its own.
    pub(super) fn finish_left(self: &Arc<Self>) {
        if saman::lock(&self.unfinished).is_empty() {
            return;
        }
        let me = self.clone();
        self.tasks.spawn("exec:finish-left", async move {
            me.finish_kept().await;
        });
    }

    async fn finish_kept(&self) {
        let kept = saman::lock(&self.unfinished).clone();
        for (id, end) in kept {
            self.finish_or_keep(&id, Some(end.ended)).await;
        }
    }

    /// Records the end of job ID. A store that cannot be read loses no end: the job is kept in `unfinished`, and the next
    /// end of a job or the next question about a tree tries again.
    async fn finish_or_keep(&self, id: &str, at: Option<f64>) {
        let ended = at.unwrap_or_else(now);
        match self.record_end(id, at).await {
            Ok(()) => {
                saman::lock(&self.unfinished).remove(id);
            }
            Err(e) => {
                tracing::error!("job {id}: its end is not recorded yet, it is tried again: {e}");
                let why = e.message().to_string();
                saman::lock(&self.unfinished).insert(id.to_string(), Unfinished { ended, why });
                saman::lock(&self.finishing).remove(id);
            }
        }
    }

    /// The record of job ID's end, once: a second call, also one beside the first, changes nothing.
    async fn record_end(&self, id: &str, at: Option<f64>) -> villa::Result<()> {
        if self.end(id).await?.is_some() || !saman::lock(&self.finishing).insert(id.to_string()) {
            return Ok(());
        }
        // a job that never started here (no meta: an artifact job whose build could not start) still leaves the
        // queue, so the jobs that need it end naming it instead of waiting on it
        let Some(meta) = self.meta(id).await? else {
            annall::done(self.queue.release(id).await, "release");
            return Ok(());
        };
        let dir = self.dir(id);
        // whether it ran in place on this machine's own tree, as the job store says (a job it never held ran here); one
        // that ran through this machine's runner ran on a copy of its inputs, as on any runner
        let here = self.queue.job(id).await?.is_none_or(|j| {
            j.phase
                .site()
                .is_none_or(|s| matches!(s, crate::runners::job::Site::Local))
        });
        let stubs = dir.join(STUBS);
        annall::done(
            crate::clock::blocking(move |b| crate::sandbox::remove_made(b, &stubs)).await,
            "the job's stubs",
        );
        // the job's slice goes with it (what is left in it, and the limit set on it)
        #[cfg(target_os = "linux")]
        if self.hooks.systemd && here {
            let slice = unit::job_slice_name(id);
            annall::done(
                crate::clock::blocking(move |b| jord::linux::slices::forget(b, &slice)).await,
                "crate::clock::blocking",
            );
        }
        // a job here ran on its tree as it was while it ran (a runner's ran on the inputs frozen at its submit): when
        // the tree's key moved since the submit, its facts go, so it is no one's evidence and never reused
        if here && let Some(f) = self.facts(id).await? {
            let cwd = PathBuf::from(&meta.cwd);
            let key = f.tree_key.clone();
            let before: Option<Snap> = crate::disk::read(dir.join(SNAP))
                .await
                .ok()
                .and_then(|t| serde_json::from_slice(&t).ok());
            // the files that changed: what a user adds to .gitignore when a run writes them
            let moved = crate::clock::blocking(move |b| {
                let (top, now, snap) = tree_key_at(b, &cwd)?;
                (now != key).then(|| before.map(|s| s.moved(b, &snap, &top)).unwrap_or_default())
            })
            .await
            .ok()
            .flatten();
            if let Some(files) = moved {
                tracing::info!(
                    "job {id}: its tree moved while it ran ({}): no facts kept",
                    some_paths(&files)
                );
                annall::done(
                    eitri::fs::rename_async(dir.join(FACTS), dir.join(FACTS_MOVED)).await,
                    "eitri::fs::rename",
                );
                annall::done(
                    eitri::fs::write_async(dir.join(MOVED), files.join("\n")).await,
                    "eitri::fs::write",
                );
            }
        }
        // A process that ran here ends its job now, as its folder says it ended (the exit its wrapper wrote, the reason
        // the hub wrote before it killed it): the job store's end, which the status, the exit and the summary below read.
        // A job the store ended already (a runner's verdict, a stop while it queued, a wait that ran out) keeps that end.
        if (self.queue.job(id).await?).is_some_and(|j| j.phase.ended().is_none()) {
            let folder = dir.clone();
            let exit = crate::clock::blocking(move |b| unit::read_exit(b, &folder))
                .await
                .ok()
                .flatten();
            let why = eitri::fs::read_to_string_async(dir.join("why")).await.ok();
            let verdict = match (why.as_deref(), exit) {
                (Some("stopped"), _) => forseti::Verdict::Cancelled,
                (Some("timed-out"), _) => forseti::Verdict::Timeout,
                (Some(w), _) if w.starts_with("infra:") => forseti::Verdict::Infra(
                    w.strip_prefix("infra:").unwrap_or("").trim().to_string(),
                ),
                (_, Some(0)) => forseti::Verdict::Pass,
                (_, Some(_)) => forseti::Verdict::Red,
                _ => forseti::Verdict::Infra(LOST.into()),
            };
            let wall_s = (at.unwrap_or_else(now) - meta.started).max(0.0);
            // a red here failed its one step: its exit and the last lines of its log (a time out or an infra end is
            // filled from its verdict by the store)
            let log = if verdict == forseti::Verdict::Red {
                eitri::fs::read_to_string_async(dir.join("log"))
                    .await
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let failure = (verdict == forseti::Verdict::Red).then(|| {
                let lines: Vec<String> = log.lines().map(String::from).collect();
                crate::runners::job::Failure::Step {
                    step: 1,
                    steps: 1,
                    exit,
                    signal: None,
                    tail: crate::runners::job::tail_of(&lines),
                }
            });
            let ended = queue::Exited {
                exit,
                failure,
                ..queue::Exited::new(verdict, wall_s)
            };
            annall::done(
                self.queue.ended(id, ended, now() as u64).await.map(|_| ()),
                "ended",
            );
        }
        let Some(stored) = self.queue.job(id).await? else {
            annall::done(self.queue.release(id).await, "release");
            return Ok(());
        };
        let Some(store_end) = stored.phase.ended() else {
            // the store holds it still (its end could not be taken): its slot goes, which ends or stops it, and the
            // next finish records it
            saman::lock(&self.finishing).remove(id);
            annall::done(self.queue.release(id).await, "release");
            return Ok(());
        };
        let status = status_of(store_end);
        let exit = exit_of(&stored);
        let log_path = dir.join("log");
        let text = saman::blocking::FS
            .run("leidangr-log-tail", move |b| tail_of(b, &log_path))
            .await
            .unwrap_or_default();
        // the connections that follow its log get what is left, and the end
        let log_len = tokio::fs::metadata(dir.join("log"))
            .await
            .map_or(0, |m| m.len());
        saman::lock(&self.log_watches).remove(id);
        let (q, job, log) = (self.queue.clone(), id.to_owned(), dir.join("log"));
        annall::done(
            crate::clock::blocking(move |b| q.feed().ended(b, &job, &log, log_len, status)).await,
            "the log's followers",
        );
        let mut summary = summary::summarise(
            CheckKind::from_name(&meta.kind),
            exit,
            &text,
            &dir.join("log").display().to_string(),
        );
        // rows that ran over several attempts: the split first
        if let Ok(line) = eitri::fs::read_to_string_async(dir.join(SPLIT)).await {
            summary.lines.insert(0, line);
        }
        if let Some(files) = self.moved_async(id).await {
            summary.lines.push(moved_line(&files));
        }
        // what a runner returned, and where it went
        if let Ok(text) = eitri::fs::read_to_string_async(dir.join(RETURNED)).await {
            summary.lines.extend(text.lines().map(String::from));
        }
        // a shared runner's output reaches the summary, and so the starter's wake, labelled untrusted
        if let Ok(runner) = eitri::fs::read_to_string_async(dir.join(SHARED)).await {
            summary
                .lines
                .insert(0, crate::runners::returned::shared_label(runner.trim()));
        }
        let log_path = dir.join("log");
        let mut rows = saman::blocking::FS
            .run("leidangr-log-rows", move |b| rows_of(b, &log_path))
            .await
            .unwrap_or_default();
        let word = word_of(status);
        vordr::rows::close(&mut rows, word, exit);
        // the summary names the failed rows (a build row too), the job's own row left out
        let failed: Vec<String> = vordr::rows::failing(&rows)
            .filter(|n| *n != vordr::rows::JOB_ROW)
            .take(50)
            .map(String::from)
            .collect();
        if !failed.is_empty() {
            summary.failing = failed;
        }
        let end = End {
            status,
            exit,
            ended: at.unwrap_or_else(now),
            summary,
            rows,
        };
        // kept before the record below, which says that the end is recorded: a hub that ends between them tells it too
        if self.hooks.work.is_some() && meta.entity.is_some() {
            annall::done(
                self.queue.keep_work_end(id, now() as u64).await,
                "the end kept for the work graph",
            );
        }
        // what the job layer read of its log: an output beside the log, and the sign that the end is recorded
        let recorded = Recorded {
            ended: end.ended,
            summary: end.summary.clone(),
            rows: end.rows.clone(),
        };
        let tmp = dir.join("summary.tmp");
        let written =
            eitri::fs::write_async(&tmp, serde_json::to_vec(&recorded).unwrap_or_default())
                .await
                .map(|()| tmp);
        let written = match written {
            Ok(tmp) => eitri::fs::rename_async(&tmp, dir.join(RECORDED)).await,
            Err(e) => Err(e),
        };
        if let Err(e) = written {
            tracing::warn!("job {id}: summary not written: {e}");
        }
        if let (Some(w), Some(entity)) = (self.hooks.work.as_ref(), meta.entity.clone()) {
            // an answer now says that the work graph takes ends again: the ones it did not answer follow
            if self.tell_work_end(w.as_ref(), id, entity, &end).await {
                self.tell_left_work_ends().await;
            }
        }
        self.queue.set_guard_line(id, None);
        // the progress guard stopped it: its report is kept in the reports folder and one notice says so
        if status == ExecStatus::Infra
            && let Ok(why) = eitri::fs::read_to_string_async(dir.join("why")).await
            && why.starts_with("infra: stuck")
        {
            let body = eitri::fs::read_to_string_async(dir.join("stuck.txt"))
                .await
                .unwrap_or_default();
            let reports = self.root.with_file_name("reports");
            let (job, reason, ended) = (id.to_string(), why.trim().to_string(), end.ended as u64);
            let written = saman::blocking::FS
                .run("leidangr-stuck-report", move |b| {
                    crate::runners::waits::write_report(b, &reports, ended, &job, &reason, &body)
                })
                .await
                .and_then(|r| r);
            match written {
                Ok((path, _)) => self.queue.guard_stop(id, why.trim(), &path),
                Err(e) => tracing::warn!("job {id}: the stuck report is not kept: {e}"),
            }
        }
        let done = ExecDone {
            id: id.to_string(),
            session: meta.session,
            status,
            exit,
            summary: end.summary,
        };
        // the job's last step goes before its end
        self.look_progress(id, true).await;
        if let Some(ed) = &self.hooks.events {
            ed.broadcast("exec-done", json!(done));
        }
        annall::done(self.queue.release(id).await, "release");
        annall::done(self.events.send(JobEvent::Done(done)), "events send");
        Ok(())
    }

    /// Tells the work graph W that job ID, its record ENTITY, ended as END says; false when no answer came, and the end
    /// stays kept.
    async fn tell_work_end(&self, w: &dyn Work, id: &str, entity: String, end: &End) -> bool {
        let said = norn::write::exec::ExecEnd {
            status: word_of(end.status).into(),
            exit: end.exit,
            ended: end.ended,
            summary: serde_json::to_value(&end.summary).ok(),
        };
        match w.ended(entity, said).await {
            // an answer that the graph will not take it is final; any other error is no answer
            Err(e)
                if matches!(
                    e.kind(),
                    villa::Kind::NotFound | villa::Kind::Refused | villa::Kind::Invalid
                ) =>
            {
                tracing::warn!("job {id}: end not recorded: {e}");
            }
            Err(e) => {
                tracing::warn!("job {id}: its end is told again later: {e}");
                return false;
            }
            Ok(()) => {}
        }
        annall::done(self.queue.work_end_told(id).await, "the end told");
        true
    }

    /// Tells the work graph each end that it has not answered for, until one gets no answer. It takes an end that it has
    /// already without a second wake.
    pub(super) async fn tell_left_work_ends(&self) {
        let Some(w) = self.hooks.work.clone() else {
            return;
        };
        for id in self.queue.work_ends().await.unwrap_or_default() {
            let (meta, end) = match (self.meta(&id).await, self.end(&id).await) {
                (Ok(meta), Ok(end)) => (meta, end),
                (Err(e), _) | (_, Err(e)) => {
                    tracing::warn!("job {id}: its end is told again later: {e}");
                    return;
                }
            };
            let Some(entity) = meta.and_then(|m| m.entity) else {
                // the job's record is gone: there is nothing left to tell
                annall::done(self.queue.work_end_told(&id).await, "the end told");
                continue;
            };
            // no record of its end yet: [`Inner::finish`] writes it and tells it
            let Some(end) = end else {
                continue;
            };
            if !self.tell_work_end(w.as_ref(), &id, entity, &end).await {
                return;
            }
        }
    }

    /// The process group of job ID's unit here goes (the store's stop of it, `Outcome::Kill` of the queue): the one
    /// place that kills a job's process. A process that is not the job's (its pid is another start) is left alone, and so
    /// is a job with no process (it ends at its launch).
    pub(super) async fn kill_unit(&self, id: &str) {
        let meta = match self.meta(id).await {
            Ok(Some(meta)) => meta,
            Ok(None) => return,
            Err(e) => {
                tracing::error!("job {id}: its process was not ended: {e}");
                return;
            }
        };
        if let (Some(p), Some(t)) = (meta.pid, meta.start_time)
            && unit::same_process_async(p, t).await
        {
            draugr::kill_group(p, Duration::from_secs(2), &draugr::RealSignaller).await;
        }
    }

    pub(super) async fn stop(self: Arc<Self>, id: &str) -> Result<ExecRow, Error> {
        if self.meta(id).await.map_err(owner_error)?.is_none() {
            // a job the queue made itself (an artifact's build) has no folder until it starts: queued, it ends
            // cancelled, and the stages that wait on it end at the next tick, naming it
            let stopped = self.queue.stop(id, "you", now() as u64).await;
            return queue_stop_answer(id, stopped);
        }
        if self.end(id).await.map_err(owner_error)?.is_none() {
            // subscribed before the first look, so an end after it is an event this receiver holds
            let mut events = self.events.subscribe();
            // the stop is the job store's (kept, so it survives a restart)
            let phase = self.queue.stop(id, "you", now() as u64).await.ok();
            match &phase {
                // still waiting in the queue: it never starts
                Some(Phase::Ended(_)) => {
                    self.finish(id).await;
                    return self
                        .row(id)
                        .await
                        .map_err(owner_error)?
                        .ok_or_else(|| no_job(id));
                }
                // on a runner: cancelled there; its end comes back through the link (or at once when it can't be
                // told)
                Some(p) if !p.here() => {
                    self.pump();
                    annall::done(
                        crate::clock::timeout(STOP_WAIT, async {
                            while matches!(self.end(id).await, Ok(None)) {
                                if let Err(tokio::sync::broadcast::error::RecvError::Closed) =
                                    events.recv().await
                                {
                                    break;
                                }
                            }
                        })
                        .await,
                        "crate::clock::timeout",
                    );
                    return self
                        .row(id)
                        .await
                        .map_err(owner_error)?
                        .ok_or_else(|| no_job(id));
                }
                // here: the store's stop is a kill effect, which the queue gives the job layer ([`Inner::kill_unit`])
                _ => {}
            }
            // the watcher records the end, then says so: wait for that, at most 5 s on the hub's clock
            let ended = crate::clock::timeout(STOP_WAIT, async {
                while matches!(self.end(id).await, Ok(None)) {
                    if let Err(tokio::sync::broadcast::error::RecvError::Closed) =
                        events.recv().await
                    {
                        break;
                    }
                }
            });
            // test-hooks: the virtual clock stands still while the sequencer serves this step, so real time bounds
            // the wait too, and a wait that runs out fails the request, naming the job
            #[cfg(feature = "test-hooks")]
            if crate::clock::is_virtual() {
                match crate::clock::real_timeout(STOP_WAIT, ended).await {
                    Ok(_) => {}
                    Err(stund::Elapsed) => {
                        tracing::error!(
                            "job {id}: its end did not come within {STOP_WAIT:?} of real time of the stop"
                        );
                        return Err(error(
                            ErrorCode::Internal,
                            format!(
                                "job {id}: its end did not come within {} s of real time of the stop (the hub's clock \
                                 stands still while a request is served)",
                                STOP_WAIT.as_secs()
                            ),
                        ));
                    }
                }
                return self
                    .row(id)
                    .await
                    .map_err(owner_error)?
                    .ok_or_else(|| no_job(id));
            }
            annall::done(ended.await, "mod");
        }
        self.row(id)
            .await
            .map_err(owner_error)?
            .ok_or_else(|| no_job(id))
    }

    /// The jobs the store ended whose end no folder records: the queue's state was built again, and an end its old state
    /// gave out (to the job layer's ends of the batch that panicked) may not have been carried out. Blocking (it reads
    /// the job folders). It reads the job store as its last acknowledged batch left it ([`Queue::read_jobs_acked`]: it
    /// acts outside on what it reads): no ask, so it never waits for the owner, which holds every ask until its restore
    /// has run.
    pub(super) fn unrecorded_ends(&self, b: &saman::Blocking) -> Vec<String> {
        // only the ended jobs with a folder and no record of their end are read whole
        self.queue
            .read_jobs_acked_where(|id, ended| {
                ended && eitri::fs::is_dir(b, self.dir(id)) && !self.end_recorded(b, id)
            })
            .into_iter()
            .filter(|j| Self::meta_from(j).is_some() && self.end_from(b, j).is_none())
            .map(|j| j.id.clone())
            .collect()
    }

    /// [`Inner::unrecorded_ends`] on a blocking thread, which the stop of the tasks waits for.
    pub(super) async fn unrecorded_ends_off(self: &Arc<Self>) -> villa::Result<Vec<String>> {
        let (me, held) = (self.clone(), self.reads.subscribe());
        crate::clock::blocking(move |b| {
            let ids = me.unrecorded_ends(b);
            drop(me);
            drop(held);
            ids
        })
        .await
    }

    /// Records the end of every job the store ended whose folder has no record: the one place that settles what a hub
    /// that stopped between the store's end and [`Inner::finish`] left. Returns how many it recorded; a second call, with
    /// nothing left, returns 0.
    pub(super) async fn finish_unrecorded(self: &Arc<Self>) -> usize {
        let mut recorded = 0;
        let ids = self.unrecorded_ends_off().await.unwrap_or_else(|e| {
            tracing::warn!("exec: the ended jobs' folders were not read: {e}");
            vec![]
        });
        for id in ids {
            self.finish(&id).await;
            if matches!(self.end(&id).await, Ok(Some(_))) {
                recorded += 1;
            }
        }
        recorded
    }

    /// Watch every job a hub before this one left without a record of its end (its folder has no summary), as the job
    /// store says where each is and what its process is (`Job.proc`): one queued or on a runner is the store's restart's
    /// (below); one that runs here is adopted while its process lives (the store's restart ends it when not, and its end
    /// comes back); one the store ended has its end recorded now.
    pub(super) fn reattach(self: &Arc<Self>, b2: &saman::Blocking) {
        // the plain jobs that ran here: the job store's restore says which it adopted
        let mut candidates: Vec<Candidate> = vec![];
        // the wrappers whose command never ran, by the process that leads each one's unit
        let mut never_ran: Vec<i32> = vec![];
        // the jobs that ended with the last hub, or while none ran: this start only records their end
        let mut ending: HashSet<String> = HashSet::new();
        // before the queue's restore the owner answers no ask: the store is read as acknowledged (it acts on what it reads)
        // an ended job whose end is recorded has nothing left to do here, so its record is not read
        let jobs: std::collections::HashMap<String, Arc<crate::runners::job::Job>> = self
            .queue
            .read_jobs_acked_where(|id, ended| !(ended && self.end_recorded(b2, id)))
            .into_iter()
            .map(|j| (j.id.clone(), j))
            .collect();
        for e in eitri::fs::read_dir(b2, &self.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            let id = e.file_name().to_string_lossy().to_string();
            let job = jobs.get(&id).cloned();
            if let Some(j) = &job
                && let Some(m) = Self::meta_from(j)
                && self.end_from(b2, j).is_none()
            {
                if job
                    .as_ref()
                    .is_some_and(|j| j.phase.ended().is_none() && !j.phase.here())
                {
                    continue;
                }
                // a start here whose process the store does not hold (the last hub stopped between the launch and its
                // record): its command never ran, for its wrapper was never told to go ([`unit::go`]). The wrapper ends
                // by itself; one whose unit (looked up by its fixed name) still lives is ended before the store's
                // restart, so no second unit of the job meets the first
                if m.pid.is_none()
                    && matches!(
                        j.phase,
                        crate::runners::job::Phase::Starting {
                            site: crate::runners::job::Site::Local,
                            ..
                        }
                    )
                    && let Some((pid, _)) = self.scope_leader(b2, &id)
                {
                    never_ran.push(pid);
                }
                // a networked job lost its relay with the last hub: it is ended, not adopted (B3), and the sweep below
                // takes its sidecar
                if m.relay.is_some() {
                    ending.insert(id.clone());
                    let me = self.clone();
                    self.tasks.spawn("exec:end-relayed", async move {
                        if let (Some(podman), Ok(name)) =
                            (me.hooks.podman.clone(), container::name_of(&id))
                        {
                            let shell = me.hooks.shell_env.clone();
                            annall::done(
                                crate::clock::blocking(move |b| {
                                    jord::linux::podman::run_limited(
                                        b,
                                        &podman,
                                        &["rm", "-f", "-t", "0", &name],
                                        &container::podman_env(&shell),
                                        Duration::from_secs(30),
                                    )
                                })
                                .await,
                                "crate::clock::blocking",
                            );
                        }
                        write_infra(&me.dir(&id), net::HUB_RESTARTED).await;
                        me.finish(&id).await;
                    });
                    continue;
                }
                // a keyed job's key socket and log went with the last hub: it is ended, not adopted
                if m.keyed {
                    let me = self.clone();
                    // read here, on this blocking thread: the task below only signals
                    let same = m.pid.filter(|&p| {
                        m.start_time.is_some() && m.start_time == draugr::start_time(b2, p).ok()
                    });
                    self.tasks.spawn("exec:end-keyed", async move {
                        if let Some(p) = same {
                            crate::clock::real(draugr::kill_group(
                                p,
                                Duration::from_secs(2),
                                &draugr::RealSignaller,
                            ))
                            .await;
                        }
                        let dir = me.dir(&id);
                        annall::done(
                            eitri::fs::write_async(dir.join("why"), KEYED_RESTART).await,
                            "eitri::fs::write",
                        );
                        me.finish(&id).await;
                    });
                    continue;
                }
                // the store ended it but its end was not recorded here
                if job.as_ref().is_some_and(|j| j.phase.ended().is_some()) {
                    let me = self.clone();
                    self.tasks.spawn("exec:end-recorded", async move {
                        me.finish(&id).await;
                    });
                    continue;
                }
                // whether its process lives is the job store's restart's to say (the kernel, at the restore below): one
                // it adopts is watched again, one it does not ends there with its reason, and its end comes back
                let own = job.map_or(forseti::Priority::P1, |j| j.own);
                candidates.push(Candidate {
                    id,
                    pid: m.pid,
                    start_time: m.start_time,
                    timeboxed: m.timebox_s.is_some(),
                    own,
                });
            }
        }
        let me = self.clone();
        self.tasks.spawn("exec:queue-restore", async move {
            for pid in never_ran {
                crate::clock::real(draugr::kill_group(
                    pid,
                    Duration::from_secs(2),
                    &draugr::RealSignaller,
                ))
                .await;
            }
            let adopted = me.clone().restore().await;
            for c in candidates {
                if !adopted.contains(&c.id) {
                    tracing::info!(
                        job = c.id,
                        pid = ?c.pid,
                        "exec: a job that ran here has no process now: the job store's restart ended it"
                    );
                    continue;
                }
                // it ended by itself while no hub ran: its own exit file is its result, and nothing of it is left to
                // watch (its time box may be over since, which would name the wrong end)
                if let (Some(pid), Some(t)) = (c.pid, c.start_time)
                    && !unit::runs_async(pid, t).await
                {
                    tracing::info!(job = c.id, "exec: a job ended while no jobs service ran: its exit file says how");
                    ending.insert(c.id.clone());
                    let me = me.clone();
                    me.clone().tasks.spawn("exec:end-left", async move {
                        let exit = me.dir(&c.id).join("exit");
                        let at = crate::clock::blocking(move |b| {
                            let m = eitri::fs::metadata(b, &exit).ok()?.modified().ok()?;
                            Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64())
                        })
                        .await
                        .ok()
                        .flatten();
                        me.finish_at(&c.id, at).await;
                    });
                    continue;
                }
                tracing::info!(job = c.id, pid = ?c.pid, "exec: a job adopted: its process is watched again");
                me.watch_adopted(c).await;
            }
            me.restored.send_replace(true);
            me.sweep_leftovers(ending);
            me.finish_unrecorded().await;
            me.tell_left_work_ends().await;
        });
    }

    /// An adopted job of the last hub, C: its group is the job store's again, it takes its room here again (a server
    /// takes none), and its process is watched until its end.
    async fn watch_adopted(self: &Arc<Self>, c: Candidate) {
        let me = self.clone();
        let (id, pid, timeboxed, own) = (c.id.clone(), c.pid, c.timeboxed, c.own);
        annall::done(
            crate::clock::blocking(move |b| {
                if let Some(p) = pid {
                    draugr::groups::register(b, p, draugr::groups::Owner::JobStore);
                }
                if timeboxed {
                    me.queue.adopt(b, &id, own, now() as u64);
                }
            })
            .await,
            "crate::clock::blocking",
        );
        // guarded as under the hub that started it: the limits are those of its start request
        let guard = self
            .queue
            .job(&c.id)
            .await
            .ok()
            .flatten()
            .and_then(|j| guard_of(&j.pending.clone()?.into_spec(j.place.clone())));
        let me = self.clone();
        self.tasks.spawn("exec:watch", async move {
            crate::clock::real_long(me.watch(&c.id, None, None, None, guard)).await;
            if let Some(p) = c.pid {
                draugr::groups::forget(p);
            }
        });
    }

    /// A podman client that died with the last hub leaves its container (and a networked job its sidecar): those of this
    /// hub's label that are no live attempt's here are removed, and the relay images of an older binary. The job store
    /// says what is live, asked when the containers are listed, so a job that starts beside the sweep is known: it is in
    /// the store before its container is made. The jobs in ENDING ended with the last hub: what they left goes.
    fn sweep_leftovers(self: &Arc<Self>, ending: HashSet<String>) {
        let queue = self.queue.clone();
        let Some(podman) = self.hooks.podman.clone() else {
            return;
        };
        let shell = self.hooks.shell_env.clone();
        let px_dir = self.hooks.px_dir.clone();
        // a task of the hub's own: a blocking step whose handle is dropped at once is cancelled when it has not begun, so
        // the sweep would run on some starts and not on others
        self.tasks.spawn("exec:leftovers", async move {
            annall::done(
                crate::clock::blocking(move |b| {
                    let live = || {
                        // a job that ended runs nothing here
                        let jobs = queue.read_jobs_acked_where(|_, ended| !ended).into_iter();
                        jobs.filter(|j| j.phase.here() && !ending.contains(&j.id))
                            .map(|j| (j.id.clone(), j.attempt))
                            .collect()
                    };
                    let current = px_dir.and_then(|d| net::px_image_ref(b, &d));
                    container::remove_leftovers(
                        b,
                        &shell,
                        &podman,
                        &container::owner_tag(b),
                        &live,
                        current.as_deref(),
                    )
                })
                .await,
                "crate::clock::blocking",
            );
        });
    }
}

/// The word for how a job ended, as its rows and its record in the work graph say it.
fn word_of(status: ExecStatus) -> &'static str {
    match status {
        ExecStatus::Done => "done",
        ExecStatus::Stopped => "stopped",
        ExecStatus::TimedOut => "timed-out",
        ExecStatus::Infra => "infra",
        _ => "lost",
    }
}
