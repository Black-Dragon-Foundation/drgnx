mod saman {
    pub struct Blocking;
}

pub mod disk {
    pub fn write(_b: &crate::saman::Blocking, _path: &str) {}

    pub async fn write_async(_path: &str) {}
}

// the form is beside the callee, but this module imports only `write`: the call as written cannot reach the form
pub mod bare {
    use crate::disk::write;

    pub async fn save() {
        write("p");
    }
}

// one `use` brings both names from one path: the form is in scope
pub mod both {
    use crate::disk::{write, write_async};

    pub async fn save() {
        write("p");
    }
}
