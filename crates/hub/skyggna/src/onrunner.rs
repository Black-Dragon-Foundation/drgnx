//! A session whose program runs in a debug job on a runner (`debug/start` with `on_runner`). The hub listens on a
//! unix socket of the session's own, the jobs service connects to it and carries the job's adapter over it, and the job
//! sees the worktree at [`WORK`]: the paths in the messages are rewritten both ways.
//!
//! The session's end closes the socket, and the jobs service then stops the job. A connection is all the state: there is
//! nothing to poll and nothing left to remove.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};

use super::adapters::{self, Adapter, Found};
use super::host::{DebugJobAsk, Host};
use super::session::{Proc, Sig};
use super::{BoxFut, Connected, Launcher};
use stofn::caller::Caller;

/// Where a runner's job has the worktree.
const WORK: &str = "/work";

/// The largest message either way (`vor`'s own bound).
const MAX_BODY: usize = vor::codec::MAX_BODY;

/// The adapter's command line inside the job: its program by name, found on the image's `PATH`. An adapter that is a file
/// of drgnx's tools folder is not in the image, and a TCP adapter has no port there.
pub(super) fn command(adapter: &Adapter) -> villa::Result<Vec<String>> {
    let refused = |why: &str| {
        villa::Error::invalid(format!(
            "{}: {why}, so it does not run on a runner",
            adapter.name
        ))
    };
    if adapter.start.as_ref().is_none_or(|s| s.stdio.is_none()) {
        return Err(refused("it does not speak on stdio"));
    }
    let find = adapter
        .find
        .as_ref()
        .ok_or_else(|| refused("no program is named"))?;
    let found = match (&find.path, &find.python_module) {
        (Some(program), _) => Found::Program(program.into()),
        (None, Some(_)) => Found::Python("python3".into()),
        (None, None) => return Err(refused("it is a file that drgnx installs on this machine")),
    };
    Ok(adapters::command(adapter, &found, &adapters::Env::default(), None)?.1)
}

/// V with each path at or under FROM moved under TO.
fn moved(v: &mut Value, from: &str, to: &str) {
    match v {
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix(from)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                *s = format!("{to}{rest}");
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| moved(v, from, to)),
        Value::Object(o) => o.values_mut().for_each(|v| moved(v, from, to)),
        _ => {}
    }
}

/// BODY with its paths moved; a body that is no JSON goes as it is, for the reader to refuse.
fn moved_body(body: Vec<u8>, from: &str, to: &str) -> Vec<u8> {
    let Ok(mut v) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    moved(&mut v, from, to);
    serde_json::to_vec(&v).unwrap_or(body)
}

/// Each message of R, its paths moved from FROM to TO, on W; returns at the end of either.
async fn carry<R, W>(r: R, mut w: W, from: String, to: String)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut r = BufReader::new(r);
    loop {
        let frame = match vor::frame::read(&mut r, MAX_BODY).await {
            Ok(Some(f)) => f,
            Ok(None) => return,
            Err(e) => {
                tracing::info!(target: "drgnx::debug", "a session on a runner: {e}");
                return;
            }
        };
        let body = moved_body(frame.body, &from, &to);
        if let Err(e) = vor::frame::write(&mut w, &[], &body).await {
            tracing::info!(target: "drgnx::debug", "a session on a runner: {e}");
            return;
        }
    }
}

/// The job's side of a session, as the session sees an adapter's process.
struct JobProc {
    job: String,
    /// Ends the carrying, which closes the socket.
    cut: saman::Cancel,
    ended: tokio::sync::watch::Receiver<bool>,
}

impl Proc for JobProc {
    fn signal(&mut self, _: Sig) {
        self.cut.cancel();
    }

    fn wait(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            // a sender that is gone has ended too
            if self.ended.wait_for(|e| *e).await.is_err() {}
        })
    }

    fn stderr_tail(&self) -> String {
        format!("what the job wrote: `drgnx jobs log {}`", self.job)
    }
}

impl Drop for JobProc {
    fn drop(&mut self) {
        self.cut.cancel();
    }
}

/// The launcher of one session on a runner: the listener its job's stream comes to.
pub(super) struct OnRunner {
    listener: Mutex<Option<tokio::net::UnixListener>>,
    root: String,
    job: String,
}

