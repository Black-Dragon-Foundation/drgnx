//! A jobs port for tests that need jobs and no service.

use hattr::host::Boxed;
use leidangr::runners::queue::{Machine, Moved};
use runstav::methods::exec::{ExecDone, ExecRow};
use runstav::wire::Error;
use std::path::Path;
use stjorn::host::{
    EndedPage, JobMeta, JobMoved, JobPlace, Jobs, MovedTree, RunningJob, SlotCounts,
};
use vordr::evidence::Evidence;

/// The jobs port over a runner in the test's own process: for the tests whose subject is what the hub does with a job,
/// not the way to the service ([`crate::runners_jobs`] holds that).
impl Jobs for crate::agent_core::Core {
    fn get<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecRow>>> {
        Box::pin(async move { Ok(self.exec.get(id).await) })
    }
    fn done<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecDone>>> {
        Box::pin(async move { self.exec.done(id).await })
    }
    fn live(&self) -> Boxed<'_, Result<Vec<ExecRow>, Error>> {
        Box::pin(self.exec.list(None, true))
    }
    fn ended<'a>(&'a self, after: Option<&'a str>) -> Boxed<'a, Result<EndedPage, Error>> {
        Box::pin(
            self.exec
                .ended_sessions(after, leidangr::port::calls::ENDED_PAGE),
        )
    }
    fn stop<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<ExecRow, Error>> {
        Box::pin(self.exec.stop(id))
    }
    fn process_gone<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(async move { self.exec.process_gone(id).await })
    }
    fn busy_in<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(async move { Ok(self.exec.busy_in(top).await) })
    }
    fn busy_in_tree<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(async move { Ok(self.exec.busy_in_tree(top).await) })
    }
    fn settled<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(self.exec.settled(id))
    }
    fn owed_ends(&self) -> Boxed<'_, villa::Result<Vec<ExecDone>>> {
        Box::pin(self.exec.owed_ends())
    }
    fn slot_counts(&self) -> Boxed<'_, villa::Result<Option<SlotCounts>>> {
        Box::pin(async move {
            let counts = self.exec.slot_counts().await;
            Ok(counts.map(|(total, free)| SlotCounts { total, free }))
        })
    }
    fn log_head<'a>(&'a self, id: &'a str) -> Boxed<'a, String> {
        Box::pin(async move {
            self.exec
                .log_bytes_async(id, 0, 4096)
                .await
                .text
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join(" / ")
        })
    }
    fn moved<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<MovedTree>>> {
        Box::pin(async move {
            let moved = self.exec.moved(id).await;
            Ok(moved.map(|(files, facts)| MovedTree { files, facts }))
        })
    }
    fn evidence_of<'a>(
        &'a self,
        id: &'a str,
        task: &'a str,
    ) -> Boxed<'a, villa::Result<Option<Evidence>>> {
        Box::pin(leidangr::exec::ends::of_job(&self.exec, id, task))
    }
    fn no_evidence<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<String>> {
        Box::pin(async move {
            Ok(leidangr::exec::ends::no_evidence(&self.exec, id)
                .await?
                .to_string())
        })
    }
    fn meta<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<JobMeta>>> {
        Box::pin(async move {
            Ok(self.exec.meta(id).await?.map(|m| JobMeta {
                cwd: m.cwd,
                argv: m.argv,
                kind: m.kind,
                image: m.image,
            }))
        })
    }
    fn prefer<'a>(&'a self, session: &'a str, machine: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(self.exec.prefer(session, Machine::parse(Some(machine))))
    }
    fn move_job<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<JobMoved>> {
        Box::pin(async move {
            Ok(
                match self
                    .exec
                    .move_job(id, Machine::parse(Some(machine)), by)
                    .await?
                {
                    Moved::Requeued => JobMoved::Requeued,
                    Moved::Same => JobMoved::Same,
                    Moved::Running(on) => JobMoved::Running(on),
                },
            )
        })
    }
    fn restart_on<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<String>> {
        Box::pin(self.exec.restart_on(id, Machine::parse(Some(machine)), by))
    }
    fn running(&self, session: &str) -> Vec<RunningJob> {
        self.exec
            .live()
            .jobs(session)
            .into_iter()
            .map(|(id, label, started)| RunningJob { id, label, started })
            .collect()
    }
    fn has_jobs(&self, session: &str) -> bool {
        !self.exec.live().places(session).is_empty()
    }
    fn places(&self, session: &str) -> Vec<JobPlace> {
        let places = self.exec.live().places(session);
        places
            .into_iter()
            .map(|(id, at)| JobPlace { id, at })
            .collect()
    }
    fn wake_text(&self, d: &ExecDone) -> String {
        leidangr::exec::ends::wake_text(d)
    }
    fn moved_line(&self, files: &[String]) -> String {
        leidangr::exec::moved_line(files)
    }
    fn env_stamp(&self) -> Boxed<'_, String> {
        Box::pin(leidangr::exec::env_stamp_ready())
    }
    fn platform(&self) -> String {
        leidangr::exec::local_platform()
    }
}
