//! Quick open over the hub's `search/files`.

/// The hub's answer to one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub ask: u64,
    pub result: Result<Vec<String>, String>,
}
