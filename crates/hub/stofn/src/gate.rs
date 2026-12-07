//! What the matrix's gate decides for one action.  The gate itself is the hub's (`matrix_gate`); the decision is here
//! so a crate below it (the browser's broker) can act on one without depending on the gate.

/// What the gate decides for one action: allowed, asked through a card (its id), or refused (why).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Allow,
    Ask(i64),
    Never(String),
}
