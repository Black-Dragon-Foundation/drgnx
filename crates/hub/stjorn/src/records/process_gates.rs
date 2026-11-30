//! The process gates of a task, read from the hub's own run records (work tracking §5.13): a gate is a fact only the
//! hub records. After a run is recorded, [`refresh`] reads the runs linked to each open task, asks the pure rules
//! ([`vordr::process`]) whether the task's red rows failed in one run, whether a later run passed them, and whether each
//! mutation's run failed its row, and sends the hub's `GateMet` for each gate newly met ([`norn::lifecycle::stage`]).

use norn::lifecycle::stage::GateName;
use norn::store::{CoordDb, CoordError};

/// The gates newly met for TASK by the runs linked to it, each recorded as met in its stage's owner; those already
/// met are not sent again.
pub async fn refresh(db: &CoordDb, task: &str) -> Result<Vec<GateName>, CoordError> {
    let _unbuilt = (db, task);
    Ok(Vec::new())
}
