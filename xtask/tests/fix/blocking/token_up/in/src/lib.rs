mod saman {
    pub struct Blocking;

    pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> Result<T, String> {
        Ok(f(&Blocking))
    }
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

fn load(name: &str) -> String {
    eitri::fs::read_to_string(name)
}

fn twice(name: &str) -> String {
    format!("{}{}", load(name), load(name))
}

pub fn main() {
    println!("{}", twice("a"));
}
