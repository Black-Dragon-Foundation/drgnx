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

pub fn put(path: impl AsRef<Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    eitri::fs::write(path, text)
}

// an error of its own, not the token's: the fix must not hide it
pub fn size() -> u8 {
    "not a number"
}
