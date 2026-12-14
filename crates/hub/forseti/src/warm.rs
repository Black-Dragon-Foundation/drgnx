//! The prediction of a run (cold or warm) and the warm mode of a key (design §5.3, §6.2). Both are pure: the mode is a
//! function of the key's rows, so no counter is kept.

use serde::{Deserialize, Serialize};

use crate::estimate::Estimate;
use crate::history::{HistRow, Predicted, Reuse};
use crate::model::Verdict;
use crate::sizing::SizingSettings;

/// The warm mode of a key (`warm-reserve = "auto"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmMode {
    /// Not earned: `hits` hits in a row so far (newest first), `needed` to earn it.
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

/// ROW as a warm prediction: a row predicted warm that ran to a pass, a red, a timeout or an `oom`, or was censored.
/// A hit has a peak at or under the warm figure and is not censored. An eviction under the reservation is none.
pub(crate) fn prediction_of(r: &HistRow) -> Option<Prediction> {
    if r.sz.predicted != Some(Predicted::Warm) || r.sz.mem_basis < crate::history::MEM_BASIS {
        return None;
    }
    let ran = matches!(
        r.verdict,
        Verdict::Pass | Verdict::Red | Verdict::Timeout | Verdict::Oom
    );
    if !ran && !r.sz.censored_mem {
        return None;
    }
    Some(Prediction {
        at: r.at,
        figure_mib: r.sz.warm_figure_mib,
        peak_mib: r.mem_peak_mib,
        hit: !r.sz.censored_mem
            && r.sz.warm_figure_mib > 0
            && r.mem_peak_mib <= r.sz.warm_figure_mib,
    })
}

/// The warm predictions of ROWS (one key, any order), newest first.
pub fn record(rows: &[HistRow]) -> Vec<Prediction> {
    let mut out: Vec<Prediction> = rows.iter().filter_map(prediction_of).collect();
    out.sort_by_key(|p| std::cmp::Reverse(p.at));
    out
}

/// The mode of the key whose rows are ROWS under S.
pub fn mode(rows: &[HistRow], s: &SizingSettings) -> WarmMode {
    let rec = record(rows);
    let hits = rec.iter().take_while(|p| p.hit).count();
    if s.warm_hits > 0 && hits >= s.warm_hits {
        WarmMode::Warm
    } else {
        WarmMode::Cold {
            hits,
            needed: s.warm_hits,
        }
    }
}

/// What a run is predicted to be: warm when it borrows an output folder at the same epoch, the key has a warm figure,
/// and none of the key's heavy units is in its REBUILD set (the changed units and their reverse path dependencies).
/// An unknown rebuild set (none) is cold.
pub fn predict(est: &Estimate, reuse: Reuse, rebuild: Option<&[String]>) -> Predicted {
    let Estimate::Known {
        warm_mib: Some(_),
        heavy,
        ..
    } = est
    else {
        return Predicted::Cold;
    };
    match rebuild {
        Some(units) if reuse == Reuse::SameEpoch && !units.iter().any(|u| heavy.contains(u)) => {
            Predicted::Warm
        }
        _ => Predicted::Cold,
    }
}
