//! The budget of each role (an author's runs, a gate's runs) inside the owner's quota. Pure: the demands are arguments.
//!
//! A role's demand is the bytes of the parts of builds that its queued jobs hold, a set that step 2 never takes for a
//! quota ([`super::plan`]); what a running job uses is in no figure here. The quota is split in the ratio of the demands, so a role's budget is never below its demand
//! while the demands fit. There is no setting: nobody asked for one, and the split follows what the roles use.

use std::collections::BTreeMap;

use crate::model::Role;

/// The budget of each role in DEMANDS (bytes), the QUOTA split in the ratio of the demands. A role with no demand has no
/// budget (0): its first run builds cold. No demand at all: no budget.
pub fn role_budgets(quota: u64, demands: &BTreeMap<Role, u64>) -> BTreeMap<Role, u64> {
    let sum: u128 = demands.values().map(|d| u128::from(*d)).sum();
    if sum == 0 {
        return BTreeMap::new();
    }
    demands
        .iter()
        .map(|(role, d)| {
            let share = u128::from(quota) * u128::from(*d) / sum;
            (*role, u64::try_from(share).unwrap_or(u64::MAX))
        })
        .collect()
}
