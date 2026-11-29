use std::collections::HashMap;

/// The stated time types are the only stored times allowed.
pub struct InFlight {
    pub deadlines: HashMap<u64, stund::Deadline>,
    pub paces: HashMap<String, stund::Pace>,
}

pub type Told = stund::Pace;

pub struct Throttle {
    pub told: HashMap<String, Told>,
}
