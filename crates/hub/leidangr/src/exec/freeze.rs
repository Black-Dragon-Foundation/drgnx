//! The freezer of a job's unit on this machine (job-sizing design §5.5, "Other programs' load"): the job store holds the
//! state `Frozen` and is its one writer; this carries the effect out on the unit's cgroup (`systemctl --user freeze`, the
//! cgroup freezer: the processes stop, the unit and its room stay). The call is idempotent: freezing a frozen unit or
//! thawing a thawed one is no error to the store.

use super::*;

impl Inner {
    /// The unit of job ID frozen (FROZEN) or let go on. A failure is told and changes nothing in the store: the next look
    /// of the ladder or the next thaw asks again.
    pub(super) fn freeze_unit(self: &Arc<Self>, b: &saman::Blocking, id: &str, frozen: bool) {
        #[cfg(target_os = "linux")]
        {
            let unit = unit::unit_name(id);
            if let Err(e) = sleipnir::linux::unit::freeze(b, &unit, frozen) {
                let verb = if frozen { "frozen" } else { "thawed" };
                tracing::warn!("job {id}: the unit is not {verb}: {e}");
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _only_on_linux = (b, id, frozen);
        }
    }
}