impl OnRunner {
    fn over(&self, stream: tokio::net::UnixStream) -> Connected {
        let (from_job, to_job) = stream.into_split();
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (from_client, to_client) = tokio::io::split(theirs);
        let cut = saman::Cancel::new();
        let (end, ended) = tokio::sync::watch::channel(false);
        let (down, up) = (
            carry(from_job, to_client, WORK.into(), self.root.clone()),
            carry(from_client, to_job, self.root.clone(), WORK.into()),
        );
        let stop = cut.clone();
        crate::clock::spawn("debug:on-runner", async move {
            tokio::select! {
                () = stop.cancelled() => {}
                () = down => {}
                () = up => {}
            }
            // every half is dropped here: the socket closes and the client reads its end
            end.send_replace(true);
        });
        let (reader, writer) = tokio::io::split(ours);
        let (client, incoming) = vor::Client::new(reader, writer);
        Connected {
            client,
            incoming,
            proc: Box::new(JobProc {
                job: self.job.clone(),
                cut,
                ended,
            }),
        }
    }
}

impl Launcher for OnRunner {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let listener = saman::lock(&self.listener).take().ok_or_else(|| {
                villa::Error::invalid("a session on a runner has one adapter: it starts no other")
            })?;
            // the service connected before it started the job
            let (stream, _) = listener
                .accept()
                .await
                .map_err(|e| villa::Error::unavailable(format!("the job's stream: {e}")))?;
            Ok(self.over(stream))
        })
    }
}

/// The session's socket under the hub's private temporary folder, and its listener.
async fn listen(front: &dyn Host) -> villa::Result<(tokio::net::UnixListener, PathBuf)> {
    let env = front.shell_env().paths_env();
    // one folder for each session of this process; one that an earlier hub left is used again
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let name = format!(
        "debug-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let (listener, path) = crate::clock::blocking(move |b| -> villa::Result<_> {
        let hub = runstav::paths::socket_path(b, &env);
        let dir = runstav::paths::make_session_dir(b, &env, &hub, &name)
            .map_err(|e| villa::Error::io(e.to_string()))?;
        let path = dir.join("dap.sock");
        annall::done(eitri::fs::remove_file(b, &path), "onrunner stale socket");
        let l =
            eitri::socket::listen_unix(b, &path).map_err(|e| villa::Error::io(e.to_string()))?;
        l.set_nonblocking(true)
            .map_err(|e| villa::Error::io(e.to_string()))?;
        Ok((l, path))
    })
    .await
    .map_err(|e| villa::Error::io(e.to_string()))??;
    let listener = tokio::net::UnixListener::from_std(listener)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    Ok((listener, path))
}

/// Starts STAGE's debug job for the session of ROOT with ADAPTER, and the launcher that its stream comes to.
pub(super) async fn launcher(
    front: &dyn Host,
    caller: &Caller,
    root: &str,
    stage: &str,
    adapter: &Adapter,
) -> villa::Result<std::sync::Arc<dyn Launcher>> {
    let argv = command(adapter)?;
    let (listener, socket) = listen(front).await?;
    let started = front
        .debug_job(
            caller,
            DebugJobAsk {
                root: root.into(),
                stage: stage.into(),
                adapter: argv,
                socket: socket.clone(),
            },
        )
        .await;
    remove(&socket).await;
    let job = started?;
    Ok(std::sync::Arc::new(OnRunner {
        listener: Mutex::new(Some(listener)),
        root: Path::new(root)
            .display()
            .to_string()
            .trim_end_matches('/')
            .into(),
        job,
    }))
}

/// The socket's name and folder: the connection stays without them.
async fn remove(socket: &Path) {
    let path = socket.to_path_buf();
    let done = crate::clock::blocking(move |b| {
        annall::done(eitri::fs::remove_file(b, &path), "onrunner socket");
        if let Some(dir) = path.parent() {
            annall::done(eitri::fs::remove_dir(b, dir), "onrunner folder");
        }
    })
    .await;
    annall::done(done, "onrunner remove");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_paths_at_or_under_the_root_move() {
        let mut v = json!({"source": {"path": "/w/p/src/a.rs"}, "cwd": "/w/p",
            "other": ["/w/project2/x", "text /w/p"], "line": 3});
        moved(&mut v, "/w/p", "/work");
        assert_eq!(
            v,
            json!({"source": {"path": "/work/src/a.rs"}, "cwd": "/work",
                "other": ["/w/project2/x", "text /w/p"], "line": 3})
        );
    }

    #[test]
    fn an_adapter_of_the_image_runs_and_one_of_this_machine_does_not() {
        let table = adapters::Table::builtin();
        let gdb = command(table.for_type("gdb").unwrap()).unwrap();
        assert_eq!(gdb[0], "gdb");
        let tools = adapters::Table::read(
            br#"schema = 1
[[adapter]]
id = "t"
name = "T"
types = ["t"]
find = { tools = "t/bin" }
start = { stdio = ["{program}"] }
"#,
        )
        .unwrap();
        assert!(command(tools.for_type("t").unwrap()).is_err());
    }
}
