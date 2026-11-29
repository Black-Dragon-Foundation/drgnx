use std::time::Duration;

/// A tokio or std instant is a second clock: the stored time is `stund`'s.
pub struct Held {
    pub tokio_at: tokio::time::Instant,
    pub std_at: std::time::Instant,
}

/// `stund`'s own types, and a duration, are fine.
pub struct Stated {
    pub at: stund::Instant,
    pub real_at: stund::real::Instant,
    pub every: Duration,
}
