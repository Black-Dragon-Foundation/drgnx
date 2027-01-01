//! The job helper (`sleipnir job-helper --dir D [--hub-allow FILE]`, docs/develop/sleipnir.md, "The job helper"): one
//! per attempt, started by job-exec inside the job's own unit and slice, so it lives exactly as long as the job. It
//! owns what the job may use and must never keep:
//!
//! - the job's keys ([`keys`]): `serve` hands them over `D/helper.sock`, the helper holds them in locked memory (no
//!   swap, no core dump: the process is not dumpable) and answers `drgnx-key`'s requests, which come as key streams
//!   of the job's relay (its sidecar's `@drgnx-key`), zeroed at the end;
//! - the job's relay ([`net`], with the `runner` feature), for a networked or keyed job: its sidecar (`drgnx-px`,
//!   started here before the job, whose namespace the job joins), Gleipnir's CONNECT proxy on the relay's streams with
//!   the hub's allow-list (empty for a job without network), never a link-local or cloud metadata address, and the
//!   key streams; a relay that ends before the job ends it `infra: proxy`;
//! - the disk watch ([`disk`]): below the runner folder's floor the job that grew most since its start is stopped,
//!   `infra: disk`.
//!
//! It announces itself with one line on stdout (`ready <pid>`) once its sockets listen (and the sidecar sent its
//! `READY`), and ends when its stdin does:
//! job-exec holds that pipe, so the helper goes with job-exec, and with the job's unit.

pub use crate::linux::disk;
pub mod facts;
pub mod keys;
pub mod label;
#[cfg(feature = "runner")]
pub mod net;
pub mod record;
pub mod recorder;
pub mod reduce;
pub mod tables;

use crate::linux::jobexec::JobExec;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The first word of the line that carries a traced job's recording, on the helper's stdout at its end.
pub const RECORDED: &str = "recorded";

/// What a traced stage's helper holds until the job ends.
enum Recording {
    Live(recorder::Recorder),
    Untraced(forseti::recorded::NoTraceReason),
}

/// The helper's pid, written once it is ready.
pub const PID: &str = "helper.pid";
/// Where the helper's own messages go (never a key's value).
pub const LOG: &str = "helper.log";

/// How the helper was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// The attempt's folder: its `job.json` names the keys, the runner folder and the container.
    pub dir: PathBuf,
    /// The hub's allow-list (`host:port` per line): the job has network through the proxy.
    pub hub_allow: Option<PathBuf>,
    /// How long a key request waits for its key ([`keys::KEY_WAIT`]; shorter only in test builds).
    pub key_wait: Duration,
}

impl Args {
    /// `--dir D [--hub-allow FILE]`, and in test builds `--key-wait-s N`.
    pub fn parse(args: &[&str]) -> villa::Result<Args> {
        let mut a = Args {
            dir: PathBuf::new(),
            hub_allow: None,
            key_wait: keys::KEY_WAIT,
        };
        let mut it = args.iter();
        while let Some(o) = it.next() {
            let mut val = || {
                it.next()
                    .ok_or_else(|| villa::Error::invalid(format!("{o} needs a value")))
            };
            match *o {
                "--dir" => a.dir = PathBuf::from(val()?),
                "--hub-allow" => a.hub_allow = Some(PathBuf::from(val()?)),
                #[cfg(feature = "test-hooks")]
                "--key-wait-s" => {
                    a.key_wait = Duration::from_secs(
                        val()?
                            .parse()
                            .map_err(|_| villa::Error::invalid("--key-wait-s: seconds"))?,
                    )
                }
                other => return Err(villa::Error::invalid(format!("unknown option {other}"))),
            }
        }
        if !a.dir.is_absolute() {
            return Err(villa::Error::invalid("--dir must be absolute"));
        }
        Ok(a)
    }
}

