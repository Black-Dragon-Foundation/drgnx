use std::path::Path;

mod saman {
    pub struct Blocking;
}

mod eitri {
    pub mod fs {
        use std::path::Path;

        pub fn write(
            _b: &crate::saman::Blocking,
            _path: impl AsRef<Path>,
            _text: impl AsRef<[u8]>,
        ) -> std::io::Result<()> {
            Ok(())
        }
    }
}

// the call lacks the token: rustc reads `path` as the token and `text` as the path, so an E0277 comes with the E0061
pub fn put(path: impl AsRef<Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    eitri::fs::write(path, text)
}
