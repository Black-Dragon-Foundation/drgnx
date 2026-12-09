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

pub struct Settings;

impl Settings {
    // an associated function: the token goes first, not after its first argument
    pub fn open(b: &saman::Blocking, files: &str, link: &str) -> String {
        eitri::fs::read_to_string(b, files) + link
    }
}

// a type of the same name elsewhere, whose `open` is a method: it does not decide the call above
pub mod other {
    pub struct Settings;

    impl Settings {
        pub fn open(&self, _files: &str) {}
    }
}

pub fn load(b: &saman::Blocking) -> String {
    Settings::open("f", "l")
}
