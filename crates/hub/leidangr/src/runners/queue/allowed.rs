//! What a job needs that its project's allow-lists lack: the `host`, `net` and `image` entries, each typed
//! ([`forseti::AllowNeed`]) with the command that adds it.

use super::*;
use crate::runners::netid;

/// What PROJECT's CLASS list in ALLOW lacks: VALUE, said by TEXT, and that the list cannot be read when it is so.
fn need(
    allow: &super::super::allow::Allow,
    project: &ProjectId,
    class: &str,
    value: &str,
    text: String,
) -> forseti::AllowNeed {
    forseti::AllowNeed {
        project: project.to_string(),
        class: class.into(),
        value: value.into(),
        text: words::with_lost(text, allow.lost(project, class).as_deref()),
    }
}

/// What a project's `host` allow-list holds for the stage SPEC runs: its name and a hash of its command, so a stage
/// whose command changed (a pull request's) is not the one the user allowed.
pub fn host_value(spec: &JobSpec) -> String {
    let hash = forseti::passkey::entry_hash(&format!("{:?}|{:?}", spec.command, spec.derived.env));
    format!("{}@{}", spec.name, &hash[..hash.len().min(12)])
}

/// What a project's `net` allow-list holds for the networked entry of SPEC when the entry is new or changed from the
/// base's: `NAME@HASH` ([`netid::value`] of [`forseti::Derived::net_hash`]), so neither a changed entry nor a changed script
/// of it is the one the user allowed.
pub fn net_value(spec: &JobSpec) -> String {
    netid::value(entry_of(spec), &spec.derived.net_hash)
}

/// The name of the pack's entry that SPEC runs: its stage, or its artifact for a build.
fn entry_of(spec: &JobSpec) -> &str {
    let build = spec.derived.build.as_ref();
    build.map_or(spec.name.as_str(), |b| b.name.as_str())
}

/// The entries (one each) for what a networked job's project has not allowed: each host of the job that no entry of
/// the project's `net` list covers, and the job's own `NAME@HASH` when its entry is new or changed from the base's.
fn net_wait(allow: &super::super::allow::Allow, spec: &JobSpec) -> Vec<forseti::AllowNeed> {
    let d = &spec.derived;
    if d.hosts.is_empty() {
        return vec![];
    }
    let project = &spec.project;
    let need = |value: &str, text: String| need(allow, project, "net", value, text);
    let mut needs = vec![];
    for h in &d.hosts {
        let covered = gleipnir::net::host::parse_allow(h)
            .is_ok_and(|e| allow.net_entries(project).iter().any(|l| l.covers(&e)));
        if !covered {
            needs.push(need(
                h,
                format!(
                    "it reaches {h}, which {project} does not allow: `ratatoskr jobs allow {project} net {h}`"
                ),
            ));
        }
    }
    if !d.net_hash.is_empty() && d.net_base.as_deref() != Some(d.net_hash.as_str()) {
        let value = net_value(spec);
        if !allow.allowed(project, "net", &value) {
            let name = entry_of(spec);
            let last = allow.entry_allowed(project, name);
            needs.push(need(
                &value,
                format!(
                    "its entry `{name}` {}; it reaches {}: `ratatoskr jobs allow {project} net {value}`",
                    netid::says(&d.net_hash, d.net_base.as_deref(), last),
                    d.hosts.join(", "),
                ),
            ));
        }
    }
    needs
}

impl Placement {
    /// The image that the `start` of a job of SPEC names: the one of the job's key ([`JobSpec::image_digest`]) by its
    /// reference, and [`Placement::image`] when the key names none. A digest with no reference gives none: the runner
    /// refuses the start, and no other image stands in.
    pub fn image_of(&self, spec: &JobSpec) -> Option<&str> {
        match spec.image_digest() {
            Some(d) => self.images.get(d).map(String::as_str),
            None => self.image.as_deref(),
        }
    }
}

/// The entry for the image that the job of SPEC, placed as PLACE says, needs and its project's `image` list lacks: the
/// digest it pulls (an index entry allows the platforms it lists), or the one its own container runs in. The user's own
/// `runners.image` needs no entry: the setting allows it.
fn image_wait(
    allow: &super::super::allow::Allow,
    spec: &JobSpec,
    place: &Placement,
) -> Option<forseti::AllowNeed> {
    let project = &spec.project;
    let build = spec.derived.build.as_ref();
    let (digest, index, says) = if let Some(pull) = build.and_then(|b| b.image.as_ref()) {
        let digest = pull.digest.as_deref()?;
        let says = format!("it pulls {digest} from {}", pull.repo);
        (digest, pull.index.as_deref(), says)
    } else {
        let digest = spec.image_digest()?;
        let image = place.image_of(spec).unwrap_or(digest);
        if place.image.as_deref() == Some(image) {
            return None;
        }
        let who = build.map_or_else(
            || format!("the stage {}", spec.name),
            |b| format!("the artifact {}", b.name),
        );
        (digest, None, format!("{who} runs in the image {image}"))
    };
    (!allow.image_allowed(project, digest, index)).then(|| {
        let command = format!("ratatoskr jobs allow {project} image {digest}");
        let any = super::super::allow::any_image_way(&command, digest).unwrap_or_default();
        let text = format!("{says}, which {project} does not allow: `{command}`, {any}");
        need(allow, project, "image", digest, text)
    })
}

/// Why JOB, placed as PLACE says, may not be placed for its project's allow-lists, with the command that allows each entry:
/// its `host` command, the hosts it reaches, and the image it pulls or runs in.
pub(super) fn not_allowed(
    allow: &super::super::allow::Allow,
    job: &Job,
    place: &Placement,
) -> Option<WaitReason> {
    // a `host` stage runs on the machine, not in a container: only where its project allows that stage
    // the allowed value is the stage's name and a hash of its command, so a change of the command (a branch's) is not
    // what the user allowed
    if job.spec.derived.host {
        let value = host_value(&job.spec);
        if !allow.allowed(&job.spec.project, "host", &value) {
            let project = &job.spec.project;
            let text = format!(
                "it runs on the host, which {project} does not allow for the stage {} as it is now: `ratatoskr jobs allow {project} host {value}`",
                job.spec.name
            );
            return Some(WaitReason::NotAllowed(vec![need(
                allow, project, "host", &value, text,
            )]));
        }
    }
    // all that lacks at once: one round for the user
    let mut needs = net_wait(allow, &job.spec);
    needs.extend(image_wait(allow, &job.spec, place));
    (!needs.is_empty()).then_some(WaitReason::NotAllowed(needs))
}
