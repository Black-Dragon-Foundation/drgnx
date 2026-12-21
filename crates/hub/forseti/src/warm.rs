//! The warm mode of a key (design §5.3, §6.2): pure, a function of what the key's rows measured, so no counter is kept.

use serde::{Deserialize, Serialize};

use crate::history::HistRow;
use crate::sizing::SizingSettings;

/// The warm mode of a key (`warm-reserve = "auto"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmMode {
    /// Not earned: the newest `hits` runs in a row were warm so far, `needed` to earn it.
    Cold { hits: usize, needed: usize },
    /// The newest `warm-hits` runs were all warm.
    Warm,
}

/// The positions in ROWS (one key on one machine, any order) of the newest N rows, newest first: the rows the warm
/// mode reads (and the prune keeps, [`crate::estimate::keep`]).
pub(crate) fn mode_rows(rows: &[HistRow], n: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse((rows[*i].at, *i)));
    order.truncate(n);
    order
}

/// The mode of the key whose rows are ROWS under S: warm when its newest `warm-hits` rows all measured a warm run (a
/// folder borrowed at the same epoch, not censored: [`crate::estimate::is_warm`]). The manager's call, 2026-12-21: the
/// mode came from the rows' predictions, and every offer predicted cold, so no key ever earned it.
pub fn mode(rows: &[HistRow], s: &SizingSettings) -> WarmMode {
    let hits = mode_rows(rows, rows.len())
        .into_iter()
        .take_while(|i| crate::estimate::is_warm(&rows[*i]))
        .count();
    if s.warm_hits > 0 && hits >= s.warm_hits {
        WarmMode::Warm
    } else {
        WarmMode::Cold {
            hits: hits.min(s.warm_hits),
            needed: s.warm_hits,
        }
    }
}