/// No core dump and no ptrace by another process of this user: `PR_SET_DUMPABLE` 0, and `RLIMIT_CORE` 1 (soft and
/// hard): a piped `core_pattern` (systemd-coredump) ignores a limit of 0 but skips a process whose limit is 1, and
/// with `fs.suid_dumpable` 2 a process that isn't dumpable is still dumped there. Its children inherit the limit, so
/// it must be 1 for them too: crun can't raise a hard limit of 0 to the sidecar's `--ulimit core=1`.
pub fn harden() -> io::Result<()> {
    // SAFETY: plain prctl/setrlimit calls with constant arguments
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        let one = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        if libc::setrlimit(libc::RLIMIT_CORE, &one) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(crate) fn say(b: &saman::Blocking, dir: &Path, what: &str) {
    let wrote = eitri::open_append(b, std::path::Path::new(&dir.join(LOG)), Some(0o644))
        .map_err(io::Error::from)
        .and_then(|mut f| writeln!(f, "sleipnir job-helper: {what}"));
    if wrote.is_err() {
        // no log to write to: stderr is the unit's journal
        annall::eline!("sleipnir job-helper: {what}");
    }
}

/// Runs the helper until its stdin ends; the exit status.
pub fn run(b: &saman::Blocking, a: &Args) -> i32 {
    match serve(b, a) {
        Ok(()) => 0,
        Err(e) => {
            say(b, &a.dir, &e);
            annall::eline!("sleipnir job-helper: {e}");
            2
        }
    }
}

fn serve(b: &saman::Blocking, a: &Args) -> Result<(), String> {
    harden().map_err(|e| format!("not dumpable: {e}"))?;
    let spec = JobExec::read(b, &a.dir).map_err(|e| format!("job.json: {e}"))?;
    let h = spec.helper.unwrap_or_default();
    let store = Arc::new(keys::KeyStore::new(h.keys.clone()));
    let hub = keys::bind(b, &a.dir, keys::HELPER_SOCK)
        .map_err(|e| format!("{}: {e}", keys::HELPER_SOCK))?;
    let keyed = !h.keys.is_empty();
    #[cfg(feature = "runner")]
    let relay = match (a.hub_allow.is_some() || keyed, &h.net) {
        (false, _) => None,
        (true, None) => return Err("a networked or keyed job's spec names no sidecar".into()),
        (true, Some(n)) => {
            let allow = match &a.hub_allow {
                Some(f) => {
                    let text = eitri::read_string(b, std::path::Path::new(&f), eitri::SMALL_FILE)
                        .map_err(|e| format!("{}: {e}", f.display()))?;
                    net::allow_list(&text).map_err(|e| e.message().to_string())?
                }
                // a keyed job without network: the relay carries its keys, and its proxy reaches nothing
                None => vec![],
            };
            let keys = keyed.then(|| {
                Arc::new(net::KeyServer {
                    store: store.clone(),
                    dir: a.dir.clone(),
                    wait: a.key_wait,
                }) as Arc<dyn ferja::owner::KeySource>
            });
            Some(
                net::Relay::start(
                    &a.dir,
                    allow,
                    &h.sidecar_argv,
                    &n.sidecar,
                    h.container.clone(),
                    keys,
                )
                .map_err(|e| e.to_string())?,
            )
        }
    };
    #[cfg(not(feature = "runner"))]
    if a.hub_allow.is_some() || keyed {
        return Err(
            "this sleipnir has no relay for a job's network or keys (built without the runner feature)".into(),
        );
    }
    keys::serve_hub(hub, store.clone());
    if !h.root.as_os_str().is_empty() {
        disk::watch(b, h.root.clone(), a.dir.clone(), h.container.clone());
    }
    // a traced stage's recorder listens before the job starts, so that the shim finds its socket
    let recording = match &h.record {
        None => None,
        Some(r) => Some(match r.untraced {
            Some(why) => Recording::Untraced(why),
            None => Recording::Live(
                recorder::Recorder::start(b, &a.dir, r.clone())
                    .map_err(|e| format!("the recorder: {e}"))?,
            ),
        }),
    };
    let pid = std::process::id();
    eitri::replace_file(
        b,
        std::path::Path::new(&a.dir.join(PID)),
        AsRef::<[u8]>::as_ref(&pid.to_string()),
    )
    .map_err(|e| format!("{}: {e}", PID))?;
    annall::cli_out(&format!("ready {pid}")).map_err(|e| format!("the ready line: {e}"))?;
    // the helper lives until its starter lets go of stdin: how the copy ended does not matter
    drop(io::copy(
        &mut io::stdin().lock().take(u64::MAX),
        &mut io::sink(),
    ));
    // the recording ends with the job: its one line goes to job-exec, which puts it into `result.json`
    if let Some(r) = recording {
        let rec = match r {
            Recording::Live(r) => r.finish(b),
            Recording::Untraced(why) => recorder::empty(forseti::recorded::Outcome::Untraced(why)),
        };
        match serde_json::to_string(&rec) {
            Ok(json) => {
                if let Err(e) = annall::cli_out(&format!("{RECORDED} {json}")) {
                    say(b, &a.dir, &format!("the recorded line: {e}"));
                }
            }
            Err(e) => say(b, &a.dir, &format!("the recording: {e}")),
        }
    }
    // the end: the job's container, then its sidecar; the keys are zeroed now, whatever thread still holds the store
    #[cfg(feature = "runner")]
    if let Some(r) = relay {
        r.end();
    }
    store.clear();
    // the socket file goes with the helper; a leftover is removed with the attempt's folder
    drop(eitri::fs::remove_file(b, a.dir.join(keys::HELPER_SOCK)));
    Ok(())
}
