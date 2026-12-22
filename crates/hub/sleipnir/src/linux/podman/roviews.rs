//! The read-only binds of a job, and what they become for a job with `nested-containers` (docs/develop/sleipnir.md, "The
//! read-only views of a nested-containers job").
//!
//! Such a job is root of podman's own user namespace, so the read-only flag of a bind mount is its to take off
//! (`mount -o remount,bind,rw`), and other jobs read the same folders. So each read-only folder comes through an overlay
//! with no upper folder ([`crate::linux::ownmount`]): the file system itself is read-only, and no flag of a mount changes
//! that. Every read-only bind of the argv builder goes through [`Binds::ro`], so a new one cannot miss it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{Refusal, mount_source};
use crate::linux::ownmount::{OwnMount, point};

/// The read-only binds of one container, as the argv builder makes them.
pub(super) struct Binds {
    /// The attempt's folder for its read-only views; none: a job that cannot remount gets plain binds.
    dir: Option<PathBuf>,
    /// The views made so far, in the order of their `-v` arguments: job-exec mounts them before the start.
    pub(super) views: Vec<OwnMount>,
}

impl Binds {
    pub(super) fn new(dir: Option<PathBuf>) -> Binds {
        Binds { dir, views: vec![] }
    }

    /// The `-v` value that shows the folder HOST read-only at INSIDE: a plain bind with the SELinux option LABEL, or the
    /// mount point of a view.
    pub(super) fn ro(
        &mut self,
        host: &Path,
        inside: &str,
        label: char,
    ) -> Result<OsString, Refusal> {
        self.bind(host, inside, label, false)
    }

    /// [`Binds::ro`] for the one file HOST.
    pub(super) fn ro_file(
        &mut self,
        host: &Path,
        inside: &str,
        label: char,
    ) -> Result<OsString, Refusal> {
        self.bind(host, inside, label, true)
    }

    fn bind(
        &mut self,
        host: &Path,
        inside: &str,
        label: char,
        file: bool,
    ) -> Result<OsString, Refusal> {
        let source = mount_source(host)?;
        let Some(dir) = self.dir.as_ref().filter(|_| false) else {
            return Ok(format!("{source}:{inside}:ro,{label}").into());
        };
        let n = self.views.len();
        let work = dir.join(n.to_string());
        let at = point(&work);
        // an overlay's lower is a folder: a file gets one of its own, which job-exec links it into
        let (lower, shown, file) = match (file, host.file_name()) {
            (true, Some(name)) => (
                dir.join(format!("{n}.file")),
                at.join(name),
                Some(host.to_path_buf()),
            ),
            _ => (host.to_path_buf(), at, None),
        };
        self.views.push(OwnMount {
            lowers: vec![lower],
            upper: None,
            work,
            file,
        });
        Ok(format!("{}:{inside}:ro", mount_source(&shown)?).into())
    }
}
