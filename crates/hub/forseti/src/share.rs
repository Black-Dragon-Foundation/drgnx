//! How a runner makes a second build folder from a first one (docs/develop/sleipnir.md, "Borrow"). Pure: the runner
//! probes what its pool's file system can do ([`ShareFacts`], names of no file system), and [`choose`] picks the way.
//! A file-system name decides nothing: a new file system works the day it can clone or overlay.

use serde::{Deserialize, Serialize};

/// What the pool's file system can do, as the runner probed it with a real clone and a real mount.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareFacts {
    /// A file of the pool can be cloned (`FICLONE`, `clonefile`): a copy costs no bytes.
    pub reflink: bool,
    /// A rootless overlay mount over a pool folder works (kernel overlay in a user namespace).
    pub overlay: bool,
    /// The deepest read-only stack of lower folders (with paths as long as a pool layer's) that mounts there, as the
    /// probe found it by real mounts of growing depth. 0: no stack mounts.
    pub stack_max: u32,
}

/// The way a new folder (or a job's own source) is made from a lower one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    /// A clone of every file: the copy shares the bytes until one side writes.
    Reflink,
    /// The lower folder under a layer of its own: nothing is copied; what the job writes is merged or discarded.
    Overlay,
    /// A plain copy of the bytes: only under the size cap.
    Copy,
    /// No lower: the job builds cold.
    Cold,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Reflink => "reflink",
            Method::Overlay => "overlay",
            Method::Copy => "copy",
            Method::Cold => "cold",
        }
    }
}

/// The default cap, in bytes, under which a plain copy is made (setting `share-copy-cap`): 2 GiB.
pub const COPY_CAP_BYTES: u64 = 2 << 30;

/// The most parts of a build's result (setting `stack-max`): one of this many is joined into one flat folder.
pub const STACK_MAX: u32 = 8;

/// The way to make a copy of BYTES under FACTS: an overlay when the file system overlays (a layer costs no bytes and no time,
/// and a stage that keeps its folder merges the layer at its end), else a clone when it clones, else a plain copy when
/// BYTES is at most COPY_CAP, else nothing (the job builds cold).
pub fn choose(facts: ShareFacts, bytes: u64, copy_cap: u64) -> Method {
    if facts.overlay {
        Method::Overlay
    } else if facts.reflink {
        Method::Reflink
    } else if bytes <= copy_cap {
        Method::Copy
    } else {
        Method::Cold
    }
}

/// Whether jobs on a runner with FACTS start from a lower folder without a copy of its bytes. When not, the runner
/// tells it at `doctor` and `runner add` ([`cold_text`]).
pub fn shares_free(facts: ShareFacts) -> bool {
    facts.reflink || facts.overlay
}

/// The line `doctor` and `runner add` print for a pool file system with neither clone nor overlay.
pub fn cold_text() -> String {
    "this file system can neither clone files nor mount an overlay: each job copies the whole tree of its project, which \
     costs time and disk, and jobs on this machine build cold, except where a plain copy of the folder is small enough for \
     `disk.share-copy-cap` (default 2 GiB); put the runner's folder on btrfs, xfs (reflink=1) or a file system that \
     overlay mounts in a user namespace"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: ShareFacts = ShareFacts {
        reflink: false,
        overlay: false,
        stack_max: 0,
    };

    // (the user, 2026-12-17, `runners-any-file-system`: "overlay first, reflink second, copy last"; a clone makes one entry
    // for each file of the folder, an overlay makes none)
    #[test]
    fn a_file_system_that_overlays_and_clones_overlays() {
        let f = ShareFacts {
            reflink: true,
            overlay: true,
            ..F
        };
        assert_eq!(choose(f, u64::MAX, COPY_CAP_BYTES), Method::Overlay);
    }

    #[test]
    fn without_an_overlay_a_clone_is_taken() {
        let f = ShareFacts { reflink: true, ..F };
        assert_eq!(choose(f, u64::MAX, COPY_CAP_BYTES), Method::Reflink);
    }

    #[test]
    fn with_an_overlay_alone_it_is_taken() {
        let f = ShareFacts { overlay: true, ..F };
        assert_eq!(choose(f, u64::MAX, COPY_CAP_BYTES), Method::Overlay);
    }

    #[test]
    fn with_neither_a_small_folder_is_copied_and_a_big_one_builds_cold() {
        assert_eq!(choose(F, COPY_CAP_BYTES, COPY_CAP_BYTES), Method::Copy);
        assert_eq!(choose(F, COPY_CAP_BYTES + 1, COPY_CAP_BYTES), Method::Cold);
    }

    #[test]
    fn only_a_file_system_with_neither_is_told_to_build_cold() {
        assert!(!shares_free(F));
        assert!(shares_free(ShareFacts { reflink: true, ..F }));
        assert!(shares_free(ShareFacts { overlay: true, ..F }));
        assert!(cold_text().contains("disk.share-copy-cap"));
        assert!(cold_text().contains("each job copies the whole tree"));
    }
}
