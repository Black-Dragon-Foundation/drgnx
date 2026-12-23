//! What the watch needs of the hub, as a port that the hub fills (`ratatoskr`'s `front/hosts.rs`).

/// What the dump asks the runners queue. Each answer comes from atomics or a lock of its own, never from the queue's owner
/// thread, so it comes while that thread is stuck.
pub trait QueueDump: Send + Sync {
    /// What the owner thread does now, and its mailbox.
    fn owner_report(&self) -> saman::owner::ReportNow;
    /// The message the owner thread has in hand, and the kinds of message it spent most time on.
    fn owner_kinds(&self) -> String;
    /// The last frames the queue was given, oldest first: text without bytes, and never a key.
    fn recent_frames(&self) -> Vec<String>;
}
