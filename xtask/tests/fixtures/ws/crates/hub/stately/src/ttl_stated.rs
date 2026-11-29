use std::collections::HashMap;
use std::time::Instant;

/// The stated time types are the only stored times allowed.
pub struct InFlight {
    pub deadlines: HashMap<u64, stund::Deadline<Instant>>,
    pub paces: HashMap<String, stund::Pace<Instant>>,
}

pub type Told = stund::Pace<Instant>;

pub struct Throttle {
    pub told: HashMap<String, Told>,
}
