//! What a runner's own configuration says about the features of its jobs: which a project may use
//! ([`allowed_for`]), the projects that may have `/dev/kvm` ([`kvm_projects`]) and the file-system matrix
//! ([`fs_matrix`]). Moved out of `podman` for its size.

use super::{Feature, PathBuf};

/// What a runner allows a job of PROJECT: the hub's `--feature` rows for PROJECT or for every project (`*`, a `mine`
/// runner's `kvm` fact), except that a `kvm` row for PROJECT alone also needs the runner's own opt-in, `KVM_PROJECTS`
/// (its `runner.conf`, [`kvm_projects`]): a shared or my-cloud machine's owner says which projects may have `/dev/kvm`.
/// BUILD_NET_OFF (the same file's `build-net = "off"`) drops `build-net` whatever the rows say. `nested-containers`
/// needs a row for PROJECT itself (never `*`) and NESTED, this runner's own offer ([`super::nested::refusal`] none).
/// `fuse` needs a row for PROJECT itself (never `*`).
pub fn allowed_for(
    project: &str,
    rows: &[(String, Feature)],
    kvm_projects: &[String],
    build_net_off: bool,
    nested: bool,
) -> Vec<Feature> {
    let mut out: Vec<Feature> = vec![];
    for (p, f) in rows {
        let ok = match (p.as_str(), f) {
            (_, Feature::BuildNet) if build_net_off => false,
            (p, Feature::NestedContainers) => nested && p == project,
            (p, Feature::Fuse) => p == project,
            ("*", _) => true,
            (p, Feature::Kvm) => p == project && kvm_projects.iter().any(|k| k == project),
            (p, _) => p == project,
        };
        if ok && !out.contains(f) {
            out.push(*f);
        }
    }
    out
}

/// The projects a runner's own config lets use `/dev/kvm`: the `kvm = ["a", "b"]` line under `[features]` of its
/// `runner.conf`. Only that one shape is read (a TOML subset); anything else is ignored.
pub fn kvm_projects(text: &str) -> Vec<String> {
    let mut in_features = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_features = line == "[features]";
        } else if in_features
            && let Some(list) = line
                .strip_prefix("kvm")
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('='))
                .map(str::trim)
                .and_then(|r| r.strip_prefix('['))
                .and_then(|r| r.strip_suffix(']'))
        {
            return list
                .split(',')
                .map(|p| p.trim().trim_matches('"'))
                .filter(|p| {
                    !p.is_empty()
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
                .map(str::to_string)
                .collect();
        }
    }
    vec![]
}

/// The folder of the file-system matrix: the `fs-matrix = "/abs/path"` line under `[features]` of a runner's
/// `runner.conf` (only that shape is read). A path with a character a mount option cannot carry is ignored.
pub fn fs_matrix(text: &str) -> Option<PathBuf> {
    let mut in_features = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_features = line == "[features]";
        } else if in_features
            && let Some(v) = line
                .strip_prefix("fs-matrix")
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('='))
                .map(|r| r.trim().trim_matches('"'))
        {
            let ok = v.starts_with('/')
                && !v.contains(['"', ',', ':', ' ', '\\'])
                && !v.split('/').any(|c| c == "..");
            return ok.then(|| PathBuf::from(v));
        }
    }
    None
}
