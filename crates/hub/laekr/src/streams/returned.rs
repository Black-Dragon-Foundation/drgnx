//! What a runner returned, in the trunk: the files an applied patch writes are one take, before the files change. The writer is
//! the session that started the job (`agent:<session>`), else the runner as an outside tool (`outside:runner:<name>`).

use spor::RepoBranch;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use spor::{Cause, Store};

use super::door::tool_writer;
use super::edit::{Agent, agent_writer};

/// The cause step of a returned patch's take.
pub const STEP: &str = "returned";

/// The files `writes` (path and new bytes; none: removed) of the checkout `root`, taken into the trunk of `branch` as one take.
/// What the files hold on disk before is taken first, as the disk's. The caller has read the editors' journals
/// ([`super::Service::read_journals`]). The events the trunk took.
pub fn record_returned(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    root: &Path,
    writes: &[(String, Option<Vec<u8>>)],
    session: Option<&str>,
    runner: &str,
) -> villa::Result<u32> {
    let s = st.trunk(branch)?;
    // the patch's paths are from `root`, the stream's from the top of its checkout
    let top = bru::Top::of(b, root);
    let prefix = top.prefix_of(root);
    let writes: Vec<(PathBuf, Option<Vec<u8>>)> = writes
        .iter()
        .map(|(rel, bytes)| (prefix.join(rel), bytes.clone()))
        .collect();
    // the files as they are come first, as the disk's: an outside change before the patch is not the runner's
    let paths: Vec<PathBuf> = writes.iter().map(|(p, _)| p.clone()).collect();
    let disk = tool_writer(st, super::sessions::DISK_BASE, root)?;
    bru::take_disk_dir(b, st, s, &top, &paths, disk, &Cause::default())?;
    let writer = match session {
        Some(sid) => agent_writer(
            st,
            &Agent {
                sid: sid.to_owned(),
                root: Some(root.to_path_buf()),
            },
        )?,
        None => tool_writer(st, &format!("runner:{runner}"), root)?,
    };
    let files: BTreeMap<PathBuf, Option<Vec<u8>>> = writes.into_iter().collect();
    let cause = Cause {
        session: session.map(str::to_owned),
        step: Some(STEP.to_owned()),
        ..Cause::default()
    };
    // noted as on disk although the write comes after this: when it fails, the next read of the disk takes the old text
    // back as a change
    Ok(bru::take_disk_files(b, st, s, files, writer, &cause)?.events)
}
