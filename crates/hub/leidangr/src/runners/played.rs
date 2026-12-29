//! A runner played by a test (test-hooks builds only): the hub's runner link without ssh, for the conformance rows.
//!
//! `DRGNX_TEST_RUNNER_LINK=<dir>` makes the hub reach every runner through [`Played`]. The records in `<dir>/*.record.json`
//! are put in the registry at the hub's start ([`seed`]). A runner's `serve` is a Unix socket `<dir>/<name>.sock` that the
//! test (`domr`'s `runner_listen` and `runner_accept` steps) owns: it reads the hub's frames and writes the runner's. The
//! `sh -c` commands the registry runs before the link (a bundle copy, a size question) all pass, and an add finds a Linux
//! machine.

use super::RunnerCfg;
use super::registry::{EXIT, Record, Store};
use super::transport::{Channel, Channels, LinkError, Transport};
use mimir::BoxFuture;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The variable that names the folder of the played runners' sockets and records.
pub const LINK_VAR: &str = "DRGNX_TEST_RUNNER_LINK";

/// [`Transport`] to runners a test plays: no ssh, no master, no budget of sessions.
pub struct Played {
    dir: PathBuf,
}

impl Played {
    pub fn new(dir: impl Into<PathBuf>) -> Played {
        Played { dir: dir.into() }
    }
}

impl Transport for Played {
    fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
        Box::pin(async move {
            let bulk = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            if r.remote.control.first().is_some_and(|c| c == "sh") {
                // a shell: it reads its input to the end, then prints its exit code as `wrapped` has it print
                let asks = |words| r.remote.control.get(2).is_some_and(|s| s.contains(words));
                let (size, uname) = (asks("wc -c"), asks("uname -m; uname -s"));
                let (hub_tx, mut sh_rx) = tokio::io::duplex(1 << 16);
                let (mut sh_tx, hub_rx) = tokio::io::duplex(1 << 16);
                drop(crate::clock::spawn("test:played-sh", async move {
                    let mut input = vec![];
                    annall::done(sh_rx.read_to_end(&mut input).await, "played sh");
                    let text = if size {
                        format!("0\n{EXIT}0\n")
                    } else if uname {
                        // an add's first question: the machine, the kernel and the home
                        format!("x86_64\nLinux\n/home/u\n{EXIT}0\n")
                    } else {
                        format!("\n{EXIT}0\n")
                    };
                    annall::done(sh_tx.write_all(text.as_bytes()).await, "played sh");
                    annall::done(sh_tx.shutdown().await, "played sh");
                }));
                return Ok(Channels {
                    control: Channel::new(Box::new(hub_tx), Box::new(hub_rx)),
                    bulk_in: bulk(),
                    bulk_out: bulk(),
                });
            }
            let path = self.dir.join(format!("{}.sock", r.name));
            let stream = tokio::net::UnixStream::connect(&path)
                .await
                .map_err(|_| LinkError::Lost)?;
            let (rx, tx) = stream.into_split();
            Ok(Channels {
                control: Channel::new(Box::new(tx), Box::new(rx)),
                bulk_in: bulk(),
                bulk_out: bulk(),
            })
        })
    }

    fn round_trip<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<std::time::Duration, LinkError>> {
        Box::pin(async { Ok(std::time::Duration::ZERO) })
    }

    fn replace_master<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// The records of `<dir>/*.record.json` put in STORE: the runners the test plays, linked at the hub's start.
pub async fn seed(store: &dyn Store, dir: &Path) {
    let mut found = vec![];
    for (path, name, _) in crate::disk::folders(dir).await.unwrap_or_default() {
        if !name.ends_with(".record.json") {
            continue;
        }
        let read = crate::disk::read(path).await.map_err(|e| e.to_string());
        match read.and_then(|t| serde_json::from_slice::<Record>(&t).map_err(|e| e.to_string())) {
            Ok(r) => found.push(r),
            Err(e) => tracing::warn!("runners: the played record {name}: {e}"),
        }
    }
    for r in found {
        if let Err(e) = store.put(&r).await {
            tracing::warn!("runners: the played record of {} was not kept: {e}", r.name);
        }
    }
}
