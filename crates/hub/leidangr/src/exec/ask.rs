//! What a job asks for, typed: the one input of the hub's checks of a request (its keys, its placement, its user
//! fields, its time box). `exec/start` builds it from the wire's [`StartParams`]; a check's stage builds it directly, so a
//! stage never goes through the wire's JSON and its bounds.

use super::queue;
use runstav::methods::exec::{ExecKind, JobLane, JobOs, StartParams};
use std::path::PathBuf;

/// A job's request. Every field is what the request set, none a default of the hub's: `Ask::default()` asks for
/// nothing.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    pub argv: Vec<String>,
    /// The folder it runs in.
    pub cwd: Option<PathBuf>,
    /// Seconds before it is ended; none: an hour.
    pub timebox_s: Option<u64>,
    pub no_timebox: bool,
    pub stall_s: Option<u64>,
    pub silent_s: Option<u64>,
    pub kind: Option<ExecKind>,
    /// A container job's image name.
    pub image: Option<String>,
    pub network: bool,
    /// `auto`, `local` or a runner's name.
    pub machine: Option<String>,
    pub heavy: bool,
    pub keys: Vec<String>,
    /// The jobs it needs.
    pub needs: Vec<String>,
    pub local_only: bool,
    pub background: bool,
    pub writes: Vec<String>,
    pub os: Option<JobOs>,
    pub lane: Option<JobLane>,
    pub whole_machine: bool,
    pub priority: Option<u8>,
    pub name: Option<String>,
    pub env: Vec<(String, String)>,
    pub memory_max: Option<String>,
    pub mem_mib: Option<u64>,
    pub nice: Option<i8>,
    pub rows: Option<queue::Suite>,
    pub features: Vec<String>,
    /// [`question_of`] the request; empty when nothing asks the user about it.
    pub question: String,
    /// [`new_start`] of the start that this request is.
    pub start: String,
}

/// The hash of the whole request ASKED: two starts with the same one are the same question to the user.
pub fn question_of(asked: &impl serde::Serialize) -> String {
    use sha2::Digest as _;
    let Ok(bytes) = serde_json::to_vec(asked) else {
        return String::new();
    };
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A name for one start that no other start of this run or of another process has.
pub fn new_start() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}", std::process::id())
}

impl Ask {
    /// The first field only the user may set that this request sets: an agent's job never has its own name, environment or
    /// limits.
    pub fn user_only_field(&self) -> Option<&'static str> {
        if self.name.is_some() {
            Some("name")
        } else if !self.env.is_empty() {
            Some("env")
        } else if self.memory_max.is_some() {
            Some("memory_max")
        } else if self.mem_mib.is_some() {
            Some("mem_mib")
        } else if self.nice.is_some() {
            Some("nice")
        } else if self.no_timebox {
            Some("no_timebox")
        } else {
            None
        }
    }
}

impl From<&StartParams> for Ask {
    fn from(p: &StartParams) -> Ask {
        Ask {
            argv: p.argv.iter().map(|a| a.to_string()).collect(),
            cwd: p.cwd.as_ref().map(|c| PathBuf::from(c.as_str())),
            timebox_s: p.timebox_s,
            no_timebox: p.no_timebox == Some(true),
            stall_s: p.stall_s,
            silent_s: p.silent_s,
            kind: p.kind,
            image: p.image.as_ref().map(|i| i.to_string()),
            network: p.network == Some(true),
            machine: p.machine.as_ref().map(|m| m.as_str().to_string()),
            heavy: p.heavy == Some(true),
            keys: p
                .keys
                .iter()
                .flat_map(|k| k.iter())
                .map(|k| k.to_string())
                .collect(),
            needs: p
                .needs
                .iter()
                .flat_map(|n| n.iter())
                .map(|n| n.as_str().to_string())
                .collect(),
            local_only: p.local_only == Some(true),
            background: p.background == Some(true),
            writes: p
                .writes
                .iter()
                .flat_map(|w| w.iter())
                .map(|w| w.to_string())
                .collect(),
            os: p.os,
            lane: p.lane,
            whole_machine: p.whole_machine == Some(true),
            priority: p.priority,
            name: p.name.as_ref().map(|n| n.to_string()),
            env: p
                .env
                .iter()
                .flat_map(|v| v.iter())
                .map(|v| (v.name.as_str().to_string(), v.value.to_string()))
                .collect(),
            memory_max: p.memory_max.as_ref().map(|m| m.to_string()),
            mem_mib: p.mem_mib,
            nice: p.nice,
            rows: p.rows.as_ref().map(|r| queue::Suite {
                parser: r.parser.to_string(),
                dialect: r.dialect.as_ref().map(|d| d.to_string()),
                listed: r.listed.iter().map(|l| l.to_string()).collect(),
                classes: Default::default(),
            }),
            features: p
                .features
                .iter()
                .flat_map(|f| f.iter())
                .map(|f| f.to_string())
                .collect(),
            question: question_of(p),
            start: new_start(),
        }
    }
}
