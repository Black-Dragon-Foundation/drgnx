//! The one way from an attempt's [`LaunchReq`] to its container: what the machine gives each container ([`Given`]), the
//! attempt's plan ([`plan`]) and the container's request ([`request`]). The job, its units listing and the fake platform
//! all come here, so what one of them refuses, the others refuse too (`docs/develop/sleipnir.md`, "Platforms").

use super::LaunchReq;
use super::artifacts::{self, Plan, Run};
use forseti::JobSpec;
use jord::linux::podman::{
    self, ContainerReq, Feature, KeyMounts, Overlay, RunnerArgs, RunnerMounts,
};
use std::path::{Path, PathBuf};

/// What a machine gives each container of its attempts, whatever the container runs.
pub(super) struct Given<'a> {
    pub prefix: &'a str,
    pub hub_id: &'a str,
    /// The opt-in features the user allowed here, per project.
    pub features: &'a [(String, Feature)],
    pub kvm_projects: &'a [String],
    pub build_net_off: bool,
    /// The machine offers `nested-containers` now.
    pub nested: bool,
    pub fs_matrix: Option<PathBuf>,
    pub installed_bundle: Option<PathBuf>,
}

impl Given<'_> {
    /// The runner arguments of REQ's containers in SLICE.
    pub fn args(&self, req: &LaunchReq, slice: &str) -> RunnerArgs {
        RunnerArgs {
            own: req.env.clone(),
            allowed: podman::allowed_for(
                req.meta.spec.project.as_str(),
                self.features,
                self.kvm_projects,
                self.build_net_off,
                self.nested,
            ),
            fs_matrix: self.fs_matrix.clone(),
            installed_bundle: self.installed_bundle.clone(),
            ..RunnerArgs::runner(self.prefix, self.hub_id, slice)
        }
    }
}

/// The plan of SPEC, the job's own or [`beside_spec`]'s, for REQ's attempt under the runner folder ROOT.
pub(super) fn plan(
    b: &saman::Blocking,
    root: &Path,
    req: &LaunchReq,
    spec: &JobSpec,
    ra: &RunnerArgs,
) -> villa::Result<Plan> {
    let r = &req.meta.r;
    let at = artifacts::Attempt {
        id: &format!("{}.{}", r.job, r.attempt),
        pooled: &req.pooled,
        jobs: req.meta.jobs,
        layers: req.layers,
    };
    artifacts::prepare(b, root, &req.dir, &req.src, spec, &at, ra)
}

/// REQ's job with ARGV as its command and no keys: what runs beside the job in its container (the units listing).
pub(super) fn beside_spec(req: &LaunchReq, argv: &[String]) -> JobSpec {
    let mut spec = req.meta.spec.clone();
    spec.command = argv.to_vec();
    spec.keys = vec![];
    spec
}

/// The keys of SPEC's job as `(key name, variable)`: those that PLAN's environment names, else each by its own name.
pub(super) fn key_vars(spec: &JobSpec, plan: &Plan) -> Vec<(String, String)> {
    match plan {
        Plan::Run(r) if !r.key_vars.is_empty() => r.key_vars.clone(),
        _ => spec.keys.iter().map(|k| (k.clone(), k.clone())).collect(),
    }
}

/// The folder of the source that REQ's command runs in (empty: the source itself).
pub(super) fn subdir(req: &LaunchReq) -> PathBuf {
    let cwd = &req.meta.spec.cwd;
    if cwd == Path::new(".") {
        PathBuf::new()
    } else {
        cwd.clone()
    }
}

/// What sets one container of an attempt apart from another.
pub(super) enum What {
    /// The job's own: its features, the network when it was granted, its keys, and its layer over the tree (none: it
    /// writes the tree itself).
    Job {
        net: bool,
        keys: Option<KeyMounts>,
        overlay: Option<Overlay>,
    },
    /// A command beside the job: no features, no network, no keys, and a layer of its own for what it writes in the tree
    /// (none: it writes the attempt's own tree, which the job then finds).
    Beside { overlay: Option<Overlay> },
}

/// The container that runs RUN for REQ's attempt as WHAT. With no layer it writes the source itself, which is then the
/// attempt's own.
pub(super) fn request(req: &LaunchReq, run: &Run, what: What) -> ContainerReq {
    let spec = &req.meta.spec;
    let (features, net, keys, overlay) = match what {
        What::Job { net, keys, overlay } => {
            let features = spec.features.iter().filter_map(|f| Feature::parse(f));
            (features.collect(), net, keys, overlay)
        }
        What::Beside { overlay } => (vec![], false, None, overlay),
    };
    ContainerReq {
        features,
        image: run.image.clone(),
        argv: run.argv.clone(),
        worktree: req.src.clone(),
        subdir: subdir(req),
        job: req.meta.r.run_id(),
        net,
        keys,
        runner: Some(RunnerMounts {
            writes_tree: overlay.is_none(),
            overlay,
            outputs: run.outputs.clone(),
            caches: run.caches.clone(),
            git_ro: req.git_ro.clone(),
            jobserver: req.jobserver.clone(),
            trace: None,
            uses: run.uses.clone(),
            out: run.out.clone(),
            env: run.env.clone(),
        }),
    }
}

