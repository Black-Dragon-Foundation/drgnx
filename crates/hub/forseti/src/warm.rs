//! The prediction of a run (cold or warm) and the warm mode of a key (design §5.3, §6.2). Both are pure: the mode is a
//! function of the key's rows, so no counter is kept.

use serde::{Deserialize, Serialize};

use crate::estimate::Estimate;
use crate::history::{HistRow, Predicted, Reuse};
use crate::sizing::SizingSettings;

/// The warm mode of a key (`warm-reserve = "auto"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmMode {
    /// Not earned: `hits` hits in a row so far, `needed` to earn it.
    Cold { hits: usize, needed: usize },
    /// The last `warm-hits` warm predictions were all hits.
    Warm,
}

/// One warm prediction of the key's record, as `jobs why` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prediction {
    pub at: u64,
    /// The warm figure the run would have had, MiB.
    pub figure_mib: u64,
    pub peak_mib: u64,
    pub hit: bool,
}

/// The warm predictions of ROWS (one key, any order), newest first: a hit passed with a peak at or under the warm
/// figure; a miss is censored or peaked above it. A row with no warm prediction, or an eviction under its
/// reservation, is not one.
pub fn record(_rows: &[HistRow]) -> Vec<Prediction> {
    vec![]
}

/// The mode of the key whose rows are ROWS under S.
pub fn mode(_rows: &[HistRow], s: &SizingSettings) -> WarmMode {
    WarmMode::Cold {
        hits: 0,
        needed: s.warm_hits,
    }
}

/// What a run is predicted to be: warm when it borrows an output folder at the same epoch, the key has a warm figure,
/// and none of the key's heavy units is in its REBUILD set (the changed units and their reverse path dependencies).
/// An unknown rebuild set (none) is cold.
pub fn predict(_est: &Estimate, _reuse: Reuse, _rebuild: Option<&[String]>) -> Predicted {
    Predicted::Warm
}
