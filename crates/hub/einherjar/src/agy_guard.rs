//! The hub's side of the guard of Antigravity CLI's one keyring entry (`skyggna::agyguard`, the process
//! `agy-guard`): asked before a start whether the entry can be served, started before the agent with its socket in the
//! session's folder, told the process that it may serve and when the session is open, and ended with the session's
//! network. The hub never reads the sign-in: the guard alone speaks to the keyring.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

/// How long the guard has to say that it listens, or what it found. A deadline on another program: no event can
/// stand in for one that never says anything.
const ANSWER: Duration = Duration::from_secs(10);

/// The variables of the user's shell that lead the guard to the keyring's bus.
pub(crate) fn bus_vars(shell: impl Fn(&str) -> Option<OsString>) -> Vec<(OsString, OsString)> {
    ["DBUS_SESSION_BUS_ADDRESS", stig::Xdg::Runtime.var()]
        .into_iter()
        .filter_map(|k| shell(k).map(|v| (OsString::from(k), v)))
        .collect()
}

fn spec(program: PathBuf, args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> draugr::Spec {
    draugr::Spec {
        program,
        args,
        env,
        cwd: None,
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    }
}

/// Why a profile that `las::no_sign_in` names cannot sign in.
pub(crate) fn no_sign_in_why() -> &'static str {
    if cfg!(target_os = "macos") {
        "on a Mac, Antigravity CLI needs GEMINI_API_KEY in the env of this profile."
    } else {
        "its key has a name that Antigravity CLI does not sign in with. Set GEMINI_API_KEY in the env of this profile."
    }
}

/// What the user can do when the entry cannot be served (the word of `agy-guard check`); none when it can.
pub(crate) fn why_not(word: &str) -> Option<&'static str> {
    Some(match word {
        "ok" => return None,
        "locked" => "Your keyring is locked. Unlock it, then start Antigravity again.",
        "no-entry" => "Run `agy` one time in a terminal and sign in.",
        _ => {
            "drgnx found no keyring on your session. Antigravity CLI keeps its Google sign-in there; or set \
             GEMINI_API_KEY in the env of this profile."
        }
    })
}

/// Ask the guard (HUB, the hub's own program) whether the entry can be served now; no secret is read.
pub(crate) async fn check(
    hub: PathBuf,
    env: Vec<(OsString, OsString)>,
) -> Result<(), &'static str> {
    let mut ask = spec(hub, vec!["agy-guard".into(), "check".into()], env);
    ask.stdin_null = true;
    let said = crate::clock::blocking(move |b| draugr::run(b, ask, ANSWER)).await;
    let word = match said {
        Ok(Ok(out)) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }
        other => {
            tracing::warn!("the keyring guard gave no answer: {other:?}");
            String::new()
        }
    };
    why_not(&word).map_or(Ok(()), Err)
}

/// One session's guard, a process of its own. Its standard input is its life: it ends when that closes, so a dropped
/// guard and a hub that dies end it too.
pub(crate) struct Guard {
    child: draugr::Child,
    orders: Option<tokio::process::ChildStdin>,
    said: Option<tokio::io::BufReader<tokio::process::ChildStdout>>,
    socket: PathBuf,
}

impl Guard {
    /// The guard of HUB, listening on `DIR/secrets.sock` for the `agy` of PROGRAM below WRAPPERS.
    pub(crate) async fn start(
        hub: PathBuf,
        dir: &Path,
        program: &Path,
        wrappers: &[PathBuf],
        env: Vec<(OsString, OsString)>,
    ) -> io::Result<Guard> {
        let socket = dir.join(runstav::paths::SESSION_SECRETS_SOCKET);
        let stale = socket.clone();
        crate::clock::blocking(move |b| match eitri::fs::remove_file(b, &stale) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
        let mut args: Vec<OsString> = vec![
            "agy-guard".into(),
            "serve".into(),
            "--socket".into(),
            socket.clone().into(),
            "--program".into(),
            program.into(),
        ];
        for w in wrappers {
            args.push("--wrapper".into());
            args.push(w.into());
        }
        let mut child = draugr::spawn_with(spec(hub, args, env), &draugr::Opts::default()).await?;
        let orders = child.take_stdin();
        let said = child.take_stdout().map(tokio::io::BufReader::new);
        let mut guard = Guard {
            child,
            orders,
            said,
            socket,
        };
        if !guard.says("listening").await {
            let why = guard.child.stderr_tail();
            guard.end().await;
            return Err(io::Error::other(format!(
                "the keyring guard did not start: {why}"
            )));
        }
        Ok(guard)
    }

    /// Whether the guard's next line is WORD, within [`ANSWER`].
    async fn says(&mut self, word: &str) -> bool {
        let Some(said) = self.said.as_mut() else {
            return false;
        };
        let mut line = String::new();
        let read = stund::real::timeout(ANSWER, said.read_line(&mut line)).await;
        matches!(read, Ok(Ok(n)) if n > 0) && line.trim() == word
    }

    async fn order(&mut self, line: String) -> io::Result<()> {
        let orders = self
            .orders
            .as_mut()
            .ok_or_else(|| io::Error::other("the keyring guard has ended"))?;
        orders.write_all(line.as_bytes()).await?;
        orders.flush().await
    }

    /// PID is the process that the hub started for the session: `agy` itself, or the sandbox around it.
    pub(crate) async fn starter(&mut self, pid: i32) -> io::Result<()> {
        self.order(format!("starter {pid}\n")).await
    }

    /// The session is open and no message has gone out: nobody else comes in.
    pub(crate) async fn close_door(&mut self) -> io::Result<()> {
        self.order("close\n".to_owned()).await?;
        if self.says("closed").await {
            Ok(())
        } else {
            Err(io::Error::other("the keyring guard did not close its door"))
        }
    }

    /// The guard's end: its input closes, it is waited for, and its socket goes.
    pub(crate) async fn end(mut self) {
        drop(self.orders.take());
        annall::done(
            self.child.wait_deadline(ANSWER).await,
            "the keyring guard's end",
        );
        let socket = self.socket;
        let removed = crate::clock::blocking(move |b| match eitri::fs::remove_file(b, &socket) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        })
        .await;
        if let Ok(removed) = removed {
            annall::done(removed, "the keyring guard's socket");
        }
    }
}
