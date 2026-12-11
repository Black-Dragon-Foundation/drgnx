mod saman {
    pub struct Blocking;
}

mod eitri {
    pub mod fs {
        pub fn write(_b: &crate::saman::Blocking, _path: &str, _text: &str) {}

        pub async fn write_async(_path: &str, _text: &str) {}
    }
}

pub async fn save() {
    eitri::fs::write("p", "t");
}
