//! The `nested-containers` feature (the nested-containers design, `docs/guide/runners.md`): whether this runner may offer
//! it, from facts its probe reads, and the one owned set of `podman run` arguments that a job with it gets. Pure: the
//! readers of the facts are the probe's.

/// The capabilities a job with `nested-containers` gets, each only inside its own user namespace (the job is a container
/// of the runner user's rootless podman, so none reaches the initial one): SETUID and SETGID write a child's many-id
/// map, SETFCAP maps its id 0, SYS_ADMIN mounts in its own mount namespace, NET_ADMIN makes a bridge in its own network
/// namespace (no uplink), CHOWN, DAC_OVERRIDE and FOWNER unpack image layers with their owners, SYS_CHROOT lets its
/// podman unpack a layer in a chroot of the layer folder (proof b14-fleet4; the user's grant of 2026-12-21), SETPCAP lets
/// its crun drop capabilities from a container's bounding set (run r-fleet3; the user's grant of 2026-12-22; it also
/// permits to add one from the bounding set to the inheritable set and to change the securebits, capabilities(7), and
/// never to add to the bounding set), KILL stops what it started. The one owner of these arguments; `no-new-privileges`
/// and the default seccomp profile stay.
pub const NESTED_ARGS: [&str; 1] = [
    "--cap-add=CHOWN,DAC_OVERRIDE,FOWNER,SETUID,SETGID,SETFCAP,SETPCAP,SYS_ADMIN,NET_ADMIN,KILL,SYS_CHROOT",
];

/// In place of `--userns=keep-id`: podman's default rootless map with id 0 as the job's user, so id 0 in the job is the
/// runner's user on the host (keep-id maps id 0 to a subuid) and what the job writes keeps the runner user's owner.
pub const NESTED_USER: &str = "--user=0:0";

/// The probe's fact when the runner offers the feature.
pub const FACT: &str = "nested-containers";

/// The prefix of the probe's fact when it does not; a word after it says why.
pub const FACT_NO: &str = "nested-containers-no:";

/// The oldest kernel whose user namespaces mount overlayfs with SELinux (5.11 added it; 5.13 fixed it for SELinux).
pub const MIN_KERNEL: (u32, u32) = (5, 13);

/// The fewest ids the runner's user must have in `/etc/subuid` and `/etc/subgid`: a fake runner's users and its own
/// nested rootless podman live in them.
pub const MIN_IDS: u64 = 65536;

/// What the probe read for the feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedFacts {
    /// The runner's effective user id (0: a rootful podman, never offered).
    pub euid: u32,
    /// `/sys/fs/cgroup` is cgroup v2.
    pub cgroup2: bool,
    /// `/proc/sys/user/max_user_namespaces`.
    pub max_user_namespaces: u64,
    /// `/proc/sys/kernel/apparmor_restrict_unprivileged_userns` is 1.
    pub apparmor_restricts: bool,
    /// The ids the runner's user has in both `/etc/subuid` and `/etc/subgid` (the smaller count).
    pub sub_ids: u64,
    /// The kernel release's major and minor (none when it does not read).
    pub kernel: Option<(u32, u32)>,
    /// The owner's `nested-containers = "off"` under `[features]` of `runner.conf`.
    pub owner_off: bool,
    /// The file system of the runner folder mounts an overlay: what such a job gets read-only is a view that is one
    /// ([`super::roviews`]), and there is no other way that the job cannot make writable.
    pub overlay: bool,
}

/// Why a runner with FACTS does not offer the feature: one word, or none when it offers it. The first failing check
/// wins, in this order: off, root, cgroup-v1, userns, apparmor, subuid, kernel, overlay.
pub fn refusal(facts: &NestedFacts) -> Option<&'static str> {
    let checks = [
        (facts.owner_off, "off"),
        (facts.euid == 0, "root"),
        (!facts.cgroup2, "cgroup-v1"),
        (facts.max_user_namespaces == 0, "userns"),
        (facts.apparmor_restricts, "apparmor"),
        (facts.sub_ids < MIN_IDS, "subuid"),
        (facts.kernel.is_none_or(|k| k < MIN_KERNEL), "kernel"),
        (!facts.overlay, "overlay"),
    ];
    checks
        .iter()
        .find(|(fails, _)| *fails)
        .map(|(_, word)| *word)
}

/// The probe's fact for FACTS: [`FACT`], or [`FACT_NO`] and the word.
pub fn fact(facts: &NestedFacts) -> String {
    match refusal(facts) {
        None => FACT.to_string(),
        Some(word) => format!("{FACT_NO}{word}"),
    }
}

/// The owner's `nested-containers = "off"` under `[features]` of the runner.conf TEXT (a TOML subset: the last such line
/// wins; anything else is ignored).
pub fn owner_off(text: &str) -> bool {
    let mut inside = false;
    let mut off = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[features]";
        } else if inside
            && let Some(v) = line
                .strip_prefix(FACT)
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('='))
        {
            off = v.trim().trim_matches('"') == "off";
        }
    }
    off
}

/// The ids that the `/etc/subuid`-shaped TEXT gives the user NAME or the id UID (`name:start:count` lines; the sum). A
/// line that does not read counts nothing.
pub fn sub_ids(text: &str, name: &str, uid: u32) -> u64 {
    let uid = uid.to_string();
    text.lines()
        .filter_map(|l| {
            let mut f = l.trim().split(':');
            let (who, start, count) = (f.next()?, f.next()?, f.next()?);
            if f.next().is_some() || (who != name && who != uid) {
                return None;
            }
            start.parse::<u64>().ok()?;
            count.parse::<u64>().ok()
        })
        .sum()
}

/// The major and minor of the kernel release RELEASE (`7.3.6-300.fc45.x86_64` is 7.3).
pub fn kernel(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.split(['.', '-']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

#[cfg(test)]
mod tests;
