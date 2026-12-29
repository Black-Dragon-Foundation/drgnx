//! The hub's jobs port ([`stjorn::host::Jobs`]) by calls into the jobs service. Each call has the link's bound, and no
//! answer is `unavailable`: never "no job".

use crate::live_jobs::Told;
use crate::services::Services;
use hattr::host::Boxed;
use leidangr::port::{self, calls};
use runstav::methods::exec::{ExecDone, ExecRow, StartParams, Started};
use runstav::service::{LinkCaller, Service};
use runstav::wire::{Error, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::path::Path;
use std::sync::Arc;
use stjorn::host::{
    EndedPage, JobMeta, JobMoved, JobPlace, Jobs, MovedTree, RunningJob, Sealed, SlotCounts,
};
use tokio::sync::broadcast::{self, error::RecvError};
use vordr::evidence::Evidence;

/// Why a call into the service that is not there was not answered, in the words a person reads.
const AWAY: &str = "the jobs service is away";

/// What a task or a person is told of a call that failed: no answer is named, not taken for an answer.
fn failed(e: Error) -> villa::Error {
    if e.code == ErrorCode::Unavailable {
        villa::Error::unavailable(format!("{AWAY}: {}", e.message))
    } else {
        port::villa_of(e)
    }
}

/// The answer was lost on its way: the service may have done what was asked.
fn outcome_unknown(e: &Error) -> bool {
    e.code == ErrorCode::Unavailable && e.data.as_ref().is_some_and(|d| d["sent"] == true)
}

pub struct RunnerJobs {
    services: Arc<Services>,
}

impl RunnerJobs {
    pub fn new(services: Arc<Services>) -> RunnerJobs {
        RunnerJobs { services }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl Serialize,
        caller: Option<LinkCaller>,
    ) -> Result<T, Error> {
        let bad = |e: serde_json::Error| Error::new(ErrorCode::Internal, format!("{method}: {e}"));
        let params = serde_json::to_value(params).map_err(bad)?;
        let answer = self
            .services
            .call(Service::Runners, method, params, caller)
            .await?;
        serde_json::from_value(answer.result).map_err(bad)
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl Serialize,
    ) -> villa::Result<T> {
        self.send(method, params, None).await.map_err(failed)
    }

    /// `exec/start` of the sealed job S. A start whose answer is lost is asked once more with the same request id, so
    /// that the job starts one time.
    pub async fn start_sealed(&self, s: &Sealed, mut p: StartParams) -> Result<Started, Error> {
        // a runner elsewhere would not run it in this sandbox
        p.local_only = Some(true);
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
        let ask = calls::SealedStart {
            req: id.iter().map(|b| format!("{b:02x}")).collect(),
            label: s.label.clone(),
            tree: s.tree.clone(),
            params: p,
        };
        let user = crate::runner::user();
        let caller = LinkCaller {
            class: user.class,
            sid: user.sid,
            job: user.job,
            conn_id: user.conn_id,
        };
        // before the first ask: the gap of the next link is not missed
        let ends = self.services.live().ends();
        match self
            .send(calls::START_SEALED, &ask, Some(caller.clone()))
            .await
        {
            Err(lost) if outcome_unknown(&lost) => {
                match crate::clock::timeout(crate::runners_port::CALL_WITHIN, self.next_link(ends))
                    .await
                {
                    Ok(()) => match self.send(calls::START_SEALED, &ask, Some(caller)).await {
                        // a refusal that says nothing was done speaks of the second ask only
                        Err(again)
                            if again.code == ErrorCode::Unavailable && !outcome_unknown(&again) =>
                        {
                            Err(lost)
                        }
                        answer => answer,
                    },
                    Err(_elapsed) => Err(lost),
                }
            }
            answer => answer,
        }
    }

    /// Ends when the service takes calls, waiting for its next link when this one ended: ENDS tells its gap.
    /// The debug job of ASK for CALLER: the check of its one stage, whose job's id is the answer. The service connects to
    /// ASK's socket before it starts the job; a call that fails leaves the socket unused, and the job, if there is one,
    /// stops with it.
    pub async fn start_debug(
        &self,
        caller: &stofn::caller::Caller,
        ask: skyggna::host::DebugJobAsk,
    ) -> villa::Result<String> {
        let params = serde_json::from_value(serde_json::json!({
            "worktree": ask.root,
            "stages": [ask.stage],
        }))
        .map_err(|e| villa::Error::invalid(format!("the debug job: {e}")))?;
        let wanted = calls::DebugStart {
            params,
            adapter: ask.adapter,
            socket: ask.socket,
        };
        let link = LinkCaller {
            class: caller.class,
            sid: caller.sid.clone(),
            job: caller.job.clone(),
            conn_id: caller.conn_id,
        };
        let started: runstav::methods::runners::CheckStarted = self
            .send(calls::DEBUG_START, &wanted, Some(link))
            .await
            .map_err(failed)?;
        let stage = ask.stage.split(['=', '@']).next().unwrap_or_default();
        started
            .stages
            .into_iter()
            .find(|s| s.stage == stage)
            .map(|s| s.job)
            .ok_or_else(|| villa::Error::invalid(format!("the stage {stage} started no job")))
    }

    /// Ends when the service takes calls, waiting for its next link when this one ended: ENDS tells its gap.
    async fn next_link(&self, mut ends: broadcast::Receiver<Told>) {
        while !self.services.takes_calls(Service::Runners) {
            if matches!(ends.recv().await, Err(RecvError::Closed)) {
                return;
            }
        }
    }
}

fn of_id(id: &str) -> calls::Id {
    calls::Id { id: id.to_owned() }
}

fn on(id: &str, machine: &str, by: &str) -> calls::On {
    calls::On {
        id: id.to_owned(),
        machine: machine.to_owned(),
        by: by.to_owned(),
    }
}

#[cfg(all(test, feature = "test-hooks"))]
pub(crate) mod tests;

impl Jobs for RunnerJobs {
    fn get<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecRow>>> {
        Box::pin(self.ask(calls::GET, of_id(id)))
    }
    fn done<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecDone>>> {
        Box::pin(self.ask(calls::DONE, of_id(id)))
    }
    fn live(&self) -> Boxed<'_, Result<Vec<ExecRow>, Error>> {
        Box::pin(self.send(calls::LIVE, (), None))
    }
    fn ended<'a>(&'a self, after: Option<&'a str>) -> Boxed<'a, Result<EndedPage, Error>> {
        let ask = calls::After {
            after: after.map(str::to_owned),
        };
        Box::pin(self.send(calls::ENDED, ask, None))
    }
    fn stop<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<ExecRow, Error>> {
        Box::pin(self.send(calls::STOP, of_id(id), None))
    }
    fn process_gone<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(self.ask(calls::PROCESS_GONE, of_id(id)))
    }
    fn busy_in<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(async move {
            let ask = port::BusyIn {
                top: top.to_path_buf(),
            };
            self.ask(port::service::BUSY_IN, ask).await
        })
    }
    fn busy_in_tree<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>> {
        Box::pin(async move {
            let ask = calls::Top {
                top: top.to_path_buf(),
            };
            self.ask(calls::BUSY_IN_TREE, ask).await
        })
    }
    fn settled<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(self.ask(calls::SETTLED, of_id(id)))
    }
    fn owed_ends(&self) -> Boxed<'_, villa::Result<Vec<ExecDone>>> {
        Box::pin(self.ask(calls::OWED_ENDS, ()))
    }
    fn slot_counts(&self) -> Boxed<'_, villa::Result<Option<SlotCounts>>> {
        Box::pin(async move {
            let slots: Option<calls::Slots> = self.ask(calls::SLOTS, ()).await?;
            Ok(slots.map(|s| SlotCounts {
                total: s.total,
                free: s.free,
            }))
        })
    }
    fn log_head<'a>(&'a self, id: &'a str) -> Boxed<'a, String> {
        Box::pin(async move {
            let head = self.ask(calls::LOG_HEAD, of_id(id)).await;
            head.unwrap_or_else(|e| format!("({})", e.message()))
        })
    }
    fn moved<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<MovedTree>>> {
        Box::pin(async move {
            let moved: Option<calls::MovedTree> = self.ask(calls::MOVED, of_id(id)).await?;
            Ok(moved.map(|m| MovedTree {
                files: m.files,
                facts: m.facts,
            }))
        })
    }
    fn evidence_of<'a>(
        &'a self,
        id: &'a str,
        task: &'a str,
    ) -> Boxed<'a, villa::Result<Option<Evidence>>> {
        Box::pin(async move {
            let ask = calls::EvidenceOf {
                id: id.to_owned(),
                task: task.to_owned(),
            };
            self.ask(calls::EVIDENCE, ask).await
        })
    }
    fn no_evidence<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<String>> {
        Box::pin(self.ask(calls::NO_EVIDENCE, of_id(id)))
    }
    fn meta<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<JobMeta>>> {
        Box::pin(async move {
            let meta: Option<calls::JobMeta> = self.ask(calls::META, of_id(id)).await?;
            Ok(meta.map(|m| JobMeta {
                cwd: m.cwd,
                argv: m.argv,
                kind: m.kind,
                image: m.image,
            }))
        })
    }
    fn prefer<'a>(&'a self, session: &'a str, machine: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(async move {
            let ask = calls::Prefer {
                session: session.to_owned(),
                machine: machine.to_owned(),
            };
            self.ask(calls::PREFER, ask).await
        })
    }
    fn move_job<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<JobMoved>> {
        Box::pin(async move {
            Ok(match self.ask(calls::MOVE, on(id, machine, by)).await? {
                calls::Moved::Requeued => JobMoved::Requeued,
                calls::Moved::Same => JobMoved::Same,
                calls::Moved::Running(on) => JobMoved::Running(on),
            })
        })
    }
    fn restart_on<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<String>> {
        Box::pin(self.ask(calls::RESTART_ON, on(id, machine, by)))
    }
    fn running(&self, session: &str) -> Vec<RunningJob> {
        let jobs = self.services.live().jobs(session);
        jobs.into_iter()
            .map(|j| RunningJob {
                id: j.id,
                label: j.label,
                started: j.started,
            })
            .collect()
    }
    fn has_jobs(&self, session: &str) -> bool {
        self.services.live().has_jobs(session)
    }
    fn places(&self, session: &str) -> Vec<JobPlace> {
        let jobs = self.services.live().jobs(session);
        jobs.into_iter()
            .map(|j| JobPlace { id: j.id, at: j.at })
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
