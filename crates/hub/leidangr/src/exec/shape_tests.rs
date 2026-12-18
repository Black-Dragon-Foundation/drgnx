//! The shapes that the exec layer keeps (audit A3, 2026-12-18: a field that a later build adds without a default makes the
//! next build refuse the rows and files of the one before): a job's `summary.json` ([`Recorded`]) and what a queued job
//! is started from ([`Pending`], in the job row's `pending`). The pinned lists are the fields that a stored value cannot be
//! read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no file is opened.

use super::{ContainerJob, Pending, Recorded, UserJob};
use skuld::shape::assert_required;

/// `summary.json` of a job's folder: what the job layer read of the log when the job ended.
#[test]
fn the_recorded_end_needs_only_its_time_and_summary() {
    assert_required::<Recorded>("summary.json", &["ended", "summary", "summary.log"]);
}

/// The job row's `pending`: what a queued job is started from.
#[test]
fn the_pending_start_needs_only_its_command() {
    assert_required::<Pending>("job.pending", &["argv", "cwd", "kind", "timebox_s"]);
}

/// The user's part of a pending start, under a default there.
#[test]
fn the_user_job_needs_only_its_environment() {
    assert_required::<UserJob>("job.pending.user", &["env"]);
}

/// The container of a pending start (an option there).
#[test]
fn the_container_job_needs_only_its_image_and_caps() {
    assert_required::<ContainerJob>(
        "job.pending.container",
        &[
            "caps",
            "caps.cpus",
            "caps.images",
            "caps.images[].image",
            "caps.images[].name",
            "caps.memory",
            "caps.net_hosts",
            "caps.pids",
            "image",
        ],
    );
}

/// The caps of a container hold an image by a pair of names and the proxy's sidecar (both under a list or an option).
#[test]
fn the_container_image_and_the_job_net_need_their_names() {
    assert_required::<super::container::JobNet>("job.pending.container.caps.proxy", &["sidecar"]);
    assert_required::<sleipnir::linux::podman::ContainerImage>(
        "job.pending.container.caps.images",
        &["image", "name"],
    );
}
