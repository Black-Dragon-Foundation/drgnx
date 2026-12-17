//! A job's network in the job helper: Gleipnir's CONNECT proxy (`gleipnir::net::proxy`) with the hub's allow-list, on
//! the streams of the job's relay sidecar (`drgnx-px`, [`Relay`]). The job shares the sidecar's network namespace and
//! reaches the proxy only through it, at `127.0.0.1:3128`; it has no other network.
//!
//! The allow-list and the proxy's settings are [`crate::net`]'s, shared with a Mac's job-exec.
//!
//! The relay carries a keyed job's keys too ([`KeyServer`]): every keyed job has a sidecar, networked or not (an
//! unnetworked one's proxy has an empty allow-list), and its key streams are answered from the helper's store.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ferja::owner::{AnswerFuture, KeyAnswer, KeySource};

use super::keys::{self, KeyStore};

use gleipnir::net::host::AllowEntry;
use gleipnir::net::proxy::{self, Listener, ProxyEvent, Resolver, SystemResolver};

pub use crate::net::{
    METADATA_ADDRS, METADATA_NAMES, REACHED_FILE, REFUSED_FILE, allow_list, proxy_config,
    refusal_why,
};

/// Where the sidecar listens inside the job's namespace (its `READY` names it).
pub const LISTEN: std::net::SocketAddr =
    std::net::SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 3128);

/// Starts the proxy for ALLOW on the relayed STREAMS, resolving with RESOLVER (the system's when none). Refusals are
/// said on stderr, which is the helper's log, and each target a `Denied` or `Refused` event names is appended to
/// REFUSED (a file of the attempt's folder, [`REFUSED_FILE`]), where the runner reads them for the job's failure text;
/// each host a `Reached` event names is appended to REACHED ([`REACHED_FILE`]), where a fetch's record reads the hosts
/// the proxy connected to. Inside a tokio runtime.
pub fn start_proxy(
    allow: Vec<AllowEntry>,
    resolver: Option<Arc<dyn Resolver>>,
    streams: tokio::sync::mpsc::Receiver<proxy::Relayed>,
    refused: Option<PathBuf>,
    reached: Option<PathBuf>,
) -> proxy::ProxyHandle {
    let (tx, rx) = tokio::sync::mpsc::channel::<ProxyEvent>(64);
    let h = proxy::start(
        proxy_config(allow),
        resolver.unwrap_or_else(|| Arc::new(SystemResolver)),
        tx,
    );
    h.listen(Listener::Streams(streams), 0);
    crate::net::record_events(rx, refused, reached)
        .detach("it ends with the proxy's event channel");
    h
}

/// A keyed job's key streams, answered from the helper's store ([`keys::answer`]) on the blocking pool, since a
/// request waits for its key.
pub struct KeyServer {
    pub store: Arc<KeyStore>,
    pub dir: PathBuf,
    pub wait: Duration,
}

impl KeyAnswer for keys::Answer {
    fn bytes(&self) -> &[u8] {
        keys::Answer::bytes(self)
    }
}

impl KeySource for KeyServer {
    fn answer(&self, request: &str) -> AnswerFuture {
        let (store, dir, wait, req) = (
            self.store.clone(),
            self.dir.clone(),
            self.wait,
            request.to_string(),
        );
        Box::pin(async move {
            let a = saman::spawn_blocking("job-helper-key-answer", move |b| {
                keys::answer(b, &store, &dir, wait, &req)
            })
            .await
            .unwrap_or_else(|_| keys::Answer::Text(b"no the helper failed\n".to_vec()));
            Box::new(a) as Box<dyn KeyAnswer>
        })
    }
}

/// A job's relay in its helper: the sidecar, the channel and the proxy on their own runtime. The helper starts it
/// before its `ready` line and ends it ([`Relay::end`]) when the job has ended.
pub struct Relay {
    runtime: saman::Executor,
    watch: saman::Task<()>,
    job_ended: Option<tokio::sync::oneshot::Sender<()>>,
}

