//! What the hub keeps with a stage's job ([`PackJob`]), how it reaches the job's spec ([`apply`]), and the readers of the
//! fields a pack entry declares (split out of `check.rs`, which keeps the graph).

use forseti::caches::{CacheSpec, Sharing};
use forseti::passkey::TreeFile;
use forseti::{ArtifactUse, Canon, Derived, Expect, JobSpec, Keep, Kind, Range, Role, Weight};
use serde::{Deserialize, Serialize};

use crate::runners::queue::Suite;

/// What the hub keeps with a stage's job beyond what `exec/start` says: the fields its pack entry declares. It rides in
/// the job's [`crate::runners::queue::Placement`], so a restart starts the same job.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PackJob {
    pub stage: String,
    /// The OS the stage names (`os = "macos"`).
    #[serde(default)]
    pub os: forseti::Os,
    /// The check this job belongs to.
    pub check: String,
    /// What makes two jobs one ([`super::identity`]); empty: never joined, never reused.
    pub identity: String,
    pub role: Role,
    pub fresh: bool,
    pub timing: bool,
    /// `build`, `test`, `check` or `timing`.
    pub kind: String,
    pub derived: Derived,
    pub artifacts: std::sync::Arc<Vec<ArtifactUse>>,
    pub expect: Expect,
    pub outputs: Vec<String>,
    /// The stage's `writes` (globs): the job runs in a private copy of the tree, and its changes to the files these name
    /// come back as a patch ([`crate::runners::returned`]).
    #[serde(default)]
    pub writes: Vec<String>,
    /// The cores the pack asks for (memory is automatic: no maximum in the spec, [`forseti::ceiling::AUTO`]).
    pub cores: Option<(u32, u32)>,
    pub timeout_s: Option<u64>,
    pub features: Vec<String>,
    pub heavy: bool,
    /// The rows a stage reports and how a selection of them is rendered; none: the stage has no rows to select.
    pub suite: Option<Suite>,
    /// The job's own environment (the stage's, then its toolchain's), placeholders unexpanded.
    pub env: Vec<(String, String)>,
    /// The folder the stage runs in, relative to the tree's top.
    pub dir: Option<String>,
    /// The stage keeps a pass record per unit ([`crate::runners::unitcache`]); none: it has no `units` listing.
    pub units: Option<crate::runners::unitcache::UnitCache>,
    /// The stage's `machine`: a runner's name, or `local`; none: anywhere allowed ([`PackJob::pinned`]).
    #[serde(default)]
    pub machine: Option<String>,
    /// The stage's `priority` (`gate`, `author` or `background`; its own, else the project's `[defaults]`), as the pack
    /// wrote it: what a check's request does not name ([`crate::runners::check_priority::resolve`]).
    #[serde(default)]
    pub priority: Option<String>,
    /// The stage's one identity, built once here ([`forseti::stage::StageId`]): what a job of it joins, what a pass of
    /// it is kept under, where it may be placed (its arch).
    #[serde(default)]
    pub stage_id: forseti::stage::StageId,
    /// The frozen tree's key the job runs at: with the identity, where the job sits in the store's pass index.
    #[serde(default)]
    pub tree_key: String,
    /// The stage's `compiles`: stages of one check with the same word compile the same code for the same platform, so when
    /// one of them does not compile the others stop. Empty: the stage stops no other, and no other stops it. Only the hub
    /// reads it, so it is here and not in what a runner gets.
    #[serde(default)]
    pub compiles: String,
    /// The stage's `outputs-from`: the stage of the check whose result this one starts from. The check binds it to that
    /// stage's job when it submits this one ([`forseti::StartFrom`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs_from: Option<String>,
    /// The stage's `may-build`: it may compile over its build's result.
    #[serde(default)]
    pub may_build: bool,
    /// The script of the stage's preset that stops its tool at the first compile (the preset's `fresh-only`), for a stage that
    /// starts from a build and may not compile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_only: Option<String>,
    /// The plain substrings of its preset's `[results] compile-errors` that the last line of a red job's output holds when
    /// the tree does not compile ([`forseti::classify::last_line_says`]).
    #[serde(default)]
    pub compile_errors: Vec<String>,
}

