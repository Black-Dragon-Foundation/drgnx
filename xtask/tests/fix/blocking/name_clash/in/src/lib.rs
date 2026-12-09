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

// a parameter is already named `b`: the token takes `b2`
pub fn pair(a: &str, b: &str) -> String {
    eitri::fs::read_to_string(a) + b
}