/// [`crate::linux::jobexec::kill_reason`] from the relay's watch: the write on saman's `FS` class, never on a worker.
async fn kill_reason_async(dir: std::path::PathBuf, reason: String) -> Result<(), String> {
    saman::blocking::FS
        .run("job-helper-kill-reason", move |b| {
            crate::linux::jobexec::kill_reason(b, &dir, &reason)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// How the relay's end goes: the job's container, then the sidecar (podman records the job's dependency on it).
async fn take_down(
    container: Option<&str>,
    sidecar: ferja::owner::Sidecar,
    name: &str,
) -> Option<i32> {
    if let Some(c) = container {
        // the spec's environment asks the disk for the user's session folders: on the `FS` class
        let c = c.to_string();
        let spec = saman::blocking::FS
            .run("job-helper-rm-spec", move |b| {
                crate::linux::run::spec(b, Path::new("podman"), &["rm", "-f", &c], &[])
            })
            .await;
        match spec {
            Ok(spec) => match draugr::spawn(spec).await {
                Ok(mut rm) => {
                    if let Err(e) = rm.wait_deadline(crate::linux::run::SYSTEMCTL_LIMIT).await {
                        annall::eline!("sleipnir job-helper: removing the job's container: {e}");
                    }
                }
                Err(e) => annall::eline!("sleipnir job-helper: removing the job's container: {e}"),
            },
            Err(e) => annall::eline!("sleipnir job-helper: removing the job's container: {e}"),
        }
    }
    sidecar
        .stop(Path::new("podman"), name, &sidecar_env().await)
        .await
}

/// The environment of every podman the helper starts: the runner's PATH, home, runtime folder and session bus
/// (`crate::tool::tool_env`), as for `rm` and `ps`. Reads the disk (the user's session folders).
fn podman_env(b: &saman::Blocking) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    crate::tool::tool_env(b, &[])
}

/// [`podman_env`] from async code: on the `FS` class.
async fn sidecar_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    saman::blocking::FS
        .run("job-helper-podman-env", podman_env)
        .await
        .unwrap_or_default()
}

/// The text of a relay that gave no good `READY`: WAITED is how long it was waited for, WHY what came, STDERR podman's and
/// the sidecar's, STATE what podman says of the container (`container_state`).
fn not_ready_text(
    waited: std::time::Duration,
    why: &ferja::owner::End,
    stderr: &str,
    state: &str,
) -> String {
    let stderr = match stderr.trim() {
        "" => "stderr empty".to_string(),
        s => format!("stderr: {s}"),
    };
    let state = match state.trim() {
        "" => "unknown",
        s => s,
    };
    format!(
        "The job's proxy did not start within 10 s: {why:?} after {:.1} s; {stderr}; its container: {state}",
        waited.as_secs_f64()
    )
}

/// What `podman ps -a` says of the container NAME: its status line, or why that is not known (empty).
async fn container_state(name: &str) -> String {
    let name = name.to_string();
    let spec = saman::blocking::FS
        .run("job-helper-ps-spec", move |b| {
            let filter = format!("name=^{name}$");
            crate::linux::run::spec(
                b,
                Path::new("podman"),
                &[
                    "ps",
                    "-a",
                    "--filter",
                    filter.as_str(),
                    "--format",
                    "{{.Status}}",
                ],
                &[],
            )
        })
        .await;
    let Ok(spec) = spec else {
        return String::new();
    };
    match draugr::run::run_async(spec, Duration::from_secs(5)).await {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(_) => String::new(),
    }
}

impl Relay {
    /// Starts the sidecar (`podman` with SIDECAR_ARGV, named NAME), waits for its `READY`, and puts the proxy for
    /// ALLOW on its streams, and KEYS (a keyed job) on its key streams. When the channel ends before the job, the job
    /// (CONTAINER) is ended `infra: proxy` with the reason in DIR's `kill_reason`, the container removed before the
    /// sidecar.
    pub fn start(
        dir: &Path,
        allow: Vec<AllowEntry>,
        sidecar_argv: &[String],
        name: &str,
        container: Option<String>,
        keys: Option<Arc<dyn KeySource>>,
    ) -> villa::Result<Relay> {
        use ferja::owner;
        let runtime = saman::Executor::new(1)
            .map_err(|e| villa::Error::unavailable(format!("the relay's runtime: {e}")))?;
        let name = name.to_string();
        let dir = dir.to_path_buf();
        let (job_ended, ended) = tokio::sync::oneshot::channel::<()>();
        let watch = runtime.block_on(async move {
            let argv = sidecar_argv.iter().map(std::ffi::OsString::from).collect();
            let env = sidecar_env().await;
            let mut sidecar = owner::Sidecar::start(Path::new("podman"), argv, &env).await?;
            let Some((inp, mut out)) = sidecar.take_io() else {
                unreachable!("a sidecar just started has its stdio")
            };
            let started = stund::Instant::now();
            if let Err(e) = owner::wait_ready(&mut out, LISTEN, owner::READY_LIMIT).await {
                let stderr = sidecar.stderr();
                let state = container_state(&name).await;
                sidecar.stop(Path::new("podman"), &name, &env).await;
                return Err(villa::Error::timeout(not_ready_text(
                    started.elapsed(),
                    &e,
                    &stderr,
                    &state,
                )));
            }
            annall::eline!(
                "sleipnir job-helper: the job's proxy was ready after {} ms",
                started.elapsed().as_millis()
            );
            let (streams_tx, streams_rx) = tokio::sync::mpsc::channel(owner::STREAMS_ROOM);
            let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
            let proxy = start_proxy(
                allow,
                None,
                streams_rx,
                Some(dir.join(REFUSED_FILE)),
                Some(dir.join(REACHED_FILE)),
            );
            saman::spawn("job-helper-relay-events", async move {
                while let Some(e) = events_rx.recv().await {
                    annall::eline!("sleipnir job-helper: the relay reports {e:?}");
                }
            })
            .detach("it ends with the relay's event channel");
            let log = ferja::shell::Log::default();
            let drained = log.clone();
            saman::spawn("job-helper-relay-log", async move {
                drained.drain_to(tokio::io::stderr()).await
            })
            .detach("it ends with the relay's log");
            let mut channel = match keys {
                Some(k) => saman::spawn(
                    "job-helper-relay",
                    owner::run_keyed(
                    out,
                    inp,
                    streams_tx,
                    k,
                    events_tx,
                    owner::BEAT,
                    ferja::shell::STALL,
                    log,
                    ),
                ),
                None => saman::spawn(
                    "job-helper-relay",
                    owner::run(
                    out,
                    inp,
                    streams_tx,
                    events_tx,
                    owner::BEAT,
                    ferja::shell::STALL,
                    log,
                    ),
                ),
            };
            Ok(saman::spawn("job-helper-relay-watch", async move {
                let _proxy = proxy;
                tokio::select! {
                    end = &mut channel => {
                        let end = end.unwrap_or(owner::End::Eof);
                        // the sidecar's stderr before it is stopped; the reason is there before the job is ended
                        let stderr = sidecar.stderr();
                        let first = format!("infra: proxy: {}", owner::end_reason(&end, None, &stderr));
                        if let Err(e) = kill_reason_async(dir.to_path_buf(), first).await {
                            annall::eline!("sleipnir job-helper: the kill reason: {e}");
                        }
                        let code = take_down(container.as_deref(), sidecar, &name).await;
                        let full = format!("infra: proxy: {}", owner::end_reason(&end, code, &stderr));
                        if let Err(e) = kill_reason_async(dir.to_path_buf(), full.clone()).await {
                            annall::eline!("sleipnir job-helper: the kill reason: {e}");
                        }
                        annall::eline!("sleipnir job-helper: {full}");
                    }
                    _ = ended => {
                        take_down(container.as_deref(), sidecar, &name).await;
                        // dropping the task cancels it
                        drop(channel);
                    }
                }
            }))
        })?;
        Ok(Relay {
            runtime,
            watch,
            job_ended: Some(job_ended),
        })
    }

    /// After the job: the job's container, then the sidecar, then the runtime.
    pub fn end(mut self) {
        if let Some(tx) = self.job_ended.take() {
            saman::delivered(tx.send(()), "the job's end, to the relay");
        }
        let watch = self.watch;
        if let Err(e) = self.runtime.block_on(watch) {
            annall::eline!("sleipnir job-helper: the relay's end: {e}");
        }
        self.runtime.shutdown_background();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::io;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Every name resolves to one link-local address.
    struct LinkLocal;
    impl Resolver for LinkLocal {
        fn resolve(
            &self,
            _: &str,
            port: u16,
        ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
            Box::pin(async move { Ok(vec![SocketAddr::from(([169, 254, 10, 1], port))]) })
        }
    }

    /// The sidecar's podman gets the environment every other podman of the helper gets (`crate::tool::spec`): PATH, the
    /// home, the runtime folder and the session bus, where the runner has them. An empty one made podman guess them.
    #[test]
    fn the_sidecars_podman_has_the_environment_of_the_helpers_other_podman_calls() {
        saman::entry(|b| {
            let env = podman_env(b);
            let other = crate::tool::spec(b, Path::new("podman"), &["ps"], &[]).env;
            assert!(!other.is_empty());
            assert_eq!(env, other);
            assert!(env.iter().any(|(k, _)| k == "PATH"), "no PATH in {env:?}");
        })
        .unwrap();
    }

    /// A relay that gave no READY says how long it was waited for, what stderr held (or that it held nothing), and the
    /// state podman gives the container: an empty stderr and a slow podman are then told apart in the helper's log.
    #[test]
    fn a_relay_without_ready_says_how_long_it_waited_and_what_its_container_was() {
        let why = ferja::owner::End::Ready("no READY within 10s".into());
        let text = not_ready_text(
            std::time::Duration::from_millis(10_042),
            &why,
            "\n",
            "Created",
        );
        assert!(
            text.starts_with("The job's proxy did not start within 10 s"),
            "{text}"
        );
        assert!(text.contains("after 10.0 s"), "{text}");
        assert!(text.contains("stderr empty"), "{text}");
        assert!(text.contains("its container: Created"), "{text}");
        let text = not_ready_text(std::time::Duration::from_secs(10), &why, "boom\n", "");
        assert!(text.contains("stderr: boom"), "{text}");
        assert!(text.contains("its container: unknown"), "{text}");
    }

    /// [D] The metadata names and addresses and every link-local entry are refused in the allow-list; a listed name
    /// that resolves to a link-local address gets the proxy's 403, never a connection.
    #[test]
    fn the_proxy_denies_metadata_and_link_local() {
        for bad in [
            "169.254.169.254:80",
            "[fd00:ec2::254]:80",
            "metadata.google.internal:80",
            "Metadata.Google.Internal.:80",
            "169.254.1.1:443",
            "[fe80::1]:443",
            "10.0.0.1:443",
        ] {
            assert!(allow_list(bad).is_err(), "{bad} was allowed");
        }
        let ok = allow_list("# packages\ncrates.io:443\n\nstatic.crates.io:443\n").unwrap();
        assert_eq!(ok.len(), 2);

        saman::Executor::new(1).unwrap().block_on(async {
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let _p = start_proxy(
                allow_list("meta.example.test:80").unwrap(),
                Some(Arc::new(LinkLocal)),
                rx,
                None,
                None,
            );
            for req in [
                &b"CONNECT meta.example.test:80 HTTP/1.1\r\nHost: meta.example.test:80\r\n\r\n"[..],
                // and a name not on the list is refused too
                &b"CONNECT other.example.test:80 HTTP/1.1\r\n\r\n"[..],
            ] {
                let (mut ours, theirs) = tokio::io::duplex(4096);
                let (_gone_tx, gone) = tokio::sync::oneshot::channel();
                tx.send(proxy::Relayed { io: theirs, gone }).await.unwrap();
                ours.write_all(req).await.unwrap();
                let mut answer = String::new();
                ours.read_to_string(&mut answer).await.unwrap();
                assert!(answer.starts_with("HTTP/1.1 403"), "{answer:?}");
            }
        });
    }

    /// [D] A job the proxy refused a target (a redirect to a host off the list, a name no entry covers) names each target
    /// once and the command that opens it; a target twice is one line; nothing refused says nothing.
    #[test]
    fn a_refused_target_is_named_in_the_failure_text() {
        let why = refusal_why(
            "drgnx",
            "cdn.example.org:443\nmirror.example.net:443\ncdn.example.org:443\n",
        );
        for t in ["cdn.example.org:443", "mirror.example.net:443"] {
            assert!(
                why.contains(&format!("ratatoskr jobs allow drgnx net {t}")),
                "{why}"
            );
        }
        assert_eq!(why.matches("net cdn.example.org:443").count(), 1, "{why}");
        assert!(refusal_why("drgnx", "").is_empty());
    }

    /// [D] A fetch whose proxy refused a redirect fails with the host named, so the user can allow it: the text says
    /// that the artifact was not made.
    #[test]
    fn a_refused_redirect_names_the_host_and_commits_nothing() {
        let why = refusal_why("drgnx", "objects.githubusercontent.com:443\n");
        assert!(why.contains("objects.githubusercontent.com:443"), "{why}");
        assert!(why.contains("refused"), "{why}");
    }

    /// [D] The helper's proxy takes twice the relay's streams before it holds a connection back.
    #[test]
    fn the_helpers_proxy_cap_is_twice_the_streams() {
        assert_eq!(proxy_config(vec![]).max_conns, 128);
    }
}
