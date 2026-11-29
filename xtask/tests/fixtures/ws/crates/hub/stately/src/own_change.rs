// a file's own change type, built anywhere: not the bus's `Change`, so `publish-in-transition` passes
pub struct Change {
    pub n: u32,
}

pub fn made() -> Change {
    Change { n: 1 }
}

pub fn made_by_call() -> Change {
    Change::new(2)
}

impl Change {
    pub fn new(n: u32) -> Change {
        Change { n }
    }
}
