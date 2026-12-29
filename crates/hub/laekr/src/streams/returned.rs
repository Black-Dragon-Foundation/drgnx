//! What a runner returned, in the trunk: the files an applied patch writes are one take, before the files change. The writer is
//! the session that started the job (`agent:<session>`), else the runner as an outside tool (`outside:runner:<name>`).
//! A file that is secret, ignored, or that nobody can say of now is not taken: its stream says so once.

use runstav::methods::files::Privacy;
use spor::RepoBranch;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use spor::{Cause, Store};

use super::Service;
use super::door::tool_writer;
use super::edit::{Agent, agent_writer};

/// The cause step of a returned patch's take.
pub const STEP: &str = "returned";

/// The files that a patch writes: the path from the checkout's root and the new bytes (none: removed).
type Writes = [(String, Option<Vec<u8>>)];

impl Service {
    /// The files `writes` of the checkout `root`, taken into the trunk of `branch` as one take. What the files hold on
    /// disk before is taken first, as the disk's. The caller has read the editors' journals
    /// ([`Service::read_journals`]). The events the trunk took.
    pub fn record_returned(
        &self,
        b: &saman::Blocking,
        branch: &RepoBranch,
        root: &Path,
        writes: &Writes,
        session: Option<&str>,
        runner: &str,
    ) -> villa::Result<u32> {
        // asked here and not on the store's thread: the answer can wait for the deny list
        let asked = writes.iter().map(|(rel, _)| root.join(rel)).collect();
        let words = (self.hooks().private)(asked).unwrap_or_default();
        let (branch, root) = (branch.clone(), root.to_path_buf());
        let writes = writes.to_vec();
        let (session, runner) = (session.map(str::to_owned), runner.to_owned());
        self.call_sync(b, move |b, st| {
            let session = session.as_deref();
            take(b, st, &branch, &root, (&writes, &words), session, &runner)
        })?
    }
}

/// [`Service::record_returned`] on the store's thread, with the word for each of the writes.
fn take(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    root: &Path,
    (writes, words): (&Writes, &[Privacy]),
    session: Option<&str>,
    runner: &str,
) -> villa::Result<u32> {
    let s = st.trunk(branch)?;
    // the patch's paths are from `root`, the stream's from the top of its checkout
    let top = bru::Top::of(b, root);
    let prefix = top.prefix_of(root);
    let mut kept: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for (i, (rel, bytes)) in writes.iter().enumerate() {
        let path = prefix.join(rel);
        match words.get(i).copied().unwrap_or(Privacy::NotKnown) {
            Privacy::Normal => kept.push((path, bytes.clone())),
            word => {
                let told = super::sessions::no_copy(word, &path);
                st.notice(s, &format!("no-copy:{}", path.display()), &told)?;
            }
        }
    }
    // no path at all would be read as the whole folder
    if kept.is_empty() {
        return Ok(0);
    }
    // the files as they are come first, as the disk's: an outside change before the patch is not the runner's
    let paths: Vec<PathBuf> = kept.iter().map(|(p, _)| p.clone()).collect();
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
    let files: BTreeMap<PathBuf, Option<Vec<u8>>> = kept.into_iter().collect();
    let cause = Cause {
        session: session.map(str::to_owned),
        step: Some(STEP.to_owned()),
        ..Cause::default()
    };
    // noted as on disk although the write comes after this: when it fails, the next read of the disk takes the old text
    // back as a change
    Ok(bru::take_disk_files(b, st, s, files, writer, &cause)?.events)
}
