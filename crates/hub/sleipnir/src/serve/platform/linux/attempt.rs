//! Commands that run in an attempt's own container without being the job: the units listing, the build phase of an
//! output-keyed stage, and the programs' hash (`docs/develop/sleipnir.md`, "The units round trip"); and the mount classes
//! of that container for the view table.

use super::{LinuxPlatform, run};
use crate::linux::podman::{
    self, BUILD_CACHE_INSIDE, ContainerReq, FS_MATRIX_INSIDE, GATE_CACHE_INSIDE, GIT_DIR_INSIDE,
    INSTALLED_BUNDLE_INSIDE, JOBSERVER_INSIDE, OUT_INSIDE, RunnerArgs, RunnerMounts, WORK,
};
use crate::serve::platform::LaunchReq;
use crate::viewtable::MountClasses;
use draugr::Output;
use std::path::{Path, PathBuf};
use std::time::Duration;

impl LinuxPlatform {
    /// The runner arguments and the plan of REQ's attempt with its command replaced by ARGV (no keys).
    fn plan_for(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<(RunnerArgs, crate::serve::platform::artifacts::Plan)> {
        let meta = &req.meta;
        let mut m = meta.clone();
        m.spec.command = argv.to_vec();
        m.spec.keys = vec![];
        let mut ra = RunnerArgs::runner(&self.prefix, &self.hub_id, "job.slice");
        ra.allowed = podman::allowed_for(
            meta.spec.project.as_str(),
            &self.features,
            &self.kvm_projects,
            self.build_net_off,
            self.nested_offered(b),
        );
        ra.fs_matrix = self.fs_matrix.clone();
        ra.installed_bundle = self.installed_bundle();
        let plan = crate::serve::platform::artifacts::prepare(
            b,
            &self.root,
            &req.dir,
            &req.src,
            &m.spec,
            &crate::serve::platform::artifacts::Attempt {
                id: &format!("{}.{}", meta.r.job, meta.r.attempt),
                pooled: &req.pooled,
                jobs: meta.jobs,
            },
            &ra,
        )?;
        Ok((ra, plan))
    }

    /// ARGV in the attempt's own container (its image, source, caches and outputs; no keys, no network), to completion;
    /// its output. A host stage runs it in its folder. It is killed when it makes no progress for LIMIT.
    pub(super) fn in_attempt(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
        limit: Duration,
    ) -> villa::Result<Output> {
        let (dir, meta) = (req.dir.as_path(), &req.meta);
        // the listing's container is the attempt's (its run id): never another attempt's of the job
        let run_id = meta.r.run_id();
        let (ra, plan) = self.plan_for(b, req, argv)?;
        match &plan {
            crate::serve::platform::artifacts::Plan::Host { argv, env, cwd } => {
                let (Some(program), rest) = (argv.first(), argv.get(1..).unwrap_or_default())
                else {
                    return Err(villa::Error::invalid("the units command is empty"));
                };
                let env: Vec<(&str, &str)> =
                    env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                match cwd {
                    Some(c) => {
                        let mut args = vec![
                            "-c".to_string(),
                            "cd \"$1\" && shift && exec \"$@\"".to_string(),
                            "sh".to_string(),
                            c.display().to_string(),
                            program.clone(),
                        ];
                        args.extend(rest.iter().cloned());
                        run::limited(b, Path::new("sh"), &args, &env, limit)
                    }
                    None => run::limited(b, Path::new(program), rest, &env, limit),
                }
            }
            crate::serve::platform::artifacts::Plan::Run(r) => {
                let Some(image) = req.image.clone() else {
                    return Err(villa::Error::invalid(
                        "a runner job is a container job: it needs an image",
                    ));
                };
                let caps = super::job_caps(req.guard_mib, image, req.pins.clone());
                // the command writes its tree as the stage does (`cargo metadata` may make a lock): its own layer
                let units_layer = crate::linux::overlay::make(b, dir, "units")?;
                let creq = ContainerReq {
                    features: vec![],
                    image: r.image.clone(),
                    argv: r.argv.clone(),
                    worktree: req.src.to_path_buf(),
                    subdir: if meta.spec.cwd == Path::new(".") {
                        PathBuf::new()
                    } else {
                        meta.spec.cwd.clone()
                    },
                    job: run_id.clone(),
                    net: false,
                    keys: None,
                    runner: Some(RunnerMounts {
                        writes_tree: false,
                        overlay: Some(units_layer.clone()),
                        outputs: r.outputs.clone(),
                        caches: r.caches.clone(),
                        git_ro: req.git_ro.clone(),
                        jobserver: req.jobserver.clone(),
                        trace: None,
                        uses: r.uses.clone(),
                        out: r.out.clone(),
                        env: r.env.clone(),
                    }),
                };
                let mut args = vec![];
                for a in
                    podman::argv(&creq, &caps, &ra).map_err(|r| villa::Error::invalid(r.message))?
                {
                    args.push(
                        a.into_string()
                            .map_err(|_| villa::Error::invalid("a podman argument is not UTF-8"))?,
                    );
                }
                let name = podman::name_of(&ra.name_prefix, &run_id)
                    .map_err(|r| villa::Error::invalid(r.message))?;
                // its layer is the runner's own mount: the container is made, the layer mounted with its label, and
                // started; the layer is unmounted when it has ended
                let mounts = podman::own_mounts(&creq);
                let out = if mounts.is_empty() {
                    run::limited(b, Path::new("podman"), &args, &[], limit)
                } else {
                    let out = crate::linux::ownmount::create_and_mount(b, &args, &[], &mounts)
                        .and_then(|id| {
                            run::limited(b, Path::new("podman"), &["start", "-a", &id], &[], limit)
                        });
                    crate::linux::ownmount::unmount_all(b, &mounts);
                    out
                };
                // the command's container is gone before the job's own starts under the same name
                if let Err(e) = run::limited(
                    b,
                    Path::new("podman"),
                    &["rm", "-f", &name],
                    &[],
                    run::SYSTEMCTL_LIMIT,
                ) {
                    annall::eline!("sleipnir serve: the units container {name}: {e}");
                }
                crate::linux::overlay::remove(b, &units_layer);
                out
            }
        }
    }

    /// The mount points of REQ's container by class, as the view's table needs them: the tree, the first output (the
    /// folder that the programs' paths are relative to), the git folders, and the mounts that no key holds. None: a host
    /// stage has no container.
    pub(super) fn classes_of(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
    ) -> villa::Result<Option<MountClasses>> {
        let (ra, plan) = self.plan_for(b, req, &req.meta.spec.command)?;
        let crate::serve::platform::artifacts::Plan::Run(r) = &plan else {
            return Ok(None);
        };
        let Some(first) = r.outputs.first() else {
            return Ok(None);
        };
        let mut hidden: Vec<String> = r.outputs.iter().skip(1).map(|o| o.inside.clone()).collect();
        for c in &r.caches {
            hidden.push(c.inside.clone());
            if c.gate_ro.is_some() {
                hidden.push(GATE_CACHE_INSIDE.into());
            }
        }
        if req.jobserver.is_some() {
            hidden.push(JOBSERVER_INSIDE.into());
        }
        if r.out.is_some() {
            hidden.push(OUT_INSIDE.into());
        }
        if ra.fs_matrix.is_some() {
            hidden.push(FS_MATRIX_INSIDE.into());
        }
        if ra.installed_bundle.is_some() {
            hidden.push(INSTALLED_BUNDLE_INSIDE.into());
        }
        if r.outputs.iter().any(|o| o.inside == BUILD_CACHE_INSIDE) {
            hidden.push(BUILD_CACHE_INSIDE.into());
        }
        hidden.sort();
        hidden.dedup();
        let git = if req.git_ro.is_some() {
            vec![
                GIT_DIR_INSIDE.into(),
                crate::gitro::GIT_OBJECTS_INSIDE.into(),
            ]
        } else {
            vec![]
        };
        Ok(Some(MountClasses {
            tree: WORK.into(),
            out_root: first.inside.clone(),
            git,
            hidden,
            scratch: vec!["/tmp".into(), "/dev/shm".into()],
            skip_args: vec![],
        }))
    }
}
