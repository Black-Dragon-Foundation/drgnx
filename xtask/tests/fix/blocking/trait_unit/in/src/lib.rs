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

mod fixed;

pub trait Source {
    fn text(&self, path: &str) -> String;
}

pub struct Disk;

// this impl blocks; the other (in `fixed.rs`) does not
impl Source for Disk {
    fn text(&self, path: &str) -> String {
        eitri::fs::read_to_string(path)
    }
}

pub fn read(s: &dyn Source) -> String {
    s.text("x")
}
