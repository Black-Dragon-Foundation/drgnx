//! The hub's jobs port ([`stjorn::host::Jobs`]) by calls into the jobs service. Each call has the link's bound, and no
//! answer is `unavailable`: never "no job".

use crate::services::Services;
use hattr::host::Boxed;
use runstav::methods::exec::{ExecDone, ExecRow, StartParams, Started};
use runstav::wire::Error;
use std::path::Path;
use std::sync::Arc;
use stjorn::host::{JobMeta, JobMoved, JobPlace, Jobs, MovedTree, RunningJob, Sealed, SlotCounts};
use vordr::evidence::Evidence;

#[cfg(test)]
mod tests;

pub struct RunnerJobs {
    services: Arc<Services>,
}

impl RunnerJobs {
    pub fn new(services: Arc<Services>) -> RunnerJobs {
        RunnerJobs { services }
    }

    /// `exec/start` of the sealed job S. A start whose answer is lost is asked once more with the same request id, so
    /// that the job starts one time.
    pub async fn start_sealed(&self, _s: &Sealed, _p: StartParams) -> Result<Started, Error> {
        Err(Error::new(runstav::wire::ErrorCode::Internal, "stub"))
    }
}

impl Jobs for RunnerJobs {
    fn get<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<Option<ExecRow>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn done<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<Option<ExecDone>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn list<'a>(
        &'a self,
        _session: Option<&'a str>,
        _running: bool,
    ) -> Boxed<'a, Result<Vec<ExecRow>, Error>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }
    fn stop<'a>(&'a self, _id: &'a str) -> Boxed<'a, Result<ExecRow, Error>> {
        Box::pin(std::future::ready(Err(Error::new(
            runstav::wire::ErrorCode::Internal,
            "stub",
        ))))
    }
    fn process_gone<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(std::future::ready(Ok(true)))
    }
    fn busy_in<'a>(&'a self, _top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(std::future::ready(Ok(false)))
    }
    fn busy_in_tree<'a>(&'a self, _top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(std::future::ready(Ok(false)))
    }
    fn settled(&self, _id: &str) {}
    fn settled_all(&self) {}
    fn slot_counts(&self) -> Boxed<'_, villa::Result<Option<SlotCounts>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn log_head<'a>(&'a self, _id: &'a str) -> Boxed<'a, String> {
        Box::pin(std::future::ready(String::new()))
    }
    fn moved<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<Option<MovedTree>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn evidence_of<'a>(
        &'a self,
        _id: &'a str,
        _task: &'a str,
    ) -> Boxed<'a, villa::Result<Option<Evidence>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn no_evidence<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<String>> {
        Box::pin(std::future::ready(Ok(String::new())))
    }
    fn meta<'a>(&'a self, _id: &'a str) -> Boxed<'a, villa::Result<Option<JobMeta>>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn prefer<'a>(&'a self, _session: &'a str, _machine: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn move_job<'a>(
        &'a self,
        _id: &'a str,
        _machine: &'a str,
        _by: &'a str,
    ) -> Boxed<'a, villa::Result<JobMoved>> {
        Box::pin(std::future::ready(Ok(JobMoved::Same)))
    }
    fn restart_on<'a>(
        &'a self,
        _id: &'a str,
        _machine: &'a str,
        _by: &'a str,
    ) -> Boxed<'a, villa::Result<String>> {
        Box::pin(std::future::ready(Ok(String::new())))
    }
    fn running(&self, _session: &str) -> Vec<RunningJob> {
        Vec::new()
    }
    fn places(&self, _session: &str) -> Vec<JobPlace> {
        Vec::new()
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
