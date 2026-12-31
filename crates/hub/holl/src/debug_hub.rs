//! The hub's side of the debugger's port (`skyggna::host`, implemented in `front::hosts`): who a session is for the
//! permissions matrix and its answer, `runInTerminal`'s terminals, and a bisect's sealed jobs.

use crate::debug::host::{SealedJob, SealedSpec};
use crate::debug::wire::LISTEN_WITHIN;
use crate::debug::{BoxFut, Opened, Terminals};
use crate::front::Front;
use crate::live_jobs::Told;
use crate::matrix_gate::ActionCtx;
use norn::matrix::Who;
use runstav::methods::matrix::Action;
use serde_json::{Value, json};
use std::ffi::OsString;
use stjorn::host::Host as _;

/// Who session SID is to the permissions matrix, with the context of its call: a session the hub runs, or a bound
/// outside agent (`ext:…`: its binding is read now, the caps apply).  No such session is an error.
pub(crate) async fn who_of(f: &Front, sid: &str) -> villa::Result<(Who, ActionCtx)> {
    if crate::outside::is_ext(sid) {
        let caller = crate::dispatch::Caller {
            class: runstav::registry::Class::Agent,
            sid: Some(sid.to_owned()),
            job: None,
            conn_id: 0,
        };
        return crate::outside::who_for(f, &caller)
            .await
            .map_err(|e| villa::Error::invalid(e.message));
    }
    let me = f
        .core
        .agents
        .find_process(sid)
        .map_err(|e| e.message)
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    Ok((
        me.who(),
        ActionCtx::of_session(&stjorn::host::Host::runs(f).scopes(), sid),
    ))
}

/// Whether the folder ROOT is of session SID's project: the same repository, or in no repository the same folder. A
/// session that the hub does not know has no project.
pub(crate) async fn same_project(f: &Front, sid: &str, root: &str) -> bool {
    let folder = if crate::outside::is_ext(sid) {
        f.outside().get(sid).map(|a| a.home)
    } else {
        let session = f.core.agents.find_process(sid).ok();
        session.map(|s| s.cwd().to_path_buf())
    };
    let (Some(folder), root) = (folder, std::path::Path::new(root)) else {
        return false;
    };
    if folder == root {
        return true;
    }
    let db = &stjorn::host::Host::writer(f).db;
    let mine = norn::project::folder::repo_of(db, &folder).await;
    let theirs = norn::project::folder::repo_of(db, root).await;
    matches!((mine, theirs), (Ok(Some(a)), Ok(Some(b))) if a.id == b.id)
}

/// The matrix's answer to session SID's debugger tool OP, ACTION with ARGS: `Ok` only when it is allowed now.
pub(crate) async fn gate(
    f: &Front,
    sid: &str,
    op: &'static str,
    action: Action,
    args: &Value,
) -> villa::Result<()> {
    let (who, base) = who_of(f, sid).await?;
    let facts = crate::manager::call_facts(op, args);
    crate::manager::gate_in(f, sid, &who, base, action, None, &facts).await
}

/// JOB started as a sealed job; its end is heard from before the start.
pub(crate) async fn sealed_start(f: &Front, job: SealedSpec) -> villa::Result<SealedJob> {
    let mut events = f.services.live().ends();
    // the bound of a wait for an end that may have been missed: the job's time box, and the time of one question
    let bound = std::time::Duration::from_secs(job.timebox_s) + crate::runners_port::CALL_WITHIN;
    let params = serde_json::from_value(json!({
        "argv": job.argv,
        "cwd": job.tree.to_string_lossy(),
        "timebox_s": job.timebox_s,
        "name": job.name,
    }))
    .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let sealed = stjorn::host::Sealed {
        label: job.label,
        tree: job.tree,
    };
    let id = f
        .start_sealed(&sealed, params)
        .await
        .map_err(|e| villa::Error::invalid(e.message))?
        .id;
    // the wait keeps no hub alive: a lag asks the job's row through the sessions' handle on the front
    let (front, ended) = (f.mcp.front_handle(), id.clone());
    let end = Box::pin(async move {
        // set once ends may be missing: the job is then asked at each event, and at this time at the latest
        let mut ask_by = None;
        loop {
            let by = ask_by.unwrap_or_else(crate::clock::now);
            let heard = tokio::select! {
                heard = events.recv() => Some(heard),
                // timer: deadline — a job whose end was missed may send no other event
                () = crate::clock::sleep_until(by), if ask_by.is_some() => None,
            };
            let due = heard.is_none();
            match heard {
                Some(Ok(Told::Done(d))) if d.id == ended => return Ok(d.exit),
                // ends may be missing: the job's own record says whether this one is among them
                Some(Ok(Told::Gap) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    ask_by.get_or_insert_with(|| crate::clock::now() + bound);
                }
                Some(Err(_)) => return Err(villa::Error::invalid("the hub is stopping")),
                Some(Ok(Told::Done(_))) | None => {}
            }
            if ask_by.is_none() {
                continue;
            }
            let Some(f) = front.as_ref().and_then(std::sync::Weak::upgrade) else {
                return Err(villa::Error::invalid("its end was missed"));
            };
            match f.jobs().done(&ended).await {
                Ok(Some(d)) => return Ok(d.exit),
                // not ended: it runs or waits, and its end is heard or asked for later
                Ok(None) if due => ask_by = Some(crate::clock::now() + bound),
                Err(why) if due => {
                    return Err(villa::Error::invalid(format!(
                        "its end was missed, and the jobs service does not say how it ended: {why}"
                    )));
                }
                Ok(None) | Err(_) => {}
            }
        }
    });
    Ok(SealedJob { id, end })
}

