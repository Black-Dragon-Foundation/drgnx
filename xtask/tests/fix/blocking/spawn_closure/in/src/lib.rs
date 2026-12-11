mod saman {
    pub struct Blocking;

    pub fn spawn_thread<T>(f: impl FnOnce(&Blocking) -> T) -> T {
        f(&Blocking)
    }
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

pub fn quiet() -> u8 {
    saman::spawn_thread(|| 1)
}

pub fn reads() -> String {
    saman::spawn_thread(|| eitri::fs::read_to_string("x"))
}
