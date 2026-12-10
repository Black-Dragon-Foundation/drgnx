use std::sync::mpsc::Receiver;

pub mod saman {
    use std::sync::mpsc::{Receiver, RecvError};

    pub struct Blocking;

    pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> Result<T, String> {
        Ok(f(&Blocking))
    }

    pub fn recv<T>(_b: &Blocking, _rx: &Receiver<T>) -> Result<T, RecvError> {
        Err(RecvError)
    }
}

pub mod eitri {
    pub mod fs {
        use std::io;
        use std::path::Path;

        pub fn create_dir_all(_b: &crate::saman::Blocking, _p: impl AsRef<Path>) -> io::Result<()> {
            Ok(())
        }
    }
}

pub fn make(dir: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

pub fn root() {
    make("a").unwrap();
}

pub fn next(rx: &Receiver<u8>) -> Option<u8> {
    rx.recv().ok()
}

#[cfg(test)]
mod tests {
    use crate::saman;

    #[test]
    fn makes() {
        super::make("x").unwrap();
    }
}
