//! How a session's adapter is reached ([`Launcher`]s): started by the hub on stdio or listening on a port it was
//! given ([`Spawned`]), or a `debugServer` the user runs ([`Server`]); and the TCP connection both use.  (Moved out of
//! the `debug/*` handlers, `ratatoskr::debug::wire`, which build them from a configuration.)

use super::session::NoProc;
use super::{BoxFut, Connected, Launcher};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// How long a TCP adapter has to start listening.
pub const LISTEN_WITHIN: Duration = Duration::from_secs(5);

/// A TCP connection to ADDR, waiting up to [`LISTEN_WITHIN`] for something to listen.
pub async fn connect_tcp(addr: SocketAddr) -> villa::Result<tokio::net::TcpStream> {
    connect_tcp_within(addr, LISTEN_WITHIN).await
}

/// A TCP connection to ADDR, waiting up to WITHIN for something to listen.
async fn connect_tcp_within(
    addr: SocketAddr,
    within: Duration,
) -> villa::Result<tokio::net::TcpStream> {
    // an adapter's port opens when it opens and says nothing: a lease on it, ending in the refusal it last gave
    let mut lease = stund::Lease::new(
        "an adapter's port to listen",
        Duration::from_millis(50),
        within,
    );
    loop {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                if lease.tick().await.is_err() {
                    return Err(villa::Error::invalid(format!(
                        "the adapter did not listen on {addr}: {e}"
                    )));
                }
            }
        }
    }
}

pub fn over_tcp(s: tokio::net::TcpStream, proc: Box<dyn super::session::Proc>) -> Connected {
    let (r, w) = s.into_split();
    let (client, incoming) = vor::Client::new(r, w);
    Connected {
        client,
        incoming,
        proc,
    }
}

/// An adapter the hub starts: on stdio, or listening on PORT.
pub struct Spawned {
    pub argv: Vec<String>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
    pub port: Option<u16>,
}

impl Launcher for Spawned {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let (program, args) = self
                .argv
                .split_first()
                .ok_or("an empty command line")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let mut child = draugr::spawn(draugr::Spec {
                program: PathBuf::from(program),
                args: args.iter().map(OsString::from).collect(),
                env: self.env.clone(),
                cwd: Some(self.cwd.clone()),
                stdin_null: self.port.is_some(),
                pass_fds: vec![],
                new_session: false,
            })
            .await
            .map_err(|e| format!("{program}: {e}"))
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
            if let Some(port) = self.port {
                // the hub freed the port for the adapter, so another process could have taken it: connected only once
                // the listener is the adapter's (its process group), never a stranger's
                let s = match super::blocked::wait_owned(port, child.id(), LISTEN_WITHIN).await {
                    Ok(()) => connect_tcp(SocketAddr::from(([127, 0, 0, 1], port))).await,
                    Err(e) => Err(e),
                };
                return match s {
                    Ok(s) => Ok(over_tcp(s, Box::new(child))),
                    Err(e) => {
                        super::session::Proc::signal(&mut child, super::session::Sig::Kill);
                        annall::done(child.wait().await, "wire");
                        Err(e)
                    }
                };
            }
            let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
                return Err(villa::Error::unavailable(format!("{program}: no stdio")));
            };
            let (client, incoming) = vor::Client::new(stdout, stdin);
            Ok(Connected {
                client,
                incoming,
                proc: Box::new(child),
            })
        })
    }

    /// A TCP adapter's child sessions are second connections to its port.
    fn child(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            match self.port {
                Some(port) => Ok(over_tcp(
                    connect_tcp(SocketAddr::from(([127, 0, 0, 1], port))).await?,
                    Box::new(NoProc),
                )),
                None => self.connect().await,
            }
        })
    }
}

/// `debugServer`: an adapter the user runs, on a port of this machine.
pub struct Server {
    pub addr: SocketAddr,
}

impl Launcher for Server {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move { Ok(over_tcp(connect_tcp(self.addr).await?, Box::new(NoProc))) })
    }
}