/// The podman command of REQ's container on a machine that is not there (the fake platform's): the job's, or the one that
/// runs BESIDE next to it. It is made from the same parts as the real one, so it is refused where that is refused. The
/// machine gives every opt-in that the job asks for. None: the attempt has no container (a host stage), or it needs an
/// artifact, and the fake has no artifact store.
#[cfg(any(test, feature = "fake-platform"))]
pub(super) fn dry(
    b: &saman::Blocking,
    req: &LaunchReq,
    beside: Option<&[String]>,
) -> villa::Result<Option<Vec<String>>> {
    let own = &req.meta.spec;
    if !own.artifacts.is_empty()
        || own.derived.build.is_some()
        || artifacts::canary_on_host(own, req.image.as_deref()).is_some()
    {
        return Ok(None);
    }
    // `<root>/jobs/<attempt>`
    let root = req.dir.ancestors().nth(2).unwrap_or(&req.dir);
    let project = own.project.as_str().to_string();
    let features: Vec<(String, Feature)> = own
        .features
        .iter()
        .filter_map(|f| Feature::parse(f))
        .map(|f| (project.clone(), f))
        .collect();
    let given = Given {
        prefix: "fake",
        hub_id: "hub",
        features: &features,
        kvm_projects: &[project],
        build_net_off: false,
        nested: true,
        fs_matrix: Some(root.join("fs-matrix")),
        installed_bundle: Some(root.join("bundle")),
    };
    let mut ra = given.args(req, "job.slice");
    ra.render_node = Some("/dev/dri/renderD128".into());
    ra.views = Some(req.dir.join("ro"));
    let spec = beside.map_or_else(|| own.clone(), |argv| beside_spec(req, argv));
    let plan = plan(b, root, req, &spec, &ra)?;
    let Plan::Run(run) = &plan else {
        return Ok(None);
    };
    let id = req.meta.r.run_id();
    let its = image(req.image.as_deref(), &run.image)?;
    let mut caps = super::linux::job_caps(req.guard_mib, its, req.pins.clone());
    let what = match beside {
        Some(_) => What::Beside {
            overlay: req
                .layers
                .then(|| jord::linux::overlay::at(&req.dir, "units")),
        },
        None => {
            let keys = (!spec.keys.is_empty()).then(|| KeyMounts {
                helper: req.dir.join(podman::KEY_NAME),
                vars: key_vars(&spec, &plan),
            });
            let net = !req.net_hosts.is_empty();
            if net || keys.is_some() {
                let names =
                    podman::net_names(&ra, &id).map_err(|r| villa::Error::invalid(r.message))?;
                caps.proxy = Some(podman::JobNet {
                    sidecar: names.sidecar,
                });
            }
            let overlay = (!req.own_tree()).then(|| jord::linux::overlay::at(&req.dir, "tree"));
            What::Job { net, keys, overlay }
        }
    };
    let creq = request(req, run, what);
    let words = podman::argv(&creq, &caps, &ra).map_err(podman::Refusal::into_error)?;
    let words = words.iter().map(|w| w.to_string_lossy().into_owned());
    Ok(Some(words.collect()))
}

/// The image of a container job: the image artifact that is its toolchain (OWN names one by its id), else the image that
/// its `start` names, or the refusal of a job that has none.
pub(super) fn image(image: Option<&str>, own: &podman::ImageRef) -> villa::Result<String> {
    if let podman::ImageRef::Id { id, .. } = own {
        return Ok(id.clone());
    }
    image
        .map(str::to_string)
        .ok_or_else(|| villa::Error::invalid("a runner job is a container job: it needs an image"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use podman::ImageRef;

    // [D] pure: a job whose toolchain is an image artifact runs in that image, so it needs no image of the machine's
    // settings, and one that is set is not its image; any other job needs the one that its start names
    #[test]
    fn an_image_artifact_is_the_jobs_image_whatever_the_settings_name() {
        let artifact = ImageRef::Id {
            id: "sha256:0a1b".into(),
            key: forseti::ArtifactKey("k".into()),
            label: Some("k".into()),
        };
        let set = Some("registry.example/own@sha256:9f");
        assert_eq!(image(None, &artifact).ok().as_deref(), Some("sha256:0a1b"));
        assert_eq!(image(set, &artifact).ok().as_deref(), Some("sha256:0a1b"));
        assert_eq!(image(set, &"job".into()).ok().as_deref(), set);
        assert!(image(None, &"job".into()).is_err());
    }
}