impl PackJob {
    /// Where the stage's `machine` pins its job: the placement's machine.
    pub fn pinned(&self) -> crate::runners::queue::Machine {
        crate::runners::queue::Machine::parse(self.machine.as_deref())
    }
}

pub(super) fn strs(c: &Canon, key: &str) -> Vec<String> {
    match c.get(key) {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

pub(super) fn str_of(c: &Canon, key: &str) -> Option<String> {
    match c.get(key) {
        Some(Canon::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

pub(super) fn pairs_of(c: &Canon, key: &str) -> Vec<(String, String)> {
    match c.get(key) {
        Some(Canon::Plist(kv)) => kv
            .iter()
            .filter_map(|(k, v)| match v {
                Canon::Str(s) => Some((k.clone(), s.clone())),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

pub(super) fn int_pair(c: &Canon, key: &str) -> Option<(u64, u64)> {
    match c.get(key) {
        Some(Canon::List(l)) => match l.as_slice() {
            [Canon::Int(a), Canon::Int(b)] => {
                Some((u64::try_from(*a).ok()?, u64::try_from(*b).ok()?))
            }
            [Canon::Int(a)] => {
                let a = u64::try_from(*a).ok()?;
                Some((a, a))
            }
            _ => None,
        },
        Some(Canon::Int(a)) => {
            let a = u64::try_from(*a).ok()?;
            Some((a, a))
        }
        _ => None,
    }
}

/// A duration in seconds: an integer, or `90s`, `10m`, `2h`.
pub(super) fn seconds(c: &Canon, key: &str) -> Option<u64> {
    match c.get(key)? {
        Canon::Int(n) => u64::try_from(*n).ok(),
        Canon::Str(s) => {
            let (n, unit) = s.split_at(s.trim_end_matches(['s', 'm', 'h', 'd']).len());
            let n: u64 = n.parse().ok()?;
            Some(match unit {
                "" | "s" => n,
                "m" => n * 60,
                "h" => n * 3600,
                "d" => n * 86400,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// `wall-min`: the stage's wall-clock limit in minutes, as seconds.
pub(super) fn wall_min(c: &Canon) -> Option<u64> {
    match c.get("wall-min")? {
        Canon::Int(n) => u64::try_from(*n).ok().filter(|m| *m > 0).map(|m| m * 60),
        _ => None,
    }
}

pub(super) fn steps_of(c: &Canon) -> Vec<Vec<String>> {
    match c.get("steps") {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|s| match s {
                Canon::List(w) => Some(
                    w.iter()
                        .filter_map(|x| match x {
                            Canon::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect(),
                ),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

pub(super) fn keep_of(c: &Canon) -> Option<Keep> {
    let k = c.get("keep")?;
    Some(Keep {
        from: str_of(k, "from")?,
        paths: strs(k, "paths"),
    })
}

/// The caches the entry uses, resolved: where each appears in the container, and the variables pointing the tool at it.
pub(super) fn caches_of(c: &Canon) -> Vec<CacheSpec> {
    let Some(Canon::List(l)) = c.get("caches") else {
        return vec![];
    };
    l.iter()
        .filter_map(|x| {
            let name = str_of(x, "name")?;
            let inside = format!("/cache/{name}");
            let expand = |v: &str| v.replace(&format!("{{cache:{name}}}"), &inside);
            Some(CacheSpec {
                inside: inside.clone(),
                kind: str_of(x, "kind"),
                sharing: str_of(x, "sharing")
                    .and_then(|s| Sharing::parse(&s))
                    .unwrap_or_default(),
                budget_gib: match x.get("budget-gib") {
                    Some(Canon::Int(n)) => u64::try_from(*n).ok(),
                    _ => None,
                },
                env: pairs_of(x, "env")
                    .into_iter()
                    .map(|(k, v)| (k, expand(&v)))
                    .collect(),
                readonly_env: vec![],
                // a pack's cache names no size variable: the stage's preset gives it (`plan_stage`)
                size_env: None,
                stats: x.get("stats").and_then(|s| {
                    Some(forseti::StatsSpec {
                        command: strs(s, "command"),
                        reader: str_of(s, "reader")?,
                    })
                }),
                name,
            })
        })
        .collect()
}

/// The cores a job asks for: the default range is 1 up to the cores the machine can give, so the grant's `cores` and
/// `{jobs}` follow the machine (job-sizing design §5.3); a pack that names a range keeps it. A stage's job and the job that
/// builds an artifact are sized by this one function (proof run ipf8: an artifact's build had the blank spec's one core).
pub(super) fn cores_range(pack: Option<(u32, u32)>) -> Range<u32> {
    match pack {
        Some((min, max)) => Range { min, max },
        None => Range { min: 1, max: 1024 },
    }
}

/// A pack's job as the scheduler runs it: JOB's fields over SPEC (the starter's request keeps its own limits).
pub fn apply(job: &PackJob, spec: &mut JobSpec) {
    spec.name = job.stage.clone();
    // a stage's runs are one history, whatever the folder or the commit
    spec.suite = Some(job.stage.clone());
    spec.role = job.role;
    spec.fresh = job.fresh;
    spec.kind = match job.kind.as_str() {
        "timing" => Kind::Timing,
        "test" => Kind::Test,
        _ => Kind::Check,
    };
    spec.expect = job.expect;
    spec.outputs = job.outputs.clone();
    spec.mem_mib.max = forseti::ceiling::AUTO;
    spec.cores = cores_range(job.cores);
    if let Some(t) = job.timeout_s {
        spec.timeout_s = t;
    }
    spec.features.extend(job.features.iter().cloned());
    // a stage with no `os` leaves the job's own
    if job.os == forseti::Os::Macos {
        spec.os = job.os;
    }
    if job.heavy {
        spec.weight = Weight::Heavy;
    }
    spec.artifacts = job.artifacts.clone();
    let (bucket, stall, silent) = (
        spec.derived.tree_bucket,
        spec.derived.stall_s,
        spec.derived.silent_s,
    );
    spec.derived = job.derived.clone();
    spec.derived.tree_bucket = bucket;
    spec.derived.stall_s = job.derived.stall_s.or(stall);
    spec.derived.silent_s = job.derived.silent_s.or(silent);
    // a debug job runs once, for the session that asked, on a runner that serves its stream
    if spec.derived.debug.is_some() {
        spec.restartable = false;
        spec.features.push(hofr::FEATURE_DEBUG_STREAM.into());
    }
    // a `locked` cache is held by one job at a time: its folder is the job's `state`
    spec.state.extend(forseti::caches::locked_state(
        &spec.project.0,
        spec.role,
        &job.derived.caches,
    ));
}

/// The recorder's settings of a stage that names `trace = true` (recorded keys): the facts it names and the tables of
/// its preset (TABLES). None: the stage is not traced, or its preset has no `[trace]` table (the pack reader refuses that).
/// A timing stage is never traced.
pub(super) fn trace_spec(
    canon: &Canon,
    tables: Option<&forseti::recorded::TraceTables>,
    timing: bool,
) -> Option<forseti::recorded::TraceSpec> {
    if timing || !matches!(canon.get("trace"), Some(Canon::Bool(true))) {
        return None;
    }
    let tables = tables?.clone();
    let mut facts: Vec<forseti::recorded::Fact> = strs(canon, "facts")
        .iter()
        .filter_map(|w| forseti::recorded::Fact::from_word(w))
        .collect();
    facts.sort();
    facts.dedup();
    Some(forseti::recorded::TraceSpec { facts, tables })
}

/// The key of the result that a job of STAGE_ID with DERIVED leaves over the tree FILES; empty for one with no pooled output.
pub(super) fn result_key(
    derived: &Derived,
    stage_id: &forseti::stage::StageId,
    files: &[TreeFile],
) -> String {
    match derived.outputs.is_empty() || derived.unpooled {
        true => String::new(),
        false => stage_id.whole_key(files),
    }
}

/// The `fresh-only` script of E's preset, for a stage that starts from a build and may not compile.
pub(super) fn stop_script(e: &vordr::jobs::Entry) -> Option<String> {
    let may_not_compile = e.outputs_from.is_some() && !e.may_build;
    let preset = e.preset.as_deref().filter(|_| may_not_compile)?;
    vordr::preset::builtin(preset)?.fresh_only
}

#[cfg(test)]
mod tests {
    mod rk;
}
