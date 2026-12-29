//! The rows of `exec/*`, `jobs/*` and `runners/*`, served by the process that holds the runner, over its [`Host`].
//! `runners/keys` and `runners/keys-held` are not here: the job keys are the hub's.

use crate::host::Host;
use runstav::methods::Params;
use runstav::wire::Error;
use serde::Serialize;
use serde_json::{Value, json};
use stofn::arm;
use stofn::caller::Caller;

fn answer<T: Serialize>(r: Result<T, Error>) -> Result<Value, Error> {
    r.map(|v| json!(v))
}

/// P, the params of a row that CALLER's call CALL asks of F; none: not a row of the runner's.
pub async fn serve<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: Params,
) -> Option<Result<Value, Error>> {
    Some(match p {
        Params::ExecStart(p) => arm!(answer(crate::exec::methods::start(f, call, c, p).await)),
        Params::ExecGet(p) => arm!(answer(crate::exec::methods::get(f, c, p).await)),
        Params::ExecList(p) => arm!(answer(crate::exec::methods::list(f, c, p).await)),
        Params::ExecStop(p) => arm!(answer(crate::exec::methods::stop(f, c, p).await)),
        Params::ExecLog(p) => arm!(answer(crate::exec::methods::log(f, c, p).await)),
        Params::ExecLogSubscribe(p) => {
            arm!(answer(crate::exec::methods::log_subscribe(f, c, p).await))
        }
        Params::ExecLogUnsubscribe(p) => {
            arm!(answer(crate::exec::methods::log_unsubscribe(f, c, p).await))
        }
        Params::ExecBump(p) => arm!(answer(crate::exec::methods::bump(f, c, p).await)),
        Params::RunnersList(p) => arm!(answer(crate::runners::methods::list(f, c, p).await)),
        Params::RunnersProbeHost(p) => {
            arm!(answer(crate::runners::methods::probe_host(f, c, p).await))
        }
        Params::RunnersAdd(p) => arm!(answer(crate::runners::methods::add(f, c, p).await)),
        Params::RunnersCheck(p) => arm!(answer(crate::runners::methods::check(f, c, p).await)),
        Params::RunnersBench(p) => {
            arm!(answer(crate::runners::methods::bench(f, call, c, p).await))
        }
        Params::RunnersUpgrade(p) => arm!(answer(crate::runners::methods::upgrade(f, c, p).await)),
        Params::RunnersSet(p) => arm!(answer(crate::runners::methods::set(f, c, p).await)),
        Params::RunnersUnbench(p) => arm!(answer(
            crate::runners::methods::unbench(f, call, c, p).await
        )),
        Params::RunnersPause(p) => {
            arm!(answer(crate::runners::methods::pause(f, call, c, p).await))
        }
        Params::RunnersResume(p) => {
            arm!(answer(crate::runners::methods::resume(f, call, c, p).await))
        }
        Params::RunnersFeature(p) => arm!(answer(crate::runners::methods::feature(f, c, p).await)),
        Params::JobsAllow(p) => arm!(answer(crate::runners::methods::allow(f, c, p).await)),
        Params::JobsMove(p) => arm!(answer(
            crate::runners::methods::job_move(f, call, c, p).await
        )),
        Params::JobsForce(p) => arm!(answer(
            crate::runners::methods::job_force(f, call, c, p).await
        )),
        Params::JobsPause(p) => arm!(answer(
            crate::runners::methods::job_pause(f, call, c, p).await
        )),
        Params::JobsResume(p) => arm!(answer(
            crate::runners::methods::job_resume(f, call, c, p).await
        )),
        Params::JobsPriority(p) => arm!(answer(
            crate::runners::methods::job_priority(f, call, c, p).await
        )),
        Params::JobsProjectSend(p) => {
            arm!(answer(
                crate::runners::methods::project_send(f, call, c, p).await
            ))
        }
        Params::JobsProjectAdd(p) => {
            arm!(answer(crate::runners::methods::project_add(f, c, p).await))
        }
        Params::JobsProjectList(p) => {
            arm!(answer(crate::runners::methods::project_list(f, c, p).await))
        }
        Params::JobsProjectRemove(p) => {
            arm!(answer(
                crate::runners::methods::project_remove(f, c, p).await
            ))
        }
        Params::RunnersRemove(p) => arm!(answer(crate::runners::methods::remove(f, c, p).await)),
        Params::RunnersAudit(p) => arm!(answer(crate::runners::methods::audit(f, c, p).await)),
        Params::RunnersDisk(p) => arm!(answer(crate::runners::methods::disk(f, c, p).await)),
        Params::RunnersDiskWhy(p) => arm!(answer(crate::runners::methods::disk_why(f, c, p).await)),
        Params::RunnersNet(p) => arm!(answer(crate::runners::methods::net(f, c, p).await)),
        Params::RunnersReclaim(p) => arm!(answer(crate::runners::methods::reclaim(f, c, p).await)),
        Params::RunnersPin(p) => arm!(answer(crate::runners::methods::pin(f, c, p).await)),
        Params::JobsCheck(p) => arm!(answer(crate::runners::jobs::check(f, call, c, p).await)),
        Params::JobsCheckState(p) => arm!(answer(crate::runners::jobs::check_state(f, c, p).await)),
        Params::JobsChecks(p) => arm!(answer(crate::runners::jobs::checks(f, c, p).await)),
        Params::JobsStatus(p) => arm!(answer(crate::runners::jobs::status(f, c, p).await)),
        Params::JobsWhy(p) => arm!(answer(crate::runners::jobs::why(f, c, p).await)),
        Params::JobsReads(p) => arm!(answer(crate::runners::jobs::reads(f, c, p).await)),
        Params::JobsTests(p) => arm!(answer(crate::runners::jobs::tests(f, c, p).await)),
        Params::JobsTestsSubscribe(p) => {
            arm!(answer(crate::runners::jobs::tests_subscribe(f, c, p).await))
        }
        Params::JobsTestsUnsubscribe(p) => {
            arm!(answer(
                crate::runners::jobs::tests_unsubscribe(f, c, p).await
            ))
        }
        Params::JobsHistory(p) => arm!(answer(crate::runners::jobs::history(f, c, p).await)),
        Params::JobsDisk(p) => arm!(answer(crate::runners::jobs::disk(f, c, p).await)),
        Params::JobsPeaks(p) => arm!(answer(crate::runners::jobs::peaks(f, c, p).await)),
        Params::JobsPin(p) => arm!(answer(crate::runners::jobs::pin(f, c, p).await)),
        Params::JobsArtifacts(p) => arm!(answer(crate::runners::jobs::artifacts(f, c, p).await)),
        Params::JobsRetire(p) => arm!(answer(crate::runners::jobs::retire(f, c, p).await)),
        Params::JobsGreen(p) => arm!(answer(crate::runners::jobs::green(f, call, c, p).await)),
        Params::JobsOutput(p) => arm!(answer(crate::runners::jobs::output(f, c, p).await)),
        Params::JobsRecordsPrune(p) => {
            arm!(answer(crate::runners::jobs::records_prune(f, c, p).await))
        }
        Params::JobsRecordsForget(p) => {
            arm!(answer(crate::runners::jobs::records_forget(f, c, p).await))
        }
        Params::RunnersGraph(p) => arm!(answer(crate::runners::jobs::graph(f, c, p).await)),
        Params::RunnersWhy(p) => arm!(answer(crate::runners::jobs::runner_why(f, c, p).await)),
        Params::RunnersUses(p) => arm!(answer(crate::runners::jobs::runner_uses(f, c, p).await)),
        Params::RunnersSwitch(p) => arm!(answer(crate::runners::jobs::switch(f, call, c, p).await)),
        Params::RunnersTelemetrySubscribe(p) => {
            arm!(answer(
                crate::runners::methods::telemetry_subscribe(f, c, p).await
            ))
        }
        Params::RunnersTelemetryRange(p) => {
            arm!(answer(
                crate::runners::methods::telemetry_range(f, c, p).await
            ))
        }
        _ => return None,
    })
}
