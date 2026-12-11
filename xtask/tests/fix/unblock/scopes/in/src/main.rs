mod saman {
    pub struct Blocking;

    pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> Result<T, String> {
        Ok(f(&Blocking))
    }
}

mod eitri {
    pub mod fs {
        pub fn read(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

/// Its token is read only with `test-hooks` (the workspace's scope): the shipped build leaves it unused.
fn hooked(b: &saman::Blocking) -> String {
    #[cfg(feature = "test-hooks")]
    return eitri::fs::read(b, "x");
    #[cfg(not(feature = "test-hooks"))]
    String::new()
}

/// Its token is read only without `test-hooks` (the shipped scope): the workspace's scope leaves it unused.
fn shipped_only(b: &saman::Blocking) -> String {
    #[cfg(not(feature = "test-hooks"))]
    return eitri::fs::read(b, "y");
    #[cfg(feature = "test-hooks")]
    String::new()
}

/// Its token is unused in every scope.
fn nowhere(b: &saman::Blocking) -> u8 {
    1
}

fn main() {
    let text = saman::entry(|b| format!("{}{}{}", hooked(b), shipped_only(b), nowhere(b)));
    println!("{text:?}");
}
