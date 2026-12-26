//! The registry's test transport: one runner whose sessions take places in a budget, and a `serve` played in the test.

use super::super::link::tests::Held;
use super::super::transport::{Channel, Reader};
use super::*;
use mimir::BoxFuture;

/// The queue's clock in these rows (seconds since the epoch).
pub(super) const NOW: u64 = 1_000_000;

/// A transport to one runner whose sessions take places in a budget of three, as `OpensshTransport` does (a second
/// `open` while they are held is refused the same way), and whose control channel is a `serve` played here
/// ([`fake_serve`]).
pub(super) struct Budgeted {
    pub(super) budget: Arc<tokio::sync::Semaphore>,
    /// Each command it opened, in order (`serve`'s argv, or `sh -c SCRIPT`).
    pub(super) opened: Arc<Mutex<Vec<Vec<String>>>>,
    /// Told after each command in [`Budgeted::opened`]; one that comes while nobody waits is kept for the next wait.
    pub(super) opens: Arc<tokio::sync::Notify>,
    /// What every `sh -c` prints before it fails (exit 1); none: each one passes. A test may change it meanwhile.
    pub(super) sh_fail: Arc<Mutex<Option<String>>>,
    /// Each copy's `sh -c` answers only once it takes a place here (a copy that is still running): none: at once. A
    /// question of a part's size (`wc -c`) is no copy: it answers at once.
    pub(super) gate: Option<Arc<tokio::sync::Semaphore>>,
    /// The size of every `.part` file the runner holds, as its `wc -c` answers (none: no part).
    pub(super) part: Arc<Mutex<Option<u64>>>,
    /// Each `sh -c`'s script and the bytes of its input, in order.
    pub(super) inputs: Arc<Mutex<Vec<(String, usize)>>>,
    /// What the user's `known_hosts` says of the host and what the host presents (none: the host is known).
    pub(super) keys: Arc<Mutex<Option<super::super::hostkey::HostKeys>>>,
    /// What the next `serve` whose input ends does before it ends too (none: it ends at once).
    pub(super) serve_end: Arc<Mutex<Option<ServeEnd>>>,
    /// The words with which the runner refuses every open now (none: it takes them).
    pub(super) refuse: Arc<Mutex<Option<String>>>,
    /// The next `probe` is slow: its answer comes with this many pings after it (none: at once).
    pub(super) slow_probe: Arc<Mutex<Option<u32>>>,
    /// The next `serve` does not start: it says why in this way and ends (none: it starts).
    pub(super) refused_serve: Arc<Mutex<Option<Refused>>>,
}

