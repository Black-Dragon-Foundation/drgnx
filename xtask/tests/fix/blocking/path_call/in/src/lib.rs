mod saman {
    pub struct Blocking;
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

pub trait Source {
    fn text(&self, b: &saman::Blocking, path: &str) -> String;
}

pub struct Disk;

impl Source for Disk {
    fn text(&self, b: &saman::Blocking, path: &str) -> String {
        eitri::fs::read_to_string(b, path)
    }
}

impl Disk {
    // path-form calls: the token goes after the receiver
    pub fn twice(&self, path: &str) -> String {
        Source::text(self, path) + &Source::text(self, path)
    }
}

pub fn once(path: &str) -> String {
    Source::text(&Disk, path)
}
