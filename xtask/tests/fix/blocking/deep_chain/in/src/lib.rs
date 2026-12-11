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

// the token goes up eleven calls and then to the root: more rounds than the old fixed limit of eight
fn f1(name: &str) -> String {
    eitri::fs::read_to_string(name)
}

fn f2(name: &str) -> String {
    f1(name)
}

fn f3(name: &str) -> String {
    f2(name)
}

fn f4(name: &str) -> String {
    f3(name)
}

fn f5(name: &str) -> String {
    f4(name)
}

fn f6(name: &str) -> String {
    f5(name)
}

fn f7(name: &str) -> String {
    f6(name)
}

fn f8(name: &str) -> String {
    f7(name)
}

fn f9(name: &str) -> String {
    f8(name)
}

fn f10(name: &str) -> String {
    f9(name)
}

fn f11(name: &str) -> String {
    f10(name)
}

pub fn main() {
    println!("{}", f11("a"));
}