/// `runInTerminal` in a drgnx terminal: the shell's environment with the adapter's ENV over it.
pub(crate) struct TermDoor {
    pub(crate) terms: crate::term::Terms,
    pub(crate) base: Vec<(OsString, OsString)>,
}

impl Terminals for TermDoor {
    fn open(
        &self,
        conn: u64,
        cwd: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> BoxFut<'_, villa::Result<Opened>> {
        Box::pin(async move {
            let mut all: Vec<(String, String)> = self
                .base
                .iter()
                .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned())))
                .filter(|(k, _)| !env.iter().any(|(e, _)| e == k))
                .collect();
            all.extend(env);
            let rec = self
                .terms
                .spawn(
                    conn,
                    self.terms.session_of(conn),
                    crate::term::Spawn {
                        cwd,
                        command: args,
                        env: all,
                        cols: 80,
                        rows: 24,
                        cell_px: (8, 16),
                        window: 10_000,
                        class: "gui".into(),
                        limits: glugg::scope::Limits {
                            memory_max: None,
                            tasks_max: None,
                        },
                        config: vec![],
                        place: Some("panel".into()),
                        remote: None,
                        rows_in_sja: false,
                        // the debug session's asker is not known here: the stricter word
                        asked_by_agent: Some(String::new()),
                    },
                )
                .await?;
            Ok(Opened {
                term: rec.id,
                view: rec.view,
                pid: rec.shell_pid.map_or(0, i64::from),
                editor: rec.session,
            })
        })
    }

    fn run_task(&self, term: String) -> BoxFut<'_, (Option<i32>, String)> {
        // waiting before the go: the task cannot end unseen
        let exit = self.terms.wait_exit(&term);
        Box::pin(async move {
            let go = glugg::proto::In::Text { text: "\r".into() };
            if !self.terms.send(&term, &go) {
                return (None, String::new());
            }
            let code = exit.await;
            let mut text = String::new();
            if code.is_some_and(|c| c != 0) {
                let range = |req| glugg::proto::In::TextRange {
                    req,
                    from_key: None,
                    to_key: None,
                };
                if let Ok(glugg::proto::Out::Answer { result, .. }) =
                    self.terms.ask(&term, range, LISTEN_WITHIN).await
                {
                    text = result["text"].as_str().unwrap_or_default().to_owned();
                }
            }
            (code, text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::WorkDb;
    use runstav::proof::Cap;

    /// A session the hub does not hold is refused: an ended session starts no debugger work.
    #[test]
    fn the_debug_gate_refuses_a_session_that_is_not_held() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_owned();
        saman::block_on_current(async move {
            let f = crate::clock::blocking(move |b| {
                let mut f = Front::new(
                    Cap::generate().unwrap(),
                    dir.join("hub-x.sock"),
                    WorkDb::spawn(dir.join("work.db")).unwrap(),
                    norn::store::CoordDb::spawn(b, dir.join("work.db")),
                );
                f.shell_env = stofn::shell_env::ShellEnv::isolated(&dir);
                f
            })
            .await
            .unwrap();
            let got = gate(&f, "gone", "debug_live", Action::DebugDrive, &json!({})).await;
            f.end_now().await;
            assert!(got.is_err(), "no session, no call");
        });
    }
}
