mod saman {
    pub struct Blocking;

    pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> Result<T, String> {
        Ok(f(&Blocking))
    }

    pub fn block_on_current<F: std::future::Future>(_fut: F) {}
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

pub fn load(path: &str) -> String {
    eitri::fs::read_to_string(path)
}

// production async code never takes the token into its async block: it is reported
pub async fn serve(path: &str) -> String {
    load(path)
}

#[cfg(test)]
mod tests {
    use crate::saman;

    async fn wait() {}

    // a test's async helper and async block take the token the test's `saman::entry` gives
    async fn helper(path: &str) -> String {
        wait().await;
        super::load(path)
    }

    #[test]
    fn reads() {
        saman::block_on_current(async {
            let text = helper("a").await;
            assert_eq!(text, "a");
        })
    }
}
