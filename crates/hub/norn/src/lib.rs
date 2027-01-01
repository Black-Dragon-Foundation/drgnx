//! norn: `work.db`'s coordination writer (docs/develop/coordination.md, "The writer"), and drgnx's policy over the
//! graph store (docs/develop/store.md).
//!
//! - [`store`]: the coordination store over the graph writer; [`schema`]: `work.db`'s one schema, made whole (a file of
//!   another schema is deleted and made again).
//! - [`write`]: the coordination writers (ported from the old Lisp store, whose cases are kept as fixtures).
//! - [`read`]: the readers the writers and the tools need.
//! - [`identity`]: who calls (a session, an outside bridge, none) and its rules. The coordination tools that take it
//!   are in `verk`, served by `mimir`.
//! - Schema 7 (the Urdr plan): [`kinds`], [`deny`], [`scope`], [`grants`], [`trust`], [`project`] (the policy),
//!   [`parsed`] (the scan's door), [`privacy`] (the opt-in), [`tracker`] (tasks agents share),
//!   [`options`] (settings history: kind `option`, its ids, the settings deny-list, the `options` grant's rule).
//! - [`hooks`]: the hook engine, which combines rules' and plugins' verdicts under the matrix (narrowing only).

pub mod backfill;
pub mod bindings;
pub mod checkout;
pub mod cleared;
pub mod deny;
pub mod forecast;
pub mod grants;
pub mod hidden;
pub mod hooks;
pub mod identity;
pub mod kept;
pub mod kinds;
pub mod lifecycle;
pub mod matrix;
pub mod options;
pub mod parsed;
pub mod plan;
mod platform;
pub mod privacy;
pub mod project;
pub mod read;
pub mod recorded;
pub mod records_folder;
pub mod schema;
pub mod scope;
pub mod store;
pub mod tracker;
pub mod trust;
pub mod write;

/// R, the result of removing a file nobody can act on the loss of: a file that is already gone is the wanted end; any
/// other failure is logged under WHAT.
#[cfg(test)]
pub(crate) fn removed(r: std::io::Result<()>, what: &str) {
    if let Err(e) = r
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, what, "a removal failed");
    }
}
