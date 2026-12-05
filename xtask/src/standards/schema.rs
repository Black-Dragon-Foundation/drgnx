//! The schema chains' rules (schema-and-install design §4.7): every `urdr::Schema` has a store row, its dumps and a
//! gap-free chain; a step lives only in a store's migration module. The dumps (`<crate>/schema/<slug>/<N>.sql`, written by
//! the owner's `schema_tests!`) are also where the store map's Schema column comes from.

use std::collections::BTreeMap;
use std::path::Path;

use super::Finding;
use super::stores::Store;

/// A database kind as one folder name (`urdr::Schema::slug`): no `<` or `>`, `/` as `_`.
pub fn slug(db: &str) -> String {
    db.chars()
        .filter(|c| !matches!(c, '<' | '>'))
        .map(|c| if c == '/' { '_' } else { c })
        .collect()
}

/// The target number of each database kind by its [`slug`] (`work.db`, `runtime.db`, ...): the newest committed dump.
pub fn targets(_root: &Path) -> BTreeMap<String, u32> {
    BTreeMap::new()
}

/// The `schema-*` findings of the tree under ROOT.
pub fn check(_root: &Path, _stores: &[Store]) -> Vec<Finding> {
    Vec::new()
}
