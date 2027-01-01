//! What only Linux shows of a hub and of a child's exec.

use super::platform::proc;

#[cfg(feature = "test-hooks")]
impl super::Hub {
    /// How long the machine's work waits now, and what each thread of this hub and of its services does.
    pub fn machine_evidence(&self, b: &saman::Blocking) -> Vec<String> {
        super::hub::machine_evidence(b, self.pid())
    }
}

/// Waits until `/proc/PID/exe` names another image than this test's (the deadline only bounds a failure).
pub(super) fn wait_for_new_image(b: &saman::Blocking, pid: u32) {
    let me = eitri::fs::read_link(b, proc("self/exe")).unwrap();
    skuld::wait_until("the child's /proc/PID/exe naming its new image", 10, || {
        (!eitri::fs::read_link(b, proc(format!("{pid}/exe"))).is_ok_and(|exe| exe == me))
            .then_some(())
    });
}
