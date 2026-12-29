//! The real [`Host`] of the cleanup: systemd (`systemctl --user`), podman and the cgroup tree, each call through
//! [`jord::linux::run`] (draugr) or `eitri` with the caller's `&Blocking` token. Only the reads and removals that
//! [`super::cleanup`] names are here; the rules (what is ours, what a live attempt names) are its pure `plan`.

use super::attempts;
use super::cleanup::{self, Host, Owner, Remove, Scope, Seen, SliceTree};
use jord::linux::{run, unit};
use std::path::{Path, PathBuf};

/// The cleanup of one hub on the real machine.
pub struct SystemHost {
    pub prefix: String,
    pub hub_id: String,
    /// The runner folder (`<root>/jobs/...` holds the attempt folders).
    pub root: PathBuf,
    /// The cgroup folder of `<slice root>-work.slice` and of `<slice root>-timing.slice` under the user manager.
    pub work_dir: PathBuf,
    pub timing_dir: PathBuf,
}

impl SystemHost {
    /// The runner's own layer mounts that podman's mount namespace holds (`podman unshare cat /proc/self/mountinfo`):
    /// the mounts are there, never in the runner's namespace. A failed read is said and reads as none.
    fn own_mounts(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        match run::limited(
            b,
            Path::new("podman"),
            &["unshare", "cat", "/proc/self/mountinfo"],
            &[],
            run::SYSTEMCTL_LIMIT,
        ) {
            Ok(o) if o.status.success() => {
                cleanup::own_mount_points(&String::from_utf8_lossy(&o.stdout), &self.root)
            }
            Ok(o) => {
                annall::eline!(
                    "the cleanup: podman's mounts: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                vec![]
            }
            Err(e) => {
                annall::eline!("the cleanup: podman's mounts: {e}");
                vec![]
            }
        }
    }

    /// The failed `libpod-conmon-<id>.scope` units whose `Slice` is a job slice of ours' kind; whether podman still has
    /// the container is asked here (the scope name carries the id), and an answer other than "no such container" means
    /// the container may exist.
    fn scopes(&self, b: &saman::Blocking) -> Vec<Scope> {
        let Ok(out) = run::systemctl(
            b,
            &[
                "list-units",
                "--all",
                "--plain",
                "--no-legend",
                "--full",
                "--state=failed",
                "libpod-conmon-*.scope",
            ],
        ) else {
            return vec![];
        };
        unit::parse_list(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .filter(|u| u.active == "failed")
            .filter_map(|u| {
                let id = u
                    .unit
                    .strip_prefix("libpod-conmon-")?
                    .strip_suffix(".scope")?
                    .to_string();
                let slice =
                    run::systemctl_ok(b, &["show", "-p", "Slice", "--value", &u.unit]).ok()?;
                Some(Scope {
                    container_gone: container_gone(b, &id),
                    name: u.unit,
                    slice,
                })
            })
            .collect()
    }
}

/// `podman container exists ID` says no (exit 1). Any other answer, a failed call included, is "may exist".
fn container_gone(b: &saman::Blocking, id: &str) -> bool {
    run::limited(
        b,
        Path::new("podman"),
        &["container", "exists", id],
        &[],
        run::SYSTEMCTL_LIMIT,
    )
    .is_ok_and(|o| o.status.code() == Some(1))
}

/// The cgroup folders under DIR's attempt slices named `<DIR's stem>-<run id>.slice`, each tree deepest first. A link is not
/// followed.
pub fn trees(b: &saman::Blocking, dir: &Path, stem: &str) -> Vec<SliceTree> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return vec![];
    };
    let mut out: Vec<SliceTree> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let job = name
                .strip_prefix(&format!("{stem}-"))?
                .strip_suffix(".slice")?
                .to_string();
            let mut dirs = vec![];
            below(b, &e.path(), &mut dirs);
            Some(SliceTree { job, dirs })
        })
        .collect();
    out.sort_by(|a, b| a.job.cmp(&b.job));
    out
}

/// DIR's folders, children before parents, DIR last.
fn below(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = eitri::fs::read_dir(b, dir) {
        let mut kids: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        kids.sort();
        for k in kids {
            below(b, &k, out);
        }
    }
    out.push(dir.to_path_buf());
}

impl Host for SystemHost {
    fn seen(&self, b: &saman::Blocking, _owner: &Owner) -> Seen {
        let root = crate::serve::SLICE_ROOT;
        let mut cgroups = trees(b, &self.work_dir, &format!("{root}-work"));
        cgroups.extend(trees(b, &self.timing_dir, &format!("{root}-timing")));
        // the order counts (fields are read as written): the containers before the slices, so a slice read as down was
        // down after its container was seen (the plan's orphan rule). An attempt that starts during the reads has a
        // folder this read may miss: the plan never stops what it did not read ended
        Seen {
            containers: cleanup::containers(b, &self.prefix, &self.hub_id),
            units: cleanup::units(b, &self.prefix),
            folders: attempts::scan(b, &self.root, &|units| unit::up_of(b, units)),
            slices: cleanup::slices(b, root, "work"),
            timing: cleanup::slices(b, root, "timing").unwrap_or_default(),
            scopes: self.scopes(b),
            cgroups,
            mounts: self.own_mounts(b),
        }
    }

    fn remove(&self, b: &saman::Blocking, r: &Remove) -> villa::Result<()> {
        match r {
            Remove::Container(name) => run::limited(
                b,
                Path::new("podman"),
                &["rm", "-f", "-t", "0", name],
                &[],
                run::SYSTEMCTL_LIMIT,
            )
            .map(|_| ()),
            Remove::Unit(name) | Remove::Scope(name) => {
                run::systemctl_ok(b, &["reset-failed", name]).map(|_| ())
            }
            Remove::Slice(name) => run::systemctl_ok(b, &["stop", name]).map(|_| ()),
            // `rmdir` only: the kernel refuses a cgroup that holds a process or a child, so a live one never goes
            Remove::Cgroup(dir) => eitri::fs::remove_dir(b, dir)
                .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display()))),
            Remove::Mount(at) => {
                jord::linux::ownmount::unmount(b, at);
                Ok(())
            }
        }
    }
}
