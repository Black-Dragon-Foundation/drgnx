use std::collections::HashMap;
use std::time::Instant;

pub struct Cache {
    pub made: HashMap<String, (Instant, u32)>,
    pub at: Instant,
}
