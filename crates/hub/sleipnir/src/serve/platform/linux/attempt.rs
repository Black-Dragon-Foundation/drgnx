//! Commands that run in an attempt's own container without being the job: the units listing, the build phase of an
//! output-keyed stage, and the programs' hash (`docs/develop/sleipnir.md`, "The units round trip"); and the mount classes
//! of that container for the view table.

use super::{LinuxPlatform, run};
use crate::serve::platform::{LaunchReq, container};
use draugr::Output;
use jord::linux::podman::{
    self, BUILD_CACHE_INSIDE, FS_MATRIX_INSIDE, GATE_CACHE_INSIDE, GIT_DIR_INSIDE,
    INSTALLED_BUNDLE_INSIDE, JOBSERVER_INSIDE, OUT_INSIDE, RunnerArgs, WORK,
};
use jord::viewtable::MountClasses;
use std::path::Path;
use std::time::Duration;

impl LinuxPlatform {
    /// The runner arguments and the plan of REQ's attempt with its command replaced by ARGV (no keys).
    fn plan_for(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<(RunnerArgs, crate::serve::platform::artifacts::Plan)> {
        let ra = self.given(b).args(req, "job.slice");
        let spec = container::beside_spec(req, argv);
        let plan = container::plan(b, &self.root, req, &spec, &ra)?;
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
                let image = container::image(req.image.as_deref(), &r.image)?;
                super::image_here(b, Path::new("podman"), &meta.spec, &image, &self.name)?;
                let caps = super::job_caps(req.guard_mib, image, req.pins.clone());
                // the command writes its tree as the stage does (`cargo metadata` may make a lock): its own layer, or the
                // attempt's own copy where no layer mounts
                let units_layer = if req.layers {
                    Some(jord::linux::overlay::make(b, dir, "units")?)
                } else {
                    None
                };
                let overlay = units_layer.clone();
                let creq = container::request(req, r, container::What::Beside { overlay });
                let name = podman::name_of(&ra.name_prefix, &run_id)
                    .map_err(|r| villa::Error::invalid(r.message))?;
                let (argv, own) = crate::linux::jobexec::container_start(&creq, &caps, &ra, &name)?;
                let start = || {
                    let args = argv.get(1..).unwrap_or_default();
                    run::limited(b, Path::new("podman"), args, &[], limit)
                };
                // the layers of the job's outputs and `cow` uses are the job's own too: it mounts them again
                let out = match &own {
                    None => start(),
                    Some(o) => {
                        jord::linux::ownmount::before_the_job(b, &o.create, &o.mounts, start)
                    }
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
                if let Some(layer) = &units_layer {
                    jord::linux::overlay::remove(b, layer);
                }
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
                jord::gitro::GIT_OBJECTS_INSIDE.into(),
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
