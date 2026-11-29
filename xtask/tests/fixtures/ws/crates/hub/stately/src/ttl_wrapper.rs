use std::collections::HashMap;
use std::time::Instant;

/// A wrapper of `Instant` of the file's own is a bare `Instant` under another name.
pub struct Stamp {
    pub at: Instant,
}

pub struct Alias(pub Instant);

pub struct Cache {
    pub by_key: HashMap<String, Stamp>,
    pub by_name: Vec<Alias>,
}
