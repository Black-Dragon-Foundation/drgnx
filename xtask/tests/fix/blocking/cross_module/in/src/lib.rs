mod saman {
    pub struct Blocking;
}

pub mod disk {
    pub fn write(_b: &crate::saman::Blocking, _path: &str) {}
}

// a pair of the same names in another module: it is not the form of `disk::write`
pub mod other {
    pub fn write(_b: &crate::saman::Blocking, _path: &str) {}

    pub async fn write_async(_path: &str) {}
}

pub mod caller {
    use crate::disk::write;

    pub async fn save() {
        write("p");
    }
}
