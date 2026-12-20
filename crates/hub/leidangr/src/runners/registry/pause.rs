//! The user's pause of a runner (`runner pause NAME`, `runner resume NAME`) and this machine's own record (`local`): its
//! pause, its switches (`runner switch`) and its opt-in features (`runner feature local …`). The record is the one store
//! of what the user set on a runner; the queue holds a copy that the registry writes in the same turn.

use super::{Record, RegError, Registry, wire};
use crate::runners::local::LocalRunner;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Who paused a runner, and when (unix seconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub by: String,
    pub at: u64,
}

/// This machine's switches as the user set them (`runner switch`); the default is each switch off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSwitches {
    /// Jobs may start while the machine is on battery.
    #[serde(default)]
    pub battery_ok: bool,
    /// The end of the laptop-only mode, unix seconds.
    #[serde(default)]
    pub heavy_until: Option<u64>,
    /// The per-job memory ceiling, MiB.
    #[serde(default)]
    pub max_job_mib: Option<u64>,
}

/// LOCAL given this machine's record REC (none: the defaults), before its queue opens.
pub fn seed_local(_rec: Option<&Record>, _local: &LocalRunner) {}

impl Registry {
    /// NAME paused by BY.
    pub async fn pause(self: &Arc<Self>, _name: &str, _by: &str) -> Result<wire::Runner, RegError> {
        Err(super::refused("not yet"))
    }

    /// NAME takes jobs again.
    pub async fn resume(self: &Arc<Self>, _name: &str) -> Result<wire::Runner, RegError> {
        Err(super::refused("not yet"))
    }

    /// This machine's switches: the ones P gives are set by BY at NOW, then all are returned.
    pub async fn switch(
        self: &Arc<Self>,
        _p: runstav::methods::runners::SwitchParams,
        _by: &str,
        _now: u64,
    ) -> Result<runstav::methods::runners::Switches, RegError> {
        Err(super::refused("not yet"))
    }
}
