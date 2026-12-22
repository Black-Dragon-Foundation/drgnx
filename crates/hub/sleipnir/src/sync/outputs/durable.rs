//! The reboot rule's host side (docs/develop/sleipnir.md, "Known durable"): which pool folders hold what no sync covered,
//! and the one sync that covers them. A sync never runs on a merge's path: the settle scheduler asks for it in a quiet band
//! (`Action::Sync`). The stop runs none: a restart without a reboot loses no page of the cache.

use std::path::Path;

use forseti::disk::folder::{Event, LayerState, Phase};

use crate::sync::register::Register;

/// How many pool folders that no job holds keep what no sync covered (`Folder::known_durable` is false). A lent folder
/// is its job's: a sync could not cover what it still writes.
pub fn undurable(reg: &Register) -> u32 {
    let n = reg
        .states()
        .into_iter()
        .filter_map(|(id, _)| reg.folder(&id))
        .filter(|f| f.phase != Phase::Lent && !f.known_durable())
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// One sync of the file system of runner folder ROOT, then each folder's record takes it: the layers closed and the
/// change count as read BEFORE the sync began, so what closed or changed during it is not covered. Returns how many folder
/// records it marked, and the sync's seconds.
pub fn sync_durable(b: &saman::Blocking, root: &Path) -> villa::Result<(usize, f64)> {
    let mut reg = Register::open(b, root)?;
    let looked: Vec<(String, u64, Vec<String>)> = reg
        .states()
        .into_iter()
        .filter_map(|(id, _)| {
            let f = reg.folder(&id)?;
            let closed = f
                .layers
                .iter()
                .filter(|l| matches!(l.state, LayerState::Closed { .. }))
                .map(|l| l.id.clone())
                .collect();
            Some((id, f.changes, closed))
        })
        .collect();
    let lap = stund::Lap::start();
    eitri::sync_fs(b, root)
        .map_err(|e| villa::Error::io(format!("the sync of {}: {e}", root.display())))?;
    let secs = lap.secs();
    let mut marked = 0;
    for (id, changes, layers) in looked {
        match reg.folder_event(b, &id, None, |_| Event::Synced { changes, layers }) {
            Ok(()) => marked += 1,
            Err(e) => tracing::warn!(id, error = %e, "a folder's record did not take the sync"),
        }
    }
    Ok((marked, secs))
}