/// How a `serve` that does not start says why.
pub(super) enum Refused {
    /// On its standard error, as a `serve` whose folder another one holds; it has ended when the hub writes to it.
    Stderr(&'static str),
    /// With a `bye`, as a `serve` that another hub asks for.
    Bye(&'static str),
    /// With a `bye` that names the runner that has the account.
    Taken(&'static str),
}

/// A `serve` that takes its time to end: it says that its input ended, and ends once it is let go.
pub(super) struct ServeEnd {
    pub(super) input_ended: tokio::sync::oneshot::Sender<()>,
    pub(super) let_go: tokio::sync::oneshot::Receiver<()>,
}

/// The input of a remote command as ssh's is, a pipe: `shutdown` answers and closes nothing, only a drop ends it (tokio's
/// `net::unix::pipe::Sender`). A duplex's own `shutdown` closes, so a row over it alone misses an end that never comes.
struct Pipe(tokio::io::DuplexStream);

impl tokio::io::AsyncWrite for Pipe {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl Transport for Budgeted {
    fn host_keys<'a>(
        &'a self,
        _r: &'a RunnerCfg,
    ) -> BoxFuture<'a, Result<super::super::hostkey::HostKeys, LinkError>> {
        Box::pin(async move {
            Ok(saman::lock(&self.keys)
                .clone()
                .unwrap_or(super::super::hostkey::HostKeys {
                    user: super::super::hostkey::UserFile::Known,
                    presented: vec![],
                }))
        })
    }

    fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
        Box::pin(async move {
            if let Some(why) = saman::lock(&self.refuse).clone() {
                return Err(LinkError::Refused(why));
            }
            let mut p = self.budget.clone().try_acquire_many_owned(3).map_err(|_| {
                LinkError::Refused(format!("{}'s sessions are open already", r.name))
            })?;
            saman::lock(&self.opened).push(r.remote.control.clone());
            self.opens.notify_one();
            let (p1, p2) = (p.split(1).unwrap(), p.split(1).unwrap());
            let (hub_tx, mut serve_rx) = tokio::io::duplex(1 << 16);
            let (mut serve_tx, hub_rx) = tokio::io::duplex(1 << 16);
            let mut err: Option<Reader> = None;
            if r.remote.control.first().is_some_and(|c| c == "sh") {
                // a shell: it reads its input to the end, then prints its exit code as `wrapped` has it print
                let fail = saman::lock(&self.sh_fail).clone();
                let script = r.remote.control.get(2).cloned().unwrap_or_default();
                let size = script.contains("wc -c");
                let uname = script.contains("uname -m; uname -s");
                let gate = self.gate.clone().filter(|_| !size);
                let part = *saman::lock(&self.part);
                let inputs = self.inputs.clone();
                drop(crate::clock::spawn("test:sh", async move {
                    let mut input = vec![];
                    annall::done(serve_rx.read_to_end(&mut input).await, "test sh");
                    saman::lock(&inputs).push((script, input.len()));
                    if let Some(g) = gate {
                        annall::done(g.acquire().await.map(|p| p.forget()), "test sh gate");
                    }
                    let text = match fail {
                        Some(why) => format!("{why}\n{EXIT}1\n"),
                        None if size => format!("{}\n{EXIT}0\n", part.unwrap_or(0)),
                        // the add's first question: the machine, the kernel and the home
                        None if uname => format!("x86_64\nLinux\n/home/u\n{EXIT}0\n"),
                        None => format!("\n{EXIT}0\n"),
                    };
                    annall::done(serve_tx.write_all(text.as_bytes()).await, "test sh");
                    annall::done(serve_tx.shutdown().await, "test sh");
                }));
            } else if let Some(refused) = saman::lock(&self.refused_serve).take() {
                let (said, input) = match refused {
                    // it is over before the hub writes: its input takes nothing
                    Refused::Stderr(why) => {
                        err = Some(Box::new(why.as_bytes()));
                        drop(serve_rx);
                        (vec![], None)
                    }
                    Refused::Bye(_) | Refused::Taken(_) => {
                        let bye = match refused {
                            Refused::Taken(who) => Frame::Bye {
                                why: "refused".into(),
                                account: Some(who.into()),
                            },
                            Refused::Bye(why) | Refused::Stderr(why) => Frame::bye(why),
                        };
                        let mut w = FrameWriter::new(Vec::new());
                        w.write(&bye).unwrap();
                        (w.into_inner(), Some(serve_rx))
                    }
                };
                drop(crate::clock::spawn("test:serve", async move {
                    annall::done(serve_tx.write_all(&said).await, "test serve");
                    drop((input, serve_tx));
                }));
            } else {
                let (end, slow) = (self.serve_end.clone(), self.slow_probe.clone());
                drop(crate::clock::spawn(
                    "test:serve",
                    fake_serve(serve_rx, serve_tx, end, slow),
                ));
            }
            let shell = r.remote.control.first().is_some_and(|c| c == "sh");
            // beside a shell: `true`, over at once; beside a `serve`: `cat`, over when its input is
            let bulk = |p| {
                if shell {
                    return Channel::new(
                        Box::new(tokio::io::sink()),
                        Box::new(Held::new(tokio::io::empty(), p)),
                    );
                }
                let (tx, rx) = tokio::io::duplex(1 << 16);
                Channel::new(Box::new(Pipe(tx)), Box::new(Held::new(rx, p)))
            };
            let mut control = Channel::new(Box::new(Pipe(hub_tx)), Box::new(Held::new(hub_rx, p1)));
            control.err = err;
            Ok(Channels {
                control,
                bulk_in: bulk(p2),
                bulk_out: bulk(p),
            })
        })
    }
    fn round_trip<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>> {
        Box::pin(async { Err(LinkError::Lost) })
    }
    fn replace_master<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// `serve` as the hub sees it, until the hub's end closes: `hello` answered `hello-ok`, the hub's `ping` a `pong`
/// with the hub's own time (its clock), a
/// `probe` with a host that passes the contract, an offer admitted, and a started attempt run to a pass. While a SLOW
/// probe's answer is owed it ends when no frame came for the link's `lost-s`, as the real one does.
async fn fake_serve(
    rx: tokio::io::DuplexStream,
    mut tx: tokio::io::DuplexStream,
    end: Arc<Mutex<Option<ServeEnd>>>,
    slow: Arc<Mutex<Option<u32>>>,
) {
    let mut rx = BufReader::new(Box::new(rx) as Reader);
    let mut owed: Option<u32> = None;
    loop {
        let read = link::read_frame(&mut rx);
        let read = match owed {
            Some(_) => {
                let lost = forseti::sizing::Link::default().lost();
                match crate::clock::timeout(lost, read).await {
                    Ok(read) => read,
                    Err(_) => break,
                }
            }
            None => read.await,
        };
        let Ok(Some(mut f)) = read else { break };
        // a slow probe is answered at the last ping that it waits for
        if matches!(f, Frame::Probe)
            && let Some(pings) = saman::lock(&slow).take()
        {
            owed = Some(pings);
            continue;
        }
        if let (Frame::Ping { .. }, Some(left)) = (&f, owed) {
            owed = (left > 1).then(|| left - 1);
            if owed.is_none() {
                f = Frame::Probe;
            }
        }
        let answers = match f {
            Frame::Hello { hub_id, .. } => vec![Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id,
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![],
                missing: vec![],
                ceiling_mib: 0,
            }],
            // its clock is the hub's
            Frame::Ping { at, ms } => vec![Frame::Pong {
                at,
                ms,
                now_ms: ms,
                slow: None,
                watch: None,
            }],
            Frame::Probe => vec![Frame::ProbeResult {
                facts: Some(hofr::Facts {
                    disk_free_gb: 100,
                    ..Default::default()
                }),
                missing: vec![],
                limits: None,
                features: vec![],
                mem_available_mib: 8192,
            }],
            Frame::Job { r, .. } => vec![Frame::Admit {
                r,
                grant: forseti::Grant {
                    cores: 1,
                    mem_cap_mib: 256,
                    reserve_mib: 64,
                },
            }],
            Frame::Start { r, .. } => vec![
                Frame::Started {
                    r: r.clone(),
                    unit: "u".into(),
                    at: NOW,
                },
                Frame::Finished {
                    r,
                    result: serde_json::json!({"verdict": "Pass"}),
                },
            ],
            _ => vec![],
        };
        for f in answers {
            let mut w = FrameWriter::new(Vec::new());
            w.write(&f).unwrap();
            if tx.write_all(&w.into_inner()).await.is_err() {
                return;
            }
        }
    }
    let slow = saman::lock(&end).take();
    if let Some(e) = slow {
        annall::done(e.input_ended.send(()), "test serve's end");
        annall::done(e.let_go.await, "test serve's end");
    }
}
