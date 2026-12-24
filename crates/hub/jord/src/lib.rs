//! `jord`, the host layer: what the hub and the runners ask of the machine they are on, and nothing that decides about a
//! job. It knows no pool, no slot, no attempt and no hub; a caller gives it paths and plain values.
//!
//! - [`linux`]: the machine probe, the slices and units, the kernel's pressure files, the host's network, the one podman
//!   argv and the mounts a job gets. The pure parts (the argv, the parsers) build on every target.
//! - [`darwin`]: the same questions on a Mac, and an attempt's process there.
//! - [`gitro`], [`viewtable`]: what a job sees of its git folder and of its view, as the argv mounts it.
//! - [`ownvar`]: the job variables that are the runner's own; [`sessions`]: the machine's login sessions; [`tool`]: a
//!   tool run with a limit.
//!
//! The run of a job (`job-exec`, its disk watch, its memory peaks, a Mac's sandbox) is `sleipnir`'s
//! (`docs/develop/sleipnir.md`).

pub mod darwin;
pub mod gitro;
pub mod linux;
pub mod ownvar;
pub mod sessions;
pub mod tool;
pub mod viewtable;
