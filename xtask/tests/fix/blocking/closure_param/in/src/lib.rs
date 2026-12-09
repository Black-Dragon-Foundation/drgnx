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

// the closure's parameter is a path, not the token
pub fn all(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| eitri::fs::read_to_string(p)).collect()
}
